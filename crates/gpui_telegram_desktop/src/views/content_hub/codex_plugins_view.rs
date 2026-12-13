//! Codex Desktop-inspired unified Plugins Hub (`插件`) view:
//! - Spacious single-column centered canvas (`max_w(980px)`), zero heavy left sub-sidebar.
//! - Row 1: Bold `插件` title + pill search input + refresh button + monochrome `添加 ∨` dropdown.
//! - Row 2: 4 minimalist pill tabs (`插件` | `应用` | `助手` | `技能`) + right `管理 ↗` link.
//! - Row 3+: Borderless 2-column rows (`40×40` rounded-square icon, title + optional badge,
//!   single-line truncated description, clean `+` / `✓` trailing action) with whisper-soft hover.

use fabushi_harness::apps::{HostedInstalledAppRecord, InstalledAppRecord, InstalledAppStatus};
use fabushi_harness::marketplace::{
    OpenBotAgentCatalogItem, OpenBotSkillCatalogItem, SKILL_CATEGORIES,
};
use fabushi_ui_specs::contracts::avatar::{AvatarHue, AvatarMood};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::AppStoreMiniAppEntry;
use gpui_telegram_proto::miniapp_package_contracts::{AppCatalogItemDto, AppDistributionKind};

use crate::components::avatar::render_canonical_bot_avatar;
use crate::components::bots::fapp_host::is_fabushi_app_uri;
use crate::components::bots::fapp_host_ui::FappManageAction;
use crate::components::ui::{ImeAnchorKey, render_unified_single_line_input};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::content_hub::app_store_view::{
    format_miniapp_subtitle, miniapp_entry_matches_hosted_record,
};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, openbot_primary_cta_btn, openbot_secondary_btn,
};
use crate::views::content_hub::marketplace_state::{
    MarketplaceAppEntry, MarketplaceBotSummary, MarketplaceNavTab, MarketplacePersonalSkill,
    MarketplaceRoute, category_localized_label,
};
use crate::views::content_hub::marketplace_view::{
    render_agent_detail_page, render_agent_group_page, render_app_detail_page,
    render_app_group_page, render_app_logo_tile, render_custom_server_form_page,
    render_no_match_plush_state, render_skill_detail_page, render_skill_group_page,
    route_crumb_label, trigger_connect_for_app,
};
use crate::views::content_hub::marketplace_wizard_modal::render_connector_wizard_modal;
use crate::views::content_hub::miniapp_publish_modal::{MiniAppStudioTab, badge_pill};
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubSection, ContentHubWorkspace,
    PendingPluginArchiveImport,
};
use crate::views::settings::SettingsPluginsTab;

const CODEX_PLUGINS_MAX_WIDTH: f32 = 980.0;
const FEATURED_PLUGIN_LIMIT: usize = 8;
const NEW_PLUGIN_LIMIT: usize = 8;
const CATEGORY_PLUGIN_LIMIT: usize = 6;

fn normalize_primary_tab(tab: MarketplaceNavTab) -> MarketplaceNavTab {
    match tab {
        MarketplaceNavTab::Plugins => MarketplaceNavTab::Plugins,
        MarketplaceNavTab::Agents => MarketplaceNavTab::Agents,
        MarketplaceNavTab::Skills => MarketplaceNavTab::Skills,
        MarketplaceNavTab::Apps
        | MarketplaceNavTab::MiniApps
        | MarketplaceNavTab::Books
        | MarketplaceNavTab::Games => MarketplaceNavTab::Apps,
    }
}

fn settings_tab_for_nav(tab: MarketplaceNavTab) -> SettingsPluginsTab {
    match normalize_primary_tab(tab) {
        MarketplaceNavTab::Plugins => SettingsPluginsTab::Plugins,
        MarketplaceNavTab::Apps => SettingsPluginsTab::Apps,
        MarketplaceNavTab::Agents => SettingsPluginsTab::Assistants,
        MarketplaceNavTab::Skills => SettingsPluginsTab::Skills,
        _ => SettingsPluginsTab::Plugins,
    }
}

fn row_hover_rgba(is_dark: bool) -> Rgba {
    if is_dark {
        rgba(0xFFFFFF0D)
    } else {
        rgba(0x0000000A)
    }
}

fn active_tab_pill_rgba(is_dark: bool) -> Rgba {
    if is_dark {
        rgba(0xFFFFFF1A)
    } else {
        rgba(0x00000012)
    }
}

fn subtle_badge_rgba(is_dark: bool) -> Rgba {
    if is_dark {
        rgba(0xFFFFFF14)
    } else {
        rgba(0x0000000D)
    }
}

fn icon_tile_tint_rgba(accent_rgb: u32, is_dark: bool) -> Rgba {
    let alpha = if is_dark { 0x26 } else { 0x1A };
    rgba((accent_rgb << 8) | alpha)
}

fn installed_fapp_has_ui(rec: &InstalledAppRecord) -> bool {
    rec.manifest.entry.web_index.is_some()
        || rec.manifest.entry.web_dir.is_some()
        || rec.manifest.entry.ui_schema.is_some()
}

fn installed_fapp_is_zero_token(rec: &InstalledAppRecord) -> bool {
    !rec.manifest.contributions.workflows.is_empty() || rec.manifest.entry.logic_wasm.is_some()
}

fn miniapp_matches_hosted_catalog_item(
    entry: &AppStoreMiniAppEntry,
    item: &AppCatalogItemDto,
) -> bool {
    if item.distribution_kind != AppDistributionKind::HostedUrl {
        return false;
    }
    let entry_origin = browser_policy::destination_origin(entry.web_url.trim());
    let item_origin = item.hosted_web.as_ref().and_then(|hw| {
        browser_policy::destination_origin(hw.canonical_origin.trim())
            .or_else(|| browser_policy::destination_origin(hw.launch_url.trim()))
    });
    if matches!(
        (entry_origin.as_deref(), item_origin.as_deref()),
        (Some(eo), Some(io)) if eo.eq_ignore_ascii_case(io)
    ) {
        return true;
    }
    !entry.short_name.trim().is_empty() && entry.short_name.eq_ignore_ascii_case(&item.slug)
}

fn skill_category_visual(category: &str) -> (IconName, u32) {
    match category.trim().to_ascii_lowercase().as_str() {
        "coding" => (IconName::TerminalMcp, 0x3B82F6),
        "documents" => (IconName::FileDoc, 0x6366F1),
        "design" => (IconName::HubSparkles, 0xEC4899),
        "research" => (IconName::Search, 0x14B8A6),
        "data-analytics" => (IconName::Poll, 0xF59E0B),
        "automation" => (IconName::WorkflowZap, 0x22C55E),
        "productivity" => (IconName::HubScenes, 0x8B5CF6),
        _ => (IconName::FileDoc, 0x64748B),
    }
}

fn render_codex_two_col_grid(items: Vec<AnyElement>) -> Div {
    let mut grid = div().w_full().flex().flex_col().gap(px(4.0));
    let mut iter = items.into_iter();
    while let Some(left) = iter.next() {
        let right = iter.next();
        grid = grid.child(
            div()
                .w_full()
                .flex()
                .gap(px(24.0))
                .child(div().flex_1().min_w(px(0.0)).child(left))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .when_some(right, |slot, el| slot.child(el)),
                ),
        );
    }
    grid
}

fn render_section_header(
    title: impl Into<SharedString>,
    show_chevron: bool,
    see_all: Option<(
        SharedString,
        &'static str,
        Box<dyn Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>)>,
    )>,
    pal: TdesktopThemePalette,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let title_str: SharedString = title.into();
    let text_pri = ob.text_primary();
    let text_sec = ob.text_secondary();
    let text_mut = ob.text_muted();

    let mut header = div()
        .w_full()
        .mt(px(24.0))
        .mb(px(10.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text_sec)
                .child(title_str)
                .when(show_chevron, |el| {
                    el.child(div().text_size(px(14.0)).text_color(text_mut).child("›"))
                }),
        );

    if let Some((btn_id, btn_label, on_click)) = see_all {
        header = header.child(
            div()
                .id(btn_id)
                .cursor_pointer()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(text_mut)
                .hover(move |s| s.text_color(text_pri))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        on_click(this, cx);
                        cx.notify();
                    }),
                )
                .child(btn_label),
        );
    }

    header
}

fn render_inline_badge(label: impl Into<SharedString>, pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(999.0))
        .bg(subtle_badge_rgba(is_dark))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ob.text_secondary())
        .child(label.into())
}

fn render_trailing_plus_btn(
    id: impl Into<ElementId>,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>) + 'static,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(17.0))
        .font_weight(FontWeight::NORMAL)
        .text_color(ob.text_secondary())
        .hover(move |s| s.bg(hover_bg).text_color(text_pri))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.marketplace.add_menu_open = false;
                on_click(this, cx);
            }),
        )
        .child("+")
}

fn render_trailing_check(pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    div()
        .flex_shrink_0()
        .w(px(28.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .child(tg_icon_rgba(IconName::SelectCheck, 15.0, ob.text_muted()))
}

fn render_trailing_check_btn(
    id: impl Into<ElementId>,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>) + 'static,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.marketplace.add_menu_open = false;
                on_click(this, cx);
            }),
        )
        .child(tg_icon_rgba(IconName::SelectCheck, 15.0, ob.text_muted()))
}

fn render_trailing_busy(pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    div()
        .flex_shrink_0()
        .w(px(28.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.0))
        .text_color(ob.text_muted())
        .child("…")
}

fn render_codex_item_row(
    id: impl Into<ElementId>,
    icon: AnyElement,
    title: impl Into<SharedString>,
    badge: Option<String>,
    description: impl Into<SharedString>,
    trailing: AnyElement,
    pal: TdesktopThemePalette,
    on_row_click: impl Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>) + 'static,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = row_hover_rgba(pal.mode.is_dark());
    let title_str: SharedString = title.into();
    let desc_str: SharedString = description.into();

    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(10.0))
        .py(px(10.0))
        .rounded(px(12.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.marketplace.add_menu_open = false;
                on_row_click(this, cx);
            }),
        )
        .child(icon)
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
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(title_str),
                        )
                        .when_some(badge, |row, tag| row.child(render_inline_badge(tag, pal))),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(desc_str),
                ),
        )
        .child(trailing)
}

fn render_emoji_or_icon_tile(
    emoji: Option<&str>,
    fallback_icon: IconName,
    accent_rgb: u32,
    pal: TdesktopThemePalette,
) -> AnyElement {
    let is_dark = pal.mode.is_dark();
    let bg = icon_tile_tint_rgba(accent_rgb, is_dark);
    let tile = div()
        .w(px(40.0))
        .h(px(40.0))
        .flex_shrink_0()
        .rounded(px(10.0))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden();

    if let Some(em) = emoji.map(str::trim).filter(|s| !s.is_empty()) {
        tile.text_size(px(19.0))
            .child(em.to_string())
            .into_any_element()
    } else {
        tile.child(tg_icon_rgba(fallback_icon, 19.0, rgb(accent_rgb)))
            .into_any_element()
    }
}

fn render_dropdown_item(
    id: &'static str,
    icon_prefix: &'static str,
    label: &'static str,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>) + 'static,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(9.0))
        .text_size(px(13.0))
        .text_color(ob.text_primary())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.marketplace.add_menu_open = false;
                on_click(this, cx);
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(18.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.5))
                .text_color(ob.text_secondary())
                .child(icon_prefix),
        )
        .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
}

fn render_add_dropdown_popover(
    display_tab: MarketplaceNavTab,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let mut card = div()
        .id("codex-plugins-add-popover")
        .w(px(216.0))
        .p(px(6.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .shadow(pal.popover_shadows())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_this, _, _, cx| {
                cx.stop_propagation();
            }),
        );

    if display_tab == MarketplaceNavTab::Skills {
        card = card
            .child(render_dropdown_item(
                "codex-add-create-skill",
                "✦",
                tr_str(lang, "创建技能", "Create skill"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::OpenPluginsSettings {
                        initial_tab: SettingsPluginsTab::Skills,
                    });
                },
                cx,
            ))
            .child(render_dropdown_item(
                "codex-add-upload-zip-skills",
                "📦",
                tr_str(lang, "上传插件压缩包 (.zip)", "Upload plugin (.zip)"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::PickAndImportPluginArchive);
                },
                cx,
            ));
    } else {
        card = card
            .child(render_dropdown_item(
                "codex-add-create-plugin",
                "⊕",
                tr_str(lang, "创建插件 / 发布", "Create / Publish plugin"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                        initial_tab: MiniAppStudioTab::FappPackage,
                    });
                },
                cx,
            ))
            .child(render_dropdown_item(
                "codex-add-create-assistant",
                "🤖",
                tr_str(lang, "创建助手", "Create assistant"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::OpenCreateAssistantModal);
                },
                cx,
            ))
            .child(render_dropdown_item(
                "codex-add-upload-zip",
                "📦",
                tr_str(lang, "上传插件压缩包 (.zip)", "Upload plugin (.zip)"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::PickAndImportPluginArchive);
                },
                cx,
            ))
            .child(render_dropdown_item(
                "codex-add-custom-mcp",
                "🔌",
                tr_str(lang, "添加自定义 MCP 服务器", "Add custom MCP server"),
                pal,
                |this, _cx| {
                    this.marketplace.custom_form.reset_new();
                    this.marketplace
                        .push_route(MarketplaceRoute::CustomServerForm {
                            edit_server_id: None,
                        });
                },
                cx,
            ))
            .child(render_dropdown_item(
                "codex-add-web-app",
                "🌐",
                tr_str(lang, "添加网页应用", "Add web app"),
                pal,
                |_this, cx| {
                    cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                        initial_tab: MiniAppStudioTab::Website,
                    });
                },
                cx,
            ));
    }

    deferred(
        div()
            .absolute()
            .top(px(40.0))
            .right_0()
            .occlude()
            .child(card),
    )
    .with_priority(52)
    .into_any_element()
}

fn render_top_header_row(
    ws: &ContentHubWorkspace,
    display_tab: MarketplaceNavTab,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let search_focused = ws.active_input == ContentHubInputTarget::MarketplaceSearch;
    let search_field = &ws.marketplace.search;
    let preedit_opt = if search_focused {
        search_field.ime_preedit.clone()
    } else {
        None
    };
    let selected_all =
        search_focused && search_field.select_all && !search_field.text.is_empty();
    let has_search_text = !search_field.text.is_empty();
    let placeholder = match display_tab {
        MarketplaceNavTab::Plugins => tr_str(lang, "搜索插件", "Search plugins"),
        MarketplaceNavTab::Apps => tr_str(lang, "搜索应用", "Search apps"),
        MarketplaceNavTab::Agents => tr_str(lang, "搜索助手", "Search assistants"),
        MarketplaceNavTab::Skills => tr_str(lang, "搜索技能", "Search skills"),
        _ => tr_str(lang, "搜索插件", "Search plugins"),
    };
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let add_menu_open = ws.marketplace.add_menu_open;

    div()
        .w_full()
        .pb(px(14.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(24.0))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "插件", "Plugins")),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(10.0))
                // Pill search input
                .child(
                    div()
                        .id("codex-plugins-search-box")
                        .cursor_text()
                        .w(px(236.0))
                        .h(px(34.0))
                        .px(px(12.0))
                        .rounded(px(999.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(if search_focused {
                            ob.text_muted()
                        } else {
                            ob.border_hairline()
                        })
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.marketplace.add_menu_open = false;
                                this.focus_input(ContentHubInputTarget::MarketplaceSearch, cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::Search, 14.0, ob.text_muted()))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .child(render_unified_single_line_input(
                                    &search_field.text,
                                    preedit_opt.as_deref(),
                                    placeholder,
                                    search_focused,
                                    false,
                                    selected_all,
                                    13.0,
                                    ImeAnchorKey::ContentHubInput,
                                    &pal,
                                )),
                        )
                        .when(has_search_text, |box_el| {
                            box_el.child(
                                div()
                                    .id("codex-plugins-search-clear")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(999.0))
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.marketplace.search.clear();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon_rgba(IconName::Close, 11.0, ob.text_muted())),
                            )
                        }),
                )
                // Refresh icon button
                .child(
                    div()
                        .id("codex-plugins-refresh-btn")
                        .cursor_pointer()
                        .w(px(32.0))
                        .h(px(32.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(hover_bg).text_color(text_pri))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(16.0))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.marketplace.add_menu_open = false;
                                cx.emit(ContentHubEvent::RefreshMarketplaceState);
                                cx.emit(ContentHubEvent::RefreshCatalog(
                                    ContentHubSection::AppStore,
                                ));
                                cx.notify();
                            }),
                        )
                        .child("↻"),
                )
                // Primary monochrome pill dropdown `添加 ∨`
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("codex-plugins-add-btn")
                                .cursor_pointer()
                                .h(px(34.0))
                                .px(px(14.0))
                                .rounded(px(999.0))
                                .bg(ob.surface_light())
                                .text_color(ob.text_on_light())
                                .hover(|s| s.opacity(0.86))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(5.0))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .whitespace_nowrap()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.marketplace.add_menu_open =
                                            !this.marketplace.add_menu_open;
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "添加", "Add"))
                                .child(tg_icon_rgba(
                                    IconName::ChevronDown,
                                    11.5,
                                    ob.text_on_light(),
                                )),
                        )
                        .when(add_menu_open, |wrap| {
                            wrap.child(render_add_dropdown_popover(display_tab, pal, lang, cx))
                        }),
                ),
        )
}

fn render_tabs_and_manage_row(
    display_tab: MarketplaceNavTab,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let pill_active_bg = active_tab_pill_rgba(is_dark);
    let text_pri = ob.text_primary();
    let text_sec = ob.text_secondary();
    let text_mut = ob.text_muted();
    let settings_tab = settings_tab_for_nav(display_tab);

    div()
        .w_full()
        .pb(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .children(MarketplaceNavTab::PRIMARY_TABS.into_iter().map(|tab| {
                    let active = display_tab == tab;
                    div()
                        .id(SharedString::from(format!(
                            "codex-plugins-tab-{}",
                            tab.slug()
                        )))
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(5.5))
                        .rounded(px(999.0))
                        .when(active, |el| el.bg(pill_active_bg))
                        .when(!active, |el| el.hover(move |s| s.text_color(text_pri)))
                        .text_size(px(13.5))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active { text_pri } else { text_mut })
                        .whitespace_nowrap()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_marketplace_tab_with_refresh(tab, cx);
                            }),
                        )
                        .child(tab.localized_label(lang))
                })),
        )
        .child(
            div()
                .id("codex-plugins-manage-link")
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .text_size(px(13.0))
                .text_color(text_sec)
                .hover(move |s| s.text_color(text_pri))
                .whitespace_nowrap()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.marketplace.add_menu_open = false;
                        cx.emit(ContentHubEvent::OpenPluginsSettings {
                            initial_tab: settings_tab,
                        });
                    }),
                )
                .child(tr_str(lang, "管理 ↗", "Manage ↗")),
        )
}

fn render_subroute_back_bar(
    ws: &ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let stack_snap = ws.marketplace.stack.clone();
    let last_idx = stack_snap.len().saturating_sub(1);

    let mut bar = div()
        .w_full()
        .pb(px(16.0))
        .mb(px(8.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .id("codex-plugins-back-btn")
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(999.0))
                .bg(ob.bg_control())
                .hover(move |s| s.bg(hover_bg).text_color(text_pri))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_secondary())
                .whitespace_nowrap()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.marketplace.pop_route();
                        cx.notify();
                    }),
                )
                .child(tr_str(lang, "← 返回插件", "← Back to Plugins")),
        );

    for (idx, route) in stack_snap.iter().enumerate().skip(1) {
        let lbl = route_crumb_label(ws, route, lang);
        bar = bar.child(
            div()
                .flex_shrink_0()
                .text_size(px(13.0))
                .text_color(ob.text_muted())
                .child("›"),
        );
        if idx < last_idx {
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("codex-plugins-crumb-{idx}")))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(hover_bg).text_color(text_pri))
                    .text_size(px(13.0))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.marketplace.back_to(idx);
                            cx.notify();
                        }),
                    )
                    .child(lbl),
            );
        } else {
            bar = bar.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(lbl),
            );
        }
    }

    bar
}

fn render_plugin_import_preview_card(
    staged: &PendingPluginArchiveImport,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let preview = &staged.preview;
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let accent = ob.accent();
    let is_installing = staged.is_installing;
    let scan_ok = preview.security_scan.passed;

    let kind_label = preview.package_kind.display_label(is_zh);
    let format_badge = format!(".{}", preview.source_format.as_str());
    let file_summary = if is_zh {
        format!(
            "{} · {} 个文件 · ID: {}",
            staged.file_name, preview.file_count, preview.app_id
        )
    } else {
        format!(
            "{} · {} file(s) · ID: {}",
            staged.file_name, preview.file_count, preview.app_id
        )
    };

    apple_grouped_card(pal)
        .w_full()
        .mt(px(12.0))
        .p(px(16.0))
        .border_color(Rgba { a: 0.45, ..accent })
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(format!("{} v{}", preview.name, preview.version)),
                                )
                                .child(badge_pill(
                                    kind_label,
                                    accent,
                                    Rgba { a: 0.14, ..accent },
                                    Rgba { a: 0.30, ..accent },
                                ))
                                .child(badge_pill(
                                    format_badge,
                                    ob.text_secondary(),
                                    ob.bg_control_active(),
                                    ob.border_hairline(),
                                ))
                                .child(if scan_ok {
                                    badge_pill(
                                        tr_str(lang, "✓ 安全扫描通过", "✓ Security Scan Passed"),
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.30, ..succ },
                                    )
                                } else {
                                    badge_pill(
                                        tr_str(lang, "⚠ 存在安全阻断", "⚠ Security Blocked"),
                                        danger,
                                        Rgba { a: 0.14, ..danger },
                                        Rgba { a: 0.32, ..danger },
                                    )
                                })
                                .when(preview.auto_generated_manifest, |row| {
                                    row.child(badge_pill(
                                        tr_str(lang, "标准压缩包自动识别", "Auto-Wrapped Archive"),
                                        ob.text_secondary(),
                                        ob.bg_control(),
                                        ob.border_hairline(),
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(file_summary),
                        ),
                )
                .child(
                    openbot_secondary_btn(
                        "codex-plugin-import-cancel-btn",
                        tr_str(lang, "取消", "Cancel"),
                        pal,
                    )
                    .px(px(9.0))
                    .py(px(4.0))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _, _, cx| {
                            cx.emit(ContentHubEvent::CancelImportPluginArchive);
                        }),
                    ),
                ),
        )
        .when(!preview.description.trim().is_empty(), |col| {
            col.child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.text_secondary())
                    .child(preview.description.clone()),
            )
        })
        .when_some(preview.already_installed_version.clone(), |col, old_ver| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.10, ..accent })
                    .border_1()
                    .border_color(Rgba { a: 0.25, ..accent })
                    .text_size(px(11.5))
                    .text_color(accent)
                    .child(if is_zh {
                        format!(
                            "已安装 v{old_ver}，确认安装将安全升级至 v{}（支持一键回滚）",
                            preview.version
                        )
                    } else {
                        format!(
                            "Already installed v{old_ver} — installing upgrades to v{} (rollback supported)",
                            preview.version
                        )
                    }),
            )
        })
        .when(!preview.skills.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(preview.skills.iter().map(|sk| {
                        badge_pill(
                            format!("${} · {}", sk.slug, sk.title),
                            succ,
                            Rgba { a: 0.12, ..succ },
                            Rgba { a: 0.28, ..succ },
                        )
                    })),
            )
        })
        .when(!preview.mcp_servers.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(preview.mcp_servers.iter().map(|srv| {
                        badge_pill(
                            format!("MCP · {} [{}]", srv.name, srv.transport.to_uppercase()),
                            ob.text_primary(),
                            ob.bg_control(),
                            ob.border_hairline(),
                        )
                    })),
            )
        })
        .when(!preview.hooks.is_empty(), |col| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..warn })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..warn })
                    .text_size(px(11.5))
                    .text_color(warn)
                    .child(if is_zh {
                        format!(
                            "检测到 {} 条生命周期 Hook：导入时不会自动执行外部命令。",
                            preview.hooks.len()
                        )
                    } else {
                        format!(
                            "Detected {} lifecycle hook(s): recorded for review, never auto-executed on import.",
                            preview.hooks.len()
                        )
                    }),
            )
        })
        .when(!preview.warnings.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .children(preview.warnings.iter().map(|w| {
                        div()
                            .text_size(px(11.0))
                            .text_color(warn)
                            .child(format!("• {w}"))
                    })),
            )
        })
        .when_some(staged.error.clone(), |col, err| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    openbot_primary_cta_btn(
                        "codex-plugin-import-confirm-local",
                        if is_installing {
                            tr_str(lang, "正在安装…", "Installing…")
                        } else {
                            tr_str(lang, "立即本地安装并使用", "Install Locally")
                        },
                        pal,
                    )
                    .when(is_installing || !scan_ok, |el| el.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            if is_installing || !scan_ok {
                                return;
                            }
                            cx.emit(ContentHubEvent::ConfirmImportPluginArchive {
                                publish_to_store: false,
                            });
                        }),
                    ),
                )
                .child(
                    openbot_secondary_btn(
                        "codex-plugin-import-submit-store",
                        tr_str(lang, "提交发布到商店", "Submit to Store"),
                        pal,
                    )
                    .when(is_installing || !scan_ok, |el| el.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            if is_installing || !scan_ok {
                                return;
                            }
                            cx.emit(ContentHubEvent::ConfirmImportPluginArchive {
                                publish_to_store: true,
                            });
                        }),
                    ),
                ),
        )
}

fn interactive_swipe_badge_from_proto(
    spec: Option<&gpui_telegram_proto::miniapp_package_contracts::InteractivePluginSpec>,
    distribution_kind: gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind,
    category: &str,
    lang: &str,
) -> Option<String> {
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppDistributionKind, CameraTourMode, InteractiveAssetKind,
    };

    if let Some(s) = spec {
        let base = match s.asset_kind {
            InteractiveAssetKind::Scene3d => tr_str(lang, "3D 场景", "3D Scene"),
            InteractiveAssetKind::Game3d => tr_str(lang, "3D 游戏", "3D Game"),
            InteractiveAssetKind::Game2d => tr_str(lang, "2D 游戏", "2D Game"),
            InteractiveAssetKind::Animation2d => tr_str(lang, "2D 动画", "2D Animation"),
            InteractiveAssetKind::WebGame => tr_str(lang, "在线 Web 游戏", "Web Game"),
            InteractiveAssetKind::UiPlugin => {
                if distribution_kind == AppDistributionKind::HostedUrl {
                    tr_str(lang, "在线 Web 应用", "Web App")
                } else {
                    tr_str(lang, "UI 插件", "UI Plugin")
                }
            }
        };
        let has_tour = s
            .tour
            .as_ref()
            .is_some_and(|t| t.supported && t.mode != CameraTourMode::None);
        return Some(if has_tour {
            format!("{base} · {}", tr_str(lang, "含自动游览", "Auto Tour"))
        } else {
            base.to_string()
        });
    }
    if distribution_kind == AppDistributionKind::HostedUrl && category.eq_ignore_ascii_case("game")
    {
        return Some(tr_str(lang, "在线 Web 游戏", "Web Game").to_string());
    }
    None
}

fn interactive_swipe_badge_from_harness(
    spec: Option<&fabushi_harness::apps::InteractivePluginSpec>,
    lang: &str,
) -> Option<String> {
    let s = spec?;
    let base = match s.asset_kind {
        fabushi_harness::apps::InteractiveAssetKind::Scene3d => tr_str(lang, "3D 场景", "3D Scene"),
        fabushi_harness::apps::InteractiveAssetKind::Game3d => tr_str(lang, "3D 游戏", "3D Game"),
        fabushi_harness::apps::InteractiveAssetKind::Game2d => tr_str(lang, "2D 游戏", "2D Game"),
        fabushi_harness::apps::InteractiveAssetKind::Animation2d => {
            tr_str(lang, "2D 动画", "2D Animation")
        }
        fabushi_harness::apps::InteractiveAssetKind::WebGame => {
            tr_str(lang, "在线 Web 游戏", "Web Game")
        }
        fabushi_harness::apps::InteractiveAssetKind::UiPlugin => {
            tr_str(lang, "UI 插件", "UI Plugin")
        }
    };
    let has_tour = s.tour.as_ref().is_some_and(|t| {
        t.supported && t.mode != fabushi_harness::apps::CameraTourMode::None
    });
    Some(if has_tour {
        format!("{base} · {}", tr_str(lang, "含自动游览", "Auto Tour"))
    } else {
        base.to_string()
    })
}

fn render_swipe_experience_chip(
    id: impl Into<ElementId>,
    app_id: String,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(8.5))
        .py(px(3.5))
        .rounded(px(999.0))
        .bg(rgba(0xFE2C551E))
        .border_1()
        .border_color(rgba(0xFE2C5555))
        .hover(|s| s.bg(rgba(0xFE2C5532)))
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if pal.mode.is_dark() {
            rgb(0xFDA4AF)
        } else {
            ob.accent()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ContentHubEvent::OpenCreationDetail {
                    section: ContentHubSection::AppStore,
                    creation_id: app_id.clone(),
                    action: Some("open_in_swipe_feed".to_string()),
                });
            }),
        )
        .child(tr_str(lang, "刷一刷体验", "Swipe"))
        .into_any_element()
}

fn render_installed_fapp_plugin_row(
    rec: &InstalledAppRecord,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let app_id = rec.app_id.clone();
    let app_id_swipe = rec.app_id.clone();
    let has_ui = installed_fapp_has_ui(rec) || rec.manifest.is_swipe_feed_eligible();
    let badge = if rec.status != InstalledAppStatus::Active {
        Some(tr_str(lang, "已停用", "Disabled").to_string())
    } else if let Some(ib) =
        interactive_swipe_badge_from_harness(rec.manifest.interactive.as_ref(), lang)
    {
        Some(ib)
    } else if installed_fapp_is_zero_token(rec) {
        Some("0-Token".to_string())
    } else {
        Some(format!("v{}", rec.version))
    };
    let desc = if !rec.manifest.description.trim().is_empty() {
        rec.manifest.description.clone()
    } else {
        format!("v{} · {}", rec.version, rec.slug)
    };
    let icon = render_emoji_or_icon_tile(
        rec.manifest.icon_emoji.as_deref(),
        IconName::MarketplacePlug,
        0x22C55E,
        pal,
    );
    let trailing: AnyElement = if has_ui && rec.status == InstalledAppStatus::Active {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(render_swipe_experience_chip(
                SharedString::from(format!("codex-installed-swipe-{}", rec.app_id)),
                app_id_swipe,
                pal,
                lang,
                cx,
            ))
            .child(render_trailing_check(pal))
            .into_any_element()
    } else {
        render_trailing_check(pal).into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!("codex-installed-plugin-{}", rec.app_id)),
        icon,
        rec.name.clone(),
        badge,
        desc,
        trailing,
        pal,
        move |_this, cx| {
            if has_ui {
                cx.emit(ContentHubEvent::FappManage(
                    FappManageAction::LaunchOffline {
                        app_id: app_id.clone(),
                    },
                ));
            } else {
                cx.emit(ContentHubEvent::OpenPluginsSettings {
                    initial_tab: SettingsPluginsTab::Plugins,
                });
            }
        },
        cx,
    )
    .into_any_element()
}

fn render_catalog_fapp_plugin_row(
    item: &AppCatalogItemDto,
    installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let app_id_row = item.id.clone();
    let ver_row = item.version.clone();
    let app_id_btn = item.id.clone();
    let ver_btn = item.version.clone();
    let app_id_swipe = item.id.clone();
    let swipe_eligible = item.is_swipe_feed_eligible();
    let interactive_badge = interactive_swipe_badge_from_proto(
        item.interactive.as_ref(),
        item.distribution_kind,
        &item.category,
        lang,
    );
    let badge = if let Some(ib) = interactive_badge {
        if installed {
            Some(format!("{ib} · {}", tr_str(lang, "已安装", "Installed")))
        } else {
            Some(ib)
        }
    } else if installed {
        Some(tr_str(lang, "已安装", "Installed").to_string())
    } else {
        Some(format!("v{}", item.version))
    };
    let desc = if !item.description.trim().is_empty() {
        item.description.clone()
    } else {
        tr_str(lang, "本地可安装插件包", "Installable local plugin package").to_string()
    };
    let icon = render_emoji_or_icon_tile(
        item.icon_emoji.as_deref(),
        IconName::MarketplacePlug,
        0x6366F1,
        pal,
    );
    let trailing_primary: AnyElement = if installed {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("codex-fapp-install-{}", item.id)),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::InstallFappAndLaunch {
                    app_id: app_id_btn.clone(),
                    version: ver_btn.clone(),
                });
            },
            cx,
        )
        .into_any_element()
    };
    let trailing: AnyElement = if swipe_eligible {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(render_swipe_experience_chip(
                SharedString::from(format!("codex-fapp-swipe-{}", item.id)),
                app_id_swipe,
                pal,
                lang,
                cx,
            ))
            .child(trailing_primary)
            .into_any_element()
    } else {
        trailing_primary
    };

    render_codex_item_row(
        SharedString::from(format!("codex-fapp-row-{}", item.id)),
        icon,
        item.name.clone(),
        badge,
        desc,
        trailing,
        pal,
        move |_this, cx| {
            if installed {
                cx.emit(ContentHubEvent::FappManage(
                    FappManageAction::LaunchOffline {
                        app_id: app_id_row.clone(),
                    },
                ));
            } else {
                cx.emit(ContentHubEvent::InstallFappAndLaunch {
                    app_id: app_id_row.clone(),
                    version: ver_row.clone(),
                });
            }
        },
        cx,
    )
    .into_any_element()
}

fn render_marketplace_app_entry_row(
    id_prefix: &'static str,
    app: &MarketplaceAppEntry,
    connected: bool,
    connecting: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let app_id = app.id();
    let app_id_open = app_id.clone();
    let app_for_connect = app.clone();
    let badge = if matches!(app, MarketplaceAppEntry::Custom(_)) {
        Some("MCP".to_string())
    } else {
        None
    };

    let trailing: AnyElement = if connecting {
        render_trailing_busy(pal).into_any_element()
    } else if connected {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("{id_prefix}-add-{app_id}")),
            pal,
            move |this, cx| {
                trigger_connect_for_app(this, &app_for_connect, true, cx);
            },
            cx,
        )
        .into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!("{id_prefix}-row-{app_id}")),
        render_app_logo_tile(app, 40.0).into_any_element(),
        app.name().to_string(),
        badge,
        app.localized_tagline(lang),
        trailing,
        pal,
        move |this, cx| {
            this.marketplace.open_setup_for_app(&app_id_open);
            this.marketplace.push_route(MarketplaceRoute::AppDetail {
                app_id: app_id_open.clone(),
            });
            cx.notify();
        },
        cx,
    )
    .into_any_element()
}

fn render_plugins_tab_body(
    ws: &ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let q = ws.marketplace.search.text.trim().to_lowercase();
    let searching = !q.is_empty();
    let connecting_id = ws.marketplace.connecting_app_id.clone();

    let installed_fapps: Vec<&InstalledAppRecord> = ws
        .installed_fapp_records
        .iter()
        .filter(|rec| {
            q.is_empty()
                || rec.name.to_lowercase().contains(&q)
                || rec.slug.to_lowercase().contains(&q)
                || rec.manifest.description.to_lowercase().contains(&q)
        })
        .collect();

    let catalog_fapps: Vec<AppCatalogItemDto> = ws
        .available_fapp_catalog()
        .into_iter()
        .filter(|item| item.distribution_kind == AppDistributionKind::FappBundle)
        .filter(|item| {
            q.is_empty()
                || item.name.to_lowercase().contains(&q)
                || item.slug.to_lowercase().contains(&q)
                || item.description.to_lowercase().contains(&q)
                || item.category.to_lowercase().contains(&q)
        })
        .collect();

    let integrations = ws.marketplace.filtered_plugin_integrations(lang);

    let mut col = div().w_full().flex().flex_col();

    // 1. 已安装 (Installed .zip/.fapp plugins)
    if !installed_fapps.is_empty() {
        let rows: Vec<AnyElement> = installed_fapps
            .iter()
            .map(|rec| render_installed_fapp_plugin_row(rec, pal, lang, cx))
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "已安装", "Installed"),
                false,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    // 2. 热门 › (Remote .fapp bundle plugins + featured MCP plugin integrations)
    let mut featured_rows: Vec<AnyElement> = Vec::new();
    for item in &catalog_fapps {
        let is_installed = ws
            .installed_fapp_records
            .iter()
            .any(|r| r.app_id == item.id);
        featured_rows.push(render_catalog_fapp_plugin_row(
            item,
            is_installed,
            pal,
            lang,
            cx,
        ));
    }

    let featured_limit = if searching {
        integrations.len()
    } else {
        FEATURED_PLUGIN_LIMIT
    };
    for app in integrations.iter().take(featured_limit) {
        let aid = app.id();
        let connected = ws.marketplace.is_app_connected(&aid);
        let connecting = connecting_id.as_deref() == Some(aid.as_str());
        featured_rows.push(render_marketplace_app_entry_row(
            "codex-plugin-feat",
            app,
            connected,
            connecting,
            pal,
            lang,
            cx,
        ));
    }

    if !featured_rows.is_empty() {
        col = col
            .child(render_section_header(
                if searching {
                    tr_str(lang, "匹配插件", "Matching Plugins")
                } else {
                    tr_str(lang, "热门", "Featured")
                },
                !searching,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(featured_rows));
    }

    // 3. 新品推荐 › & 分类精选 › (shown when browsing without active search)
    if !searching && integrations.len() > FEATURED_PLUGIN_LIMIT {
        let new_slice: Vec<AnyElement> = integrations
            .iter()
            .skip(FEATURED_PLUGIN_LIMIT)
            .take(NEW_PLUGIN_LIMIT)
            .map(|app| {
                let aid = app.id();
                let connected = ws.marketplace.is_app_connected(&aid);
                let connecting = connecting_id.as_deref() == Some(aid.as_str());
                render_marketplace_app_entry_row(
                    "codex-plugin-new",
                    app,
                    connected,
                    connecting,
                    pal,
                    lang,
                    cx,
                )
            })
            .collect();
        if !new_slice.is_empty() {
            col = col
                .child(render_section_header(
                    tr_str(lang, "新品推荐", "New & Noteworthy"),
                    true,
                    None,
                    pal,
                    cx,
                ))
                .child(render_codex_two_col_grid(new_slice));
        }

        for &cat_slug in &SKILL_CATEGORIES {
            let bucket: Vec<&MarketplaceAppEntry> = integrations
                .iter()
                .filter(|a| a.category().eq_ignore_ascii_case(cat_slug))
                .collect();
            if bucket.is_empty() {
                continue;
            }
            let total = bucket.len();
            let cat_owned = cat_slug.to_string();
            let rows: Vec<AnyElement> = bucket
                .into_iter()
                .take(CATEGORY_PLUGIN_LIMIT)
                .map(|app| {
                    let aid = app.id();
                    let connected = ws.marketplace.is_app_connected(&aid);
                    let connecting = connecting_id.as_deref() == Some(aid.as_str());
                    render_marketplace_app_entry_row(
                        "codex-plugin-cat",
                        app,
                        connected,
                        connecting,
                        pal,
                        lang,
                        cx,
                    )
                })
                .collect();
            let see_all = (total > CATEGORY_PLUGIN_LIMIT).then(|| {
                (
                    SharedString::from(format!("codex-plugin-see-all-{cat_slug}")),
                    tr_str(lang, "查看全部", "See all"),
                    Box::new(
                        move |this: &mut ContentHubWorkspace, _cx: &mut Context<ContentHubWorkspace>| {
                            this.marketplace.push_route(MarketplaceRoute::AppGroup {
                                category: cat_owned.clone(),
                            });
                        },
                    )
                        as Box<dyn Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>)>,
                )
            });
            col = col
                .child(render_section_header(
                    category_localized_label(cat_slug, lang),
                    true,
                    see_all,
                    pal,
                    cx,
                ))
                .child(render_codex_two_col_grid(rows));
        }
    }

    if installed_fapps.is_empty() && catalog_fapps.is_empty() && integrations.is_empty() {
        let mut others = Vec::new();
        let apps_n = ws.marketplace.filtered_app_connectors(lang).len();
        let agents_n = ws.marketplace.filtered_agents().len();
        let skills_n = ws.marketplace.filtered_skills().len();
        if apps_n > 0 {
            others.push((MarketplaceNavTab::Apps, apps_n));
        }
        if agents_n > 0 {
            others.push((MarketplaceNavTab::Agents, agents_n));
        }
        if skills_n > 0 {
            others.push((MarketplaceNavTab::Skills, skills_n));
        }
        col = col.child(
            div().mt(px(20.0)).child(render_no_match_plush_state(
                tr_str(lang, "没有匹配的插件。", "No matching plugins."),
                others,
                pal,
                lang,
                cx,
            )),
        );
    }

    col
}

fn render_installed_hosted_app_row(
    rec: &HostedInstalledAppRecord,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let bot_un = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.bot_username.clone())
        .unwrap_or_default();
    let short_name = rec.slug.clone();
    let launch_url = rec.launch_url.clone();
    let desc = if !rec.manifest.description.trim().is_empty() {
        rec.manifest.description.clone()
    } else {
        rec.canonical_origin.clone()
    };
    let icon = render_emoji_or_icon_tile(
        rec.manifest.icon_emoji.as_deref(),
        IconName::CommunityGlobe,
        0x3B82F6,
        pal,
    );

    render_codex_item_row(
        SharedString::from(format!("codex-installed-hosted-{}", rec.app_id)),
        icon,
        rec.name.clone(),
        Some(tr_str(lang, "网页应用", "Web App").to_string()),
        desc,
        render_trailing_check(pal).into_any_element(),
        pal,
        move |_this, cx| {
            cx.emit(ContentHubEvent::LaunchMiniAppOnline {
                bot_username: bot_un.clone(),
                short_name: short_name.clone(),
                web_url: Some(launch_url.clone()),
            });
        },
        cx,
    )
    .into_any_element()
}

fn render_miniapp_entry_row(
    id_prefix: &'static str,
    entry: &AppStoreMiniAppEntry,
    installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let bot_row = entry.bot_username.clone();
    let short_row = entry.short_name.clone();
    let url_row = (!entry.web_url.trim().is_empty()).then(|| entry.web_url.clone());
    let bot_btn = bot_row.clone();
    let short_btn = short_row.clone();
    let url_btn = url_row.clone();
    let subtitle = format_miniapp_subtitle(&entry.bot_username, &entry.web_url, &entry.description);
    let icon = render_emoji_or_icon_tile(None, IconName::HubAppStore, 0x0EA5E9, pal);

    let trailing: AnyElement = if installed {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!(
                "{id_prefix}-add-{}-{}",
                entry.bot_username, entry.short_name
            )),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::LaunchMiniApp {
                    bot_username: bot_btn.clone(),
                    short_name: short_btn.clone(),
                    web_url: url_btn.clone(),
                });
            },
            cx,
        )
        .into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!(
            "{id_prefix}-row-{}-{}",
            entry.bot_username, entry.short_name
        )),
        icon,
        entry.title.clone(),
        Some(tr_str(lang, "小程序", "Mini App").to_string()),
        subtitle,
        trailing,
        pal,
        move |_this, cx| {
            cx.emit(ContentHubEvent::LaunchMiniApp {
                bot_username: bot_row.clone(),
                short_name: short_row.clone(),
                web_url: url_row.clone(),
            });
        },
        cx,
    )
    .into_any_element()
}

fn render_hosted_catalog_app_row(
    item: &AppCatalogItemDto,
    installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let item_row = item.clone();
    let item_btn = item.clone();
    let app_id_swipe = item.id.clone();
    let desc = if !item.description.trim().is_empty() {
        item.description.clone()
    } else {
        item.hosted_web
            .as_ref()
            .map(|h| h.canonical_origin.clone())
            .unwrap_or_else(|| tr_str(lang, "在线小程序应用", "Online web mini-app").to_string())
    };
    let badge = interactive_swipe_badge_from_proto(
        item.interactive.as_ref(),
        item.distribution_kind,
        &item.category,
        lang,
    )
    .or_else(|| Some(tr_str(lang, "在线 Web 应用", "Web App").to_string()));
    let icon = render_emoji_or_icon_tile(
        item.icon_emoji.as_deref(),
        IconName::CommunityGlobe,
        0x3B82F6,
        pal,
    );
    let trailing_primary: AnyElement = if installed {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("codex-hosted-add-{}", item.id)),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::LaunchStoreMiniAppItem(item_btn.clone()));
            },
            cx,
        )
        .into_any_element()
    };
    let trailing = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(render_swipe_experience_chip(
            SharedString::from(format!("codex-hosted-swipe-{}", item.id)),
            app_id_swipe,
            pal,
            lang,
            cx,
        ))
        .child(trailing_primary)
        .into_any_element();

    render_codex_item_row(
        SharedString::from(format!("codex-hosted-row-{}", item.id)),
        icon,
        item.name.clone(),
        badge,
        desc,
        trailing,
        pal,
        move |_this, cx| {
            cx.emit(ContentHubEvent::LaunchStoreMiniAppItem(item_row.clone()));
        },
        cx,
    )
    .into_any_element()
}

fn render_apps_tab_body(
    ws: &ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let q = ws.marketplace.search.text.trim().to_lowercase();
    let connecting_id = ws.marketplace.connecting_app_id.clone();

    let installed_hosted: Vec<&HostedInstalledAppRecord> = ws
        .installed_hosted_records
        .iter()
        .filter(|rec| {
            q.is_empty()
                || rec.name.to_lowercase().contains(&q)
                || rec.slug.to_lowercase().contains(&q)
                || rec.manifest.description.to_lowercase().contains(&q)
                || rec.canonical_origin.to_lowercase().contains(&q)
        })
        .collect();

    let installed_online_miniapps: Vec<&AppStoreMiniAppEntry> = ws
        .installed_miniapps
        .iter()
        .filter(|m| {
            !is_fabushi_app_uri(&m.web_url)
                && !ws
                    .installed_hosted_records
                    .iter()
                    .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
        })
        .filter(|m| {
            q.is_empty()
                || m.title.to_lowercase().contains(&q)
                || m.description.to_lowercase().contains(&q)
                || m.bot_username.to_lowercase().contains(&q)
        })
        .collect();

    let hosted_catalog: Vec<AppCatalogItemDto> = ws
        .available_fapp_catalog()
        .into_iter()
        .filter(|item| item.distribution_kind == AppDistributionKind::HostedUrl)
        .filter(|item| {
            q.is_empty()
                || item.name.to_lowercase().contains(&q)
                || item.slug.to_lowercase().contains(&q)
                || item.description.to_lowercase().contains(&q)
        })
        .collect();

    let raw_miniapps: &[AppStoreMiniAppEntry] = if !ws.appstore_catalog.mini_apps.is_empty() {
        &ws.appstore_catalog.mini_apps
    } else {
        &ws.local_miniapps_fallback
    };
    let catalog_miniapps: Vec<&AppStoreMiniAppEntry> = raw_miniapps
        .iter()
        .filter(|m| {
            !is_fabushi_app_uri(&m.web_url)
                && !ws
                    .installed_hosted_records
                    .iter()
                    .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
                && !hosted_catalog
                    .iter()
                    .any(|item| miniapp_matches_hosted_catalog_item(m, item))
        })
        .filter(|m| {
            q.is_empty()
                || m.title.to_lowercase().contains(&q)
                || m.description.to_lowercase().contains(&q)
                || m.bot_username.to_lowercase().contains(&q)
        })
        .collect();

    let connectors = ws.marketplace.filtered_app_connectors(lang);

    let mut col = div().w_full().flex().flex_col();

    // 1. 已安装应用 (Installed Mini-Apps & Hosted Web Apps)
    let mut installed_rows: Vec<AnyElement> = Vec::new();
    for rec in &installed_hosted {
        installed_rows.push(render_installed_hosted_app_row(rec, pal, lang, cx));
    }
    for entry in &installed_online_miniapps {
        installed_rows.push(render_miniapp_entry_row(
            "codex-inst-mapp",
            entry,
            true,
            pal,
            lang,
            cx,
        ));
    }
    if !installed_rows.is_empty() {
        col = col
            .child(render_section_header(
                tr_str(lang, "已安装应用", "Installed Apps"),
                false,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(installed_rows));
    }

    // 2. 热门应用 › (Online Mini-Apps catalog + Hosted URL catalog items)
    let mut popular_rows: Vec<AnyElement> = Vec::new();
    for item in &hosted_catalog {
        let is_inst = ws
            .installed_hosted_records
            .iter()
            .any(|r| r.app_id == item.id);
        popular_rows.push(render_hosted_catalog_app_row(item, is_inst, pal, lang, cx));
    }
    for entry in &catalog_miniapps {
        let is_inst = ws.installed_miniapps.iter().any(|im| {
            im.bot_username.eq_ignore_ascii_case(&entry.bot_username)
                && im.short_name.eq_ignore_ascii_case(&entry.short_name)
        });
        popular_rows.push(render_miniapp_entry_row(
            "codex-cat-mapp",
            entry,
            is_inst,
            pal,
            lang,
            cx,
        ));
    }
    if !popular_rows.is_empty() {
        col = col
            .child(render_section_header(
                tr_str(lang, "热门应用", "Featured Apps"),
                true,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(popular_rows));
    }

    // 3. 集成应用 › (First-party app connectors)
    if !connectors.is_empty() {
        let rows: Vec<AnyElement> = connectors
            .iter()
            .map(|app| {
                let aid = app.id();
                let connected = ws.marketplace.is_app_connected(&aid);
                let connecting = connecting_id.as_deref() == Some(aid.as_str());
                render_marketplace_app_entry_row(
                    "codex-app-conn",
                    app,
                    connected,
                    connecting,
                    pal,
                    lang,
                    cx,
                )
            })
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "集成应用", "Connected Apps"),
                true,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    if installed_hosted.is_empty()
        && installed_online_miniapps.is_empty()
        && hosted_catalog.is_empty()
        && catalog_miniapps.is_empty()
        && connectors.is_empty()
    {
        let mut others = Vec::new();
        let plugins_n = ws.marketplace.filtered_plugin_integrations(lang).len();
        let agents_n = ws.marketplace.filtered_agents().len();
        let skills_n = ws.marketplace.filtered_skills().len();
        if plugins_n > 0 {
            others.push((MarketplaceNavTab::Plugins, plugins_n));
        }
        if agents_n > 0 {
            others.push((MarketplaceNavTab::Agents, agents_n));
        }
        if skills_n > 0 {
            others.push((MarketplaceNavTab::Skills, skills_n));
        }
        col = col.child(
            div().mt(px(20.0)).child(render_no_match_plush_state(
                tr_str(lang, "没有匹配的应用。", "No matching apps."),
                others,
                pal,
                lang,
                cx,
            )),
        );
    }

    col
}

fn render_my_bot_row(
    bot: &MarketplaceBotSummary,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let seed = bot
        .fabushi_agent_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| bot.username.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or(&bot.openbot_agent_id);
    let shape_opt = (!bot.avatar_shape.trim().is_empty()).then_some(bot.avatar_shape.as_str());
    let color_opt = (!bot.avatar_color.trim().is_empty()).then_some(bot.avatar_color.as_str());
    let avatar = div()
        .w(px(40.0))
        .h(px(40.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(render_canonical_bot_avatar(
            seed,
            shape_opt,
            color_opt,
            40.0,
            AvatarMood::Idle,
            None,
            pal.mode.is_dark(),
        ))
        .into_any_element();

    let badge = bot
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| format!("@{}", u.trim_start_matches('@')));
    let desc = if !bot.title.trim().is_empty() {
        bot.title.clone()
    } else {
        tr_str(lang, "我的智能助手", "My AI assistant").to_string()
    };

    let username_opt = bot
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| u.trim_start_matches('@').to_string());
    let fallback_slug = bot.openbot_agent_id.clone();

    render_codex_item_row(
        SharedString::from(format!("codex-my-bot-{}", bot.openbot_agent_id)),
        avatar,
        bot.name.clone(),
        badge,
        desc,
        render_trailing_check(pal).into_any_element(),
        pal,
        move |_this, cx| {
            if let Some(ref bot_username) = username_opt {
                cx.emit(ContentHubEvent::OpenBotChatByUsername {
                    bot_username: bot_username.clone(),
                });
            } else {
                cx.emit(ContentHubEvent::MarketplaceOpenAgentChat {
                    slug: fallback_slug.clone(),
                });
            }
        },
        cx,
    )
    .into_any_element()
}

fn render_catalog_agent_row(
    ws: &ContentHubWorkspace,
    agent: &'static OpenBotAgentCatalogItem,
    added: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let hue_color = AvatarHue::from_degrees(agent.avatar_hue).map(AvatarHue::label);
    let avatar = div()
        .w(px(40.0))
        .h(px(40.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(render_canonical_bot_avatar(
            &agent.slug,
            None,
            hue_color,
            40.0,
            AvatarMood::Idle,
            None,
            pal.mode.is_dark(),
        ))
        .into_any_element();

    let matching_username = ws
        .marketplace
        .bots
        .iter()
        .find(|b| {
            b.name.trim().eq_ignore_ascii_case(agent.name.trim())
                || b.title.contains(&format!("marketplace:{}", agent.slug))
        })
        .and_then(|b| b.username.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| u.trim_start_matches('@').to_string());

    let badge = if added {
        Some(tr_str(lang, "已添加", "Added").to_string())
    } else if agent.verified {
        Some(category_localized_label(&agent.category, lang).to_string())
    } else {
        None
    };

    let desc = if !agent.title.trim().is_empty() {
        agent.title.clone()
    } else {
        agent.description.clone()
    };

    let slug_row = agent.slug.clone();
    let slug_btn = agent.slug.clone();
    let trailing: AnyElement = if added {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("codex-agent-add-{}", agent.slug)),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::MarketplaceAddAgent {
                    slug: slug_btn.clone(),
                });
            },
            cx,
        )
        .into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!("codex-agent-row-{}", agent.slug)),
        avatar,
        agent.name.clone(),
        badge,
        desc,
        trailing,
        pal,
        move |this, cx| {
            if added {
                if let Some(ref bot_username) = matching_username {
                    cx.emit(ContentHubEvent::OpenBotChatByUsername {
                        bot_username: bot_username.clone(),
                    });
                    return;
                }
            }
            this.marketplace.push_route(MarketplaceRoute::AgentDetail {
                slug: slug_row.clone(),
            });
            cx.notify();
        },
        cx,
    )
    .into_any_element()
}

fn render_agents_tab_body(
    ws: &ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let bots = ws.marketplace.filtered_bots();
    let agents = ws.marketplace.filtered_agents();

    let mut col = div().w_full().flex().flex_col();

    // 1. 我的助手 (Live user & official Bots)
    if !bots.is_empty() {
        let rows: Vec<AnyElement> = bots
            .iter()
            .map(|b| render_my_bot_row(b, pal, lang, cx))
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "我的助手", "My Assistants"),
                false,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    // 2. 推荐助手 › (Curated assistant catalog)
    if !agents.is_empty() {
        let rows: Vec<AnyElement> = agents
            .iter()
            .map(|ag| {
                let added = ws.marketplace.is_agent_added(ag);
                render_catalog_agent_row(ws, ag, added, pal, lang, cx)
            })
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "推荐助手", "Recommended Assistants"),
                true,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    if bots.is_empty() && agents.is_empty() {
        let mut others = Vec::new();
        let plugins_n = ws.marketplace.filtered_plugin_integrations(lang).len();
        let skills_n = ws.marketplace.filtered_skills().len();
        if plugins_n > 0 {
            others.push((MarketplaceNavTab::Plugins, plugins_n));
        }
        if skills_n > 0 {
            others.push((MarketplaceNavTab::Skills, skills_n));
        }
        col = col.child(
            div().mt(px(20.0)).child(render_no_match_plush_state(
                tr_str(lang, "没有匹配的助手。", "No matching assistants."),
                others,
                pal,
                lang,
                cx,
            )),
        );
    }

    col
}

fn render_personal_skill_row(
    skill: &MarketplacePersonalSkill,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let (icon_name, accent_rgb) = skill_category_visual(&skill.category);
    let icon = render_emoji_or_icon_tile(None, icon_name, accent_rgb, pal);
    let badge = (!skill.category.trim().is_empty()).then(|| skill.category.clone());
    let desc = if !skill.description.trim().is_empty() {
        skill.description.clone()
    } else {
        tr_str(lang, "个人技能", "Personal skill").to_string()
    };

    let name_row = skill.name.clone();
    let next_row = !skill.enabled;
    let name_btn = skill.name.clone();
    let next_btn = !skill.enabled;

    let trailing: AnyElement = if skill.enabled {
        render_trailing_check_btn(
            SharedString::from(format!("codex-pskill-toggle-{}", skill.name)),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::TogglePersonalSkill {
                    name: name_btn.clone(),
                    enabled: next_btn,
                });
            },
            cx,
        )
        .into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("codex-pskill-toggle-{}", skill.name)),
            pal,
            move |_this, cx| {
                cx.emit(ContentHubEvent::TogglePersonalSkill {
                    name: name_btn.clone(),
                    enabled: next_btn,
                });
            },
            cx,
        )
        .into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!("codex-pskill-row-{}", skill.name)),
        icon,
        skill.name.clone(),
        badge,
        desc,
        trailing,
        pal,
        move |_this, cx| {
            cx.emit(ContentHubEvent::TogglePersonalSkill {
                name: name_row.clone(),
                enabled: next_row,
            });
        },
        cx,
    )
    .into_any_element()
}

fn render_system_skill_row(
    ws: &ContentHubWorkspace,
    skill: &'static OpenBotSkillCatalogItem,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let (icon_name, accent_rgb) = skill_category_visual(&skill.category);
    let icon = render_emoji_or_icon_tile(None, icon_name, accent_rgb, pal);
    let installed_agents = ws.marketplace.agents_with_skill(&skill.slug);
    let installed = !installed_agents.is_empty();
    let first_bot_id = ws
        .marketplace
        .bots
        .first()
        .map(|b| b.openbot_agent_id.clone());
    let badge = Some(category_localized_label(&skill.category, lang).to_string());

    let slug_row = skill.slug.clone();
    let slug_btn = skill.slug.clone();
    let trailing: AnyElement = if installed {
        render_trailing_check(pal).into_any_element()
    } else {
        render_trailing_plus_btn(
            SharedString::from(format!("codex-sys-skill-add-{}", skill.slug)),
            pal,
            move |this, cx| {
                if let Some(ref agent_id) = first_bot_id {
                    cx.emit(ContentHubEvent::MarketplaceToggleSkillForAgent {
                        slug: slug_btn.clone(),
                        agent_id: agent_id.clone(),
                        install: true,
                    });
                } else {
                    this.marketplace.push_route(MarketplaceRoute::SkillDetail {
                        slug: slug_btn.clone(),
                    });
                    cx.notify();
                }
            },
            cx,
        )
        .into_any_element()
    };

    render_codex_item_row(
        SharedString::from(format!("codex-sys-skill-row-{}", skill.slug)),
        icon,
        skill.name.clone(),
        badge,
        skill.description.clone(),
        trailing,
        pal,
        move |this, cx| {
            this.marketplace.push_route(MarketplaceRoute::SkillDetail {
                slug: slug_row.clone(),
            });
            cx.notify();
        },
        cx,
    )
    .into_any_element()
}

fn render_skills_tab_body(
    ws: &ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let personal = ws.marketplace.filtered_personal_skills();
    let system = ws.marketplace.filtered_skills();

    let mut col = div().w_full().flex().flex_col();

    // 1. 个人 (User / workspace personal skills)
    if !personal.is_empty() {
        let rows: Vec<AnyElement> = personal
            .iter()
            .map(|sk| render_personal_skill_row(sk, pal, lang, cx))
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "个人", "Personal"),
                false,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    // 2. 系统 (System & curated skills)
    if !system.is_empty() {
        let rows: Vec<AnyElement> = system
            .iter()
            .map(|sk| render_system_skill_row(ws, sk, pal, lang, cx))
            .collect();
        col = col
            .child(render_section_header(
                tr_str(lang, "系统", "System"),
                false,
                None,
                pal,
                cx,
            ))
            .child(render_codex_two_col_grid(rows));
    }

    if personal.is_empty() && system.is_empty() {
        let mut others = Vec::new();
        let plugins_n = ws.marketplace.filtered_plugin_integrations(lang).len();
        let agents_n = ws.marketplace.filtered_agents().len();
        if plugins_n > 0 {
            others.push((MarketplaceNavTab::Plugins, plugins_n));
        }
        if agents_n > 0 {
            others.push((MarketplaceNavTab::Agents, agents_n));
        }
        col = col.child(
            div().mt(px(20.0)).child(render_no_match_plush_state(
                tr_str(lang, "没有匹配的技能。", "No matching skills."),
                others,
                pal,
                lang,
                cx,
            )),
        );
    }

    col
}

/// Renders the unified Codex Desktop-style Fabushi Plugins (`插件`) page.
pub fn render_codex_plugins_page(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let display_tab = normalize_primary_tab(ws.marketplace.active_tab);
    let current_route = ws.marketplace.current_route().clone();
    let is_browse = matches!(current_route, MarketplaceRoute::Browse);

    let wizard_open = ws.marketplace.wizard_modal.is_some();
    let error = if wizard_open {
        None
    } else {
        ws.marketplace.error_banner.clone()
    };
    let import_error = ws.plugin_archive_import_error.clone();
    let notice = ws.marketplace.notice_banner.clone();
    let pending_import = ws.pending_plugin_archive_import.clone();

    let inner_body: AnyElement = match current_route {
        MarketplaceRoute::Browse => match display_tab {
            MarketplaceNavTab::Plugins => {
                render_plugins_tab_body(ws, pal, &lang, cx).into_any_element()
            }
            MarketplaceNavTab::Apps => render_apps_tab_body(ws, pal, &lang, cx).into_any_element(),
            MarketplaceNavTab::Agents => {
                render_agents_tab_body(ws, pal, &lang, cx).into_any_element()
            }
            MarketplaceNavTab::Skills => {
                render_skills_tab_body(ws, pal, &lang, cx).into_any_element()
            }
            _ => render_plugins_tab_body(ws, pal, &lang, cx).into_any_element(),
        },
        MarketplaceRoute::AppGroup { ref category } => {
            render_app_group_page(ws, category, pal, &lang, cx)
        }
        MarketplaceRoute::AppDetail { ref app_id } => {
            render_app_detail_page(ws, app_id, pal, &lang, cx)
        }
        MarketplaceRoute::CustomServerForm { .. } => {
            render_custom_server_form_page(ws, pal, &lang, cx)
        }
        MarketplaceRoute::AgentGroup { ref category } => {
            render_agent_group_page(ws, category, pal, &lang, cx)
        }
        MarketplaceRoute::AgentDetail { ref slug } => {
            render_agent_detail_page(ws, slug, pal, &lang, cx)
        }
        MarketplaceRoute::SkillGroup { ref group } => {
            render_skill_group_page(ws, group, pal, &lang, cx)
        }
        MarketplaceRoute::SkillDetail { ref slug } => {
            render_skill_detail_page(ws, slug, pal, &lang, cx)
        }
    };

    let wizard_overlay = render_connector_wizard_modal(ws, pal, &lang, cx);

    let header_row = is_browse.then(|| render_top_header_row(ws, display_tab, pal, &lang, cx));
    let tabs_row = is_browse.then(|| render_tabs_and_manage_row(display_tab, pal, &lang, cx));
    let back_bar = (!is_browse).then(|| render_subroute_back_bar(ws, pal, &lang, cx));
    let import_card = pending_import
        .as_ref()
        .map(|staged| render_plugin_import_preview_card(staged, pal, &lang, cx));

    let scroll_content = div()
        .w_full()
        .max_w(px(CODEX_PLUGINS_MAX_WIDTH))
        .mx_auto()
        .px(px(36.0))
        .pt(px(24.0))
        .pb(px(48.0))
        .grid()
        .grid_cols(1)
        .when_some(header_row, |col, row| col.child(row))
        .when_some(tabs_row, |col, row| col.child(row))
        .when_some(back_bar, |col, bar| col.child(bar))
        .when_some(error, |col, err| {
            col.child(
                div()
                    .w_full()
                    .mt(px(12.0))
                    .min_w(px(0.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgba(0xE539351E))
                    .border_1()
                    .border_color(rgba(0xE5393555))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.danger())
                            .child(err),
                    )
                    .child(
                        div()
                            .id("codex-plugins-dismiss-err")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.error_banner = None;
                                    cx.notify();
                                }),
                            )
                            .child("✕"),
                    ),
            )
        })
        .when_some(import_error, |col, err| {
            col.child(
                div()
                    .w_full()
                    .mt(px(12.0))
                    .min_w(px(0.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgba(0xE539351E))
                    .border_1()
                    .border_color(rgba(0xE5393555))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.danger())
                            .child(err),
                    )
                    .child(
                        div()
                            .id("codex-plugins-dismiss-import-err")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.plugin_archive_import_error = None;
                                    cx.notify();
                                }),
                            )
                            .child("✕"),
                    ),
            )
        })
        .when_some(notice, |col, msg| {
            col.child(
                div()
                    .w_full()
                    .mt(px(12.0))
                    .min_w(px(0.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgba(0x31CF761E))
                    .border_1()
                    .border_color(rgba(0x31CF7644))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.success())
                            .child(msg),
                    )
                    .child(
                        div()
                            .id("codex-plugins-dismiss-notice")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.notice_banner = None;
                                    cx.notify();
                                }),
                            )
                            .child("✕"),
                    ),
            )
        })
        .when_some(import_card, |col, card| col.child(card))
        .child(inner_body);

    div()
        .id("codex-plugins-hub-root")
        .relative()
        .size_full()
        .bg(ob.bg_canvas())
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                if this.marketplace.add_menu_open {
                    this.marketplace.add_menu_open = false;
                    cx.notify();
                }
            }),
        )
        .child(
            div()
                .id("codex-plugins-body-scroll")
                .flex_1()
                .min_h(px(0.0))
                .min_w(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(scroll_content),
        )
        .when_some(wizard_overlay, |el, overlay| el.child(overlay))
        .into_any_element()
}
