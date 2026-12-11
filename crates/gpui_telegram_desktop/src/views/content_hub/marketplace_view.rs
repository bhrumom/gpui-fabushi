//! Unified OpenBot 1:1 Marketplace View (`市场`):
//! - Left `260px` sidebar with OpenBot's 3 primary tabs (`应用`, `助手`, `技能`),
//!   separated `小程序应用` entry below `技能`, and live `你的应用` list.
//! - Right `880px`-max centered canvas supporting full connector/plugin browse (266 apps),
//!   category drill-down (`查看全部 ›`), connector/plugin auth setup (`open`/`key`/`link`/`local`/native),
//!   `+ 添加自定义项` STDIO/HTTP MCP server form, 29 production agents with 3D Plush avatars,
//!   40 production skills with `SKILL.md`, and the embedded Mini Apps storefront (with Games as a category).

use std::collections::BTreeMap;

use fabushi_harness::marketplace::{McpServerConfig, McpTransport};
use fabushi_harness::marketplace::{
    OpenBotAgentCatalogItem, OpenBotConnectorCatalogItem, OpenBotPluginCatalogItem,
    OpenBotSkillCatalogItem, SKILL_CATEGORIES,
};
use fabushi_harness::marketplace::{github_app_install_url, github_app_revoke_url};
use fabushi_ui_specs::contracts::avatar::{AvatarHue, AvatarMood};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::marketplace::{MarketplaceAppListingDto, MarketplaceToolSchemaDto};

use crate::components::bloub_avatar::plush_felt::render_plush_seed_avatar;
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::content_hub::apple_primitives::{
    OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH, apple_grouped_card, openbot_primary_cta_btn,
    openbot_secondary_btn, parse_hex_color, render_editable_field_box,
};
use crate::views::content_hub::marketplace_state::{
    ConnectorOAuthPhase, ConnectorWizardModal, GitHubDevicePhase, MarketplaceAppEntry,
    MarketplaceNavTab, MarketplaceRoute, MarketplaceSkillSortMode, MarketplaceSourceChoice,
    McpOAuthPhase, category_localized_label,
};
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubWorkspace, app_store_view,
};

const APP_GROUP_LIMIT: usize = 6;
const AGENT_GROUP_LIMIT: usize = 6;
const SKILL_GROUP_LIMIT: usize = 6;
const MARKETPLACE_SIDEBAR_WIDTH: f32 = 256.0;

/// Returns the localized `(headline, body_copy, cta_label)` for the disconnected GitHub connector
/// launch card, switching between one-click browser Web OAuth and 8-character Device Flow fallback.
pub fn github_disconnected_card_copy(
    lang: &str,
    web_oauth_enabled: bool,
) -> (&'static str, &'static str, &'static str) {
    if web_oauth_enabled {
        (
            tr_str(
                lang,
                "在浏览器中一键连接 GitHub",
                "Connect GitHub in your browser",
            ),
            tr_str(
                lang,
                "点击连接后将直接跳转 GitHub 官方授权页一键完成安全授权（无需输入验证码），之后可精确选择开放给助手的仓库。",
                "Clicking Connect opens GitHub's official authorization page for one-click sign-in (no verification code needed), then lets you choose repositories for your agents.",
            ),
            tr_str(lang, "连接 GitHub", "Connect GitHub"),
        )
    } else {
        (
            tr_str(
                lang,
                "通过 GitHub 设备授权连接",
                "Connect with GitHub Device Flow",
            ),
            tr_str(
                lang,
                "点击连接后将自动在浏览器打开 github.com/login/device，输入屏幕上的 8 位验证码即可完成安全授权，之后可精确选择开放给助手的仓库。",
                "Clicking Connect opens github.com/login/device in your browser. Enter the 8-character code to link your account and choose repositories for your agents.",
            ),
            tr_str(lang, "连接 GitHub", "Connect GitHub"),
        )
    }
}

fn connector_brand_icon(connector_id: &str) -> Option<IconName> {
    match connector_id {
        "slack" => Some(IconName::BrandSlack),
        "discord" => Some(IconName::BrandDiscord),
        "telegram" => Some(IconName::BrandTelegram),
        "whatsapp" => Some(IconName::BrandWhatsApp),
        "github" => Some(IconName::BrandGitHub),
        "onepassword" => Some(IconName::BrandOnePassword),
        "bitwarden" => Some(IconName::BrandBitwarden),
        "protonpass" => Some(IconName::BrandProtonPass),
        "x" => Some(IconName::BrandX),
        "stripe" => Some(IconName::BrandStripe),
        _ => None,
    }
}

fn monogram_for_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('A');
        let b = words[1].chars().next().unwrap_or('P');
        format!("{a}{b}").to_uppercase()
    } else {
        name.chars().take(2).collect::<String>().to_uppercase()
    }
}

fn render_app_logo_tile(app: &MarketplaceAppEntry, size_px: f32) -> Div {
    let radius = if size_px <= 22.0 { 5.0 } else { 10.0 };
    let icon_px = (size_px * 0.56).round();
    let font_px = (size_px * 0.36).max(9.0);
    let bg_u32 = parse_hex_color(app.brand_hex(), 0x3F3F46);

    let tile = div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .rounded(px(radius))
        .bg(rgb(bg_u32))
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden();

    match app {
        MarketplaceAppEntry::Connector(c) => {
            if let Some(ic) = connector_brand_icon(&c.connector_id) {
                tile.child(tg_icon_rgba(ic, icon_px, rgba(0xFFFFFFFF)))
            } else {
                tile.text_size(px(font_px))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(monogram_for_name(&c.name))
            }
        }
        MarketplaceAppEntry::Plugin(p) => {
            if let Some(ic) = connector_brand_icon(&p.slug) {
                tile.child(tg_icon_rgba(ic, icon_px, rgba(0xFFFFFFFF)))
            } else {
                tile.text_size(px(font_px))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(monogram_for_name(&p.name))
            }
        }
        MarketplaceAppEntry::Published(a) => {
            if let Some(ic) = connector_brand_icon(&a.slug) {
                tile.child(tg_icon_rgba(ic, icon_px, rgba(0xFFFFFFFF)))
            } else {
                tile.text_size(px(font_px))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(monogram_for_name(&a.name))
            }
        }
        MarketplaceAppEntry::Custom(_) => tile.child(tg_icon_rgba(
            IconName::MarketplacePlug,
            icon_px,
            rgba(0xFFFFFFFF),
        )),
    }
}

fn render_nav_row(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    active: bool,
    badge: Option<String>,
    pal: TdesktopThemePalette,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let active_bg = ob.bg_control_active();
    let text_pri = ob.text_primary();
    let text_muted = ob.text_muted();
    let label_str: SharedString = label.into();

    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .h(px(34.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .when(active, |el| el.bg(active_bg))
        .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(9.0))
                .child(tg_icon_rgba(
                    icon,
                    16.0,
                    if active { text_pri } else { text_muted },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(13.5))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active { text_pri } else { text_muted })
                        .child(label_str),
                ),
        )
        .when_some(badge, |el, count| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_dim())
                    .child(count),
            )
        })
}

fn render_source_switch(
    id_prefix: &'static str,
    current: MarketplaceSourceChoice,
    is_agents: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let active_bg = ob.bg_control_active();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let text_muted = ob.text_muted();

    let items = [
        (
            MarketplaceSourceChoice::All,
            "all",
            tr_str(lang, "全部", "All"),
            false,
        ),
        (
            MarketplaceSourceChoice::Verified,
            "verified",
            tr_str(lang, "已验证", "Verified"),
            true,
        ),
        (
            MarketplaceSourceChoice::Public,
            "public",
            tr_str(lang, "公开", "Public"),
            false,
        ),
    ];

    div()
        .p(px(3.0))
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .gap(px(2.0))
        .children(items.into_iter().map(|(choice, slug, label, shield)| {
            let active = current == choice;
            div()
                .id(SharedString::from(format!("{id_prefix}-{slug}")))
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .when(active, |el| el.bg(active_bg))
                .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(12.0))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { text_pri } else { text_muted })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if is_agents {
                            this.marketplace.agent_source = choice;
                        } else {
                            this.marketplace.skill_source = choice;
                        }
                        cx.notify();
                    }),
                )
                .when(shield, |el| {
                    el.child(tg_icon_rgba(
                        IconName::ShieldMod,
                        12.0,
                        if active { text_pri } else { text_muted },
                    ))
                })
                .child(label)
        }))
}

fn render_group_header(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    count: Option<usize>,
    show_see_all: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    on_see_all: impl Fn(&mut ContentHubWorkspace, &mut Context<ContentHubWorkspace>) + 'static,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let label_str: SharedString = label.into();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let see_all_id: ElementId = id.into();

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(px(7.0))
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(label_str),
                )
                .when_some(count, |el, n| {
                    el.child(
                        div()
                            .text_size(px(13.0))
                            .text_color(ob.text_muted())
                            .child(format!("{n}")),
                    )
                }),
        )
        .when(show_see_all, |el| {
            el.child(
                div()
                    .id(see_all_id)
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .hover(move |s| s.bg(hover_bg).text_color(text_pri))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_see_all(this, cx);
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "查看全部", "See all"))
                    .child(tg_icon_rgba(IconName::ChevronRight, 13.0, ob.text_muted())),
            )
        })
}

fn render_no_match_plush_state(
    message: &str,
    other_tabs: Vec<(MarketplaceNavTab, usize)>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .py(px(36.0))
        .px(px(20.0))
        .rounded(px(14.0))
        .border_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_surface())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .child(render_plush_seed_avatar(
            "fabushi-marketplace",
            None,
            None,
            fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
            0.0,
            false,
            64.0,
        ))
        .child(
            div()
                .text_size(px(13.5))
                .text_color(ob.text_muted())
                .child(message.to_string()),
        )
        .when(!other_tabs.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .children(other_tabs.into_iter().map(|(tab, count)| {
                        let lbl = if lang.starts_with("zh") {
                            format!("显示 {count} 个{}", tab.localized_label(lang))
                        } else {
                            format!("Show {count} {}", tab.localized_label(lang))
                        };
                        openbot_secondary_btn(
                            SharedString::from(format!("mkt-empty-jump-{}", tab.slug())),
                            lbl,
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.marketplace.select_tab(tab);
                                cx.notify();
                            }),
                        )
                    })),
            )
        })
}

/// Launches the authentic OpenBot 1:1 connection flow for any app entry:
/// - `open` MCP plugins: immediate live MCP handshake (`initialize` + `tools/list`)
/// - `link` MCP plugins (228): immediate centered OAuth 2.1 dialog + browser redirect
/// - `key` MCP plugins (12): centered API key dialog with official `Get a key ↗` link
/// - `local` MCP plugins (Figma): centered local checklist dialog + immediate loopback probe
/// - `github`: navigates to detail page + opens Device Activation modal + opens `github.com/login/device`
/// - `slack` / `discord`: navigates to detail page + opens OAuth modal (auto-redirects when server configured)
/// - `telegram`: navigates to detail page + opens deep-link modal (auto-redirects when hosted bot configured)
/// - `onepassword` / `bitwarden` / `protonpass`: opens Vault CLI modal + probes local CLI live
/// - `x` / `whatsapp`: opens dedicated guided setup modal
fn trigger_connect_for_app(
    this: &mut ContentHubWorkspace,
    app: &MarketplaceAppEntry,
    navigate_detail_for_native: bool,
    cx: &mut Context<ContentHubWorkspace>,
) {
    this.marketplace.error_banner = None;
    this.marketplace.wizard_primary.clear();
    this.marketplace.wizard_secondary.clear();
    this.marketplace.wizard_callback.clear();

    match app {
        MarketplaceAppEntry::Plugin(p) => match p.auth_kind.as_str() {
            "open" => {
                cx.emit(ContentHubEvent::MarketplaceConnectPlugin {
                    slug: p.slug.clone(),
                    auth_values: BTreeMap::new(),
                    override_url: None,
                });
            }
            "link" => {
                cx.emit(ContentHubEvent::MarketplaceStartOAuth {
                    slug: p.slug.clone(),
                    override_url: None,
                });
            }
            "key" => {
                let f1 = p.auth_fields.first();
                let f2 = p.auth_fields.get(1);
                this.marketplace.wizard_modal = Some(ConnectorWizardModal::McpKeySetup {
                    app_id: p.id.clone(),
                    slug: p.slug.clone(),
                    name: p.name.clone(),
                    brand_hex: p.brand_hex.clone(),
                    field1_id: f1
                        .map(|f| f.id.clone())
                        .unwrap_or_else(|| "token".to_string()),
                    field1_label: f1
                        .map(|f| f.label.clone())
                        .unwrap_or_else(|| "API Key".to_string()),
                    field1_placeholder: f1.and_then(|f| f.placeholder.clone()).unwrap_or_default(),
                    field1_hint: f1.and_then(|f| f.hint.clone()),
                    field2_id: f2.map(|f| f.id.clone()),
                    field2_label: f2.map(|f| f.label.clone()),
                    field2_placeholder: f2.and_then(|f| f.placeholder.clone()),
                    docs_url: p.auth_docs_url.clone(),
                    docs_label: p.auth_docs_label.clone(),
                    busy: false,
                    error: None,
                });
                cx.notify();
            }
            "local" => {
                let default_url = p
                    .url
                    .clone()
                    .unwrap_or_else(|| "http://127.0.0.1:3845/mcp".to_string());
                this.marketplace.wizard_primary =
                    crate::views::content_hub::EditableFieldState::with_text(&default_url);
                this.marketplace.wizard_modal = Some(ConnectorWizardModal::McpLocalSetup {
                    app_id: p.id.clone(),
                    slug: p.slug.clone(),
                    name: p.name.clone(),
                    brand_hex: p.brand_hex.clone(),
                    steps: p.auth_steps.clone(),
                    note: p.auth_note.clone(),
                    default_url: default_url.clone(),
                    busy: true,
                    error: None,
                });
                cx.emit(ContentHubEvent::MarketplaceConnectPlugin {
                    slug: p.slug.clone(),
                    auth_values: BTreeMap::new(),
                    override_url: Some(default_url),
                });
                cx.notify();
            }
            _ => {
                cx.emit(ContentHubEvent::MarketplaceStartOAuth {
                    slug: p.slug.clone(),
                    override_url: None,
                });
            }
        },
        MarketplaceAppEntry::Connector(c) => {
            if navigate_detail_for_native {
                let already_on = matches!(
                    this.marketplace.current_route(),
                    MarketplaceRoute::AppDetail { app_id } if app_id == &c.id
                );
                if !already_on {
                    this.marketplace.open_setup_for_app(&c.id);
                    this.marketplace.push_route(MarketplaceRoute::AppDetail {
                        app_id: c.id.clone(),
                    });
                }
            }
            match c.connector_id.as_str() {
                "github" => {
                    cx.emit(ContentHubEvent::MarketplaceStartGitHubConnect);
                }
                "slack" => {
                    let ready = this
                        .marketplace
                        .oauth_config
                        .as_ref()
                        .is_some_and(|cfg| cfg.slack_oauth_enabled);
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::SlackOAuth {
                        phase: if ready {
                            ConnectorOAuthPhase::WaitingBrowser
                        } else {
                            ConnectorOAuthPhase::Idle
                        },
                        server_oauth_ready: ready,
                        authorize_url: None,
                        show_custom_oauth: false,
                        show_token_fallback: false,
                        workspace_name: None,
                        error: None,
                    });
                    if ready {
                        cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                            connector_id: "slack".to_string(),
                            place: None,
                            custom_client_id: None,
                            custom_client_secret: None,
                        });
                    }
                    cx.notify();
                }
                "discord" => {
                    let ready = this
                        .marketplace
                        .oauth_config
                        .as_ref()
                        .is_some_and(|cfg| cfg.discord_oauth_enabled);
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::DiscordOAuth {
                        phase: if ready {
                            ConnectorOAuthPhase::WaitingBrowser
                        } else {
                            ConnectorOAuthPhase::Idle
                        },
                        server_oauth_ready: ready,
                        authorize_url: None,
                        show_custom_oauth: false,
                        show_token_fallback: false,
                        guild_name: None,
                        error: None,
                    });
                    if ready {
                        cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                            connector_id: "discord".to_string(),
                            place: None,
                            custom_client_id: None,
                            custom_client_secret: None,
                        });
                    }
                    cx.notify();
                }
                "telegram" => {
                    let hosted_bot = this
                        .marketplace
                        .oauth_config
                        .as_ref()
                        .and_then(|cfg| cfg.telegram_bot_username.clone());
                    let has_hosted = hosted_bot.is_some();
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::TelegramLink {
                        phase: if has_hosted {
                            ConnectorOAuthPhase::WaitingBrowser
                        } else {
                            ConnectorOAuthPhase::Idle
                        },
                        hosted_bot_username: hosted_bot,
                        link_url: None,
                        place_group: false,
                        show_botfather_token: !has_hosted,
                        bot_label: None,
                        error: None,
                    });
                    if has_hosted {
                        cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                            connector_id: "telegram".to_string(),
                            place: Some("private".to_string()),
                            custom_client_id: None,
                            custom_client_secret: None,
                        });
                    }
                    cx.notify();
                }
                "whatsapp" => {
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::WhatsAppLink {
                        busy: false,
                        error: None,
                    });
                    cx.notify();
                }
                "onepassword" | "bitwarden" | "protonpass" => {
                    let existing_probe =
                        this.marketplace.vault_probes.get(&c.connector_id).cloned();
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::VaultCli {
                        connector_id: c.connector_id.clone(),
                        name: c.name.clone(),
                        brand_hex: c.brand_hex.clone(),
                        probe: existing_probe,
                        busy: true,
                        show_token_fallback: false,
                        error: None,
                    });
                    cx.emit(ContentHubEvent::MarketplaceProbeVaultCli {
                        connector_id: c.connector_id.clone(),
                    });
                    cx.notify();
                }
                "x" => {
                    this.marketplace.wizard_modal = Some(ConnectorWizardModal::XSetup {
                        busy: false,
                        show_api_token: false,
                        error: None,
                    });
                    cx.notify();
                }
                _ => {
                    this.marketplace.open_setup_for_app(&c.id);
                    cx.notify();
                }
            }
        }
        MarketplaceAppEntry::Published(a) => {
            if a.auth_kind == "open" {
                cx.emit(ContentHubEvent::MarketplaceConnectPublished {
                    app_id: a.app_id.clone(),
                    auth_values: BTreeMap::new(),
                    override_url: None,
                });
            } else {
                this.marketplace.open_setup_for_app(&a.app_id);
                this.marketplace.push_route(MarketplaceRoute::AppDetail {
                    app_id: a.app_id.clone(),
                });
                cx.notify();
            }
        }
        MarketplaceAppEntry::Custom(s) => {
            this.marketplace.push_route(MarketplaceRoute::AppDetail {
                app_id: format!("custom:{}", s.id),
            });
            cx.notify();
        }
    }
}

fn render_app_row(
    app: &MarketplaceAppEntry,
    connected: bool,
    connecting: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let ctrl_bg = ob.bg_control();
    let ctrl_hover = ob.bg_control_active();
    let app_id = app.id();
    let app_id_open = app_id.clone();
    let app_id_btn = app_id.clone();
    let app_for_connect = app.clone();
    let tagline = app.localized_tagline(lang);

    let action_el: AnyElement = if connecting {
        div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .px(px(10.0))
            .py(px(5.0))
            .text_size(px(12.0))
            .text_color(ob.text_muted())
            .child(tr_str(lang, "连接中…", "Connecting…"))
            .into_any_element()
    } else if connected {
        div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .px(px(10.0))
            .py(px(5.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.5))
            .text_color(ob.text_muted())
            .child(tg_icon_rgba(IconName::SelectCheck, 13.0, ob.success()))
            .child(tr_str(lang, "已连接", "Connected"))
            .into_any_element()
    } else {
        div()
            .id(SharedString::from(format!("mkt-app-connect-{app_id_btn}")))
            .flex_shrink_0()
            .whitespace_nowrap()
            .cursor_pointer()
            .px(px(11.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(ctrl_bg)
            .border_1()
            .border_color(ob.border_hairline())
            .hover(move |s| s.bg(ctrl_hover))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ob.text_primary())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    trigger_connect_for_app(this, &app_for_connect, true, cx);
                }),
            )
            .child(format!("+ {}", tr_str(lang, "连接", "Connect")))
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!("mkt-app-row-{app_id}")))
        .cursor_pointer()
        .w_full()
        .px(px(8.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.marketplace.open_setup_for_app(&app_id_open);
                this.marketplace.push_route(MarketplaceRoute::AppDetail {
                    app_id: app_id_open.clone(),
                });
                cx.notify();
            }),
        )
        .child(render_app_logo_tile(app, 40.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .truncate()
                        .child(app.name().to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(tagline),
                ),
        )
        .child(action_el)
}

fn render_two_col_grid(items: Vec<AnyElement>) -> Div {
    let mut grid = div().w_full().flex().flex_col().gap(px(4.0));
    let mut iter = items.into_iter();
    while let Some(left) = iter.next() {
        let right = iter.next();
        grid = grid.child(
            div()
                .w_full()
                .flex()
                .gap(px(20.0))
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

fn render_apps_browse(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let groups = ws.marketplace.grouped_apps(lang);
    let search_focused = ws.active_input == ContentHubInputTarget::MarketplaceSearch;
    let search_field = ws.marketplace.search.clone();
    let agents_count = ws.marketplace.filtered_agents().len();
    let skills_count = ws.marketplace.filtered_skills().len();
    let connecting_id = ws.marketplace.connecting_app_id.clone();
    let server_synced = ws.marketplace.server_synced;
    let server_loading = ws.marketplace.server_sync_loading;
    let total_published_apps = if ws.marketplace.server_total_apps > 0 {
        ws.marketplace.server_total_apps
    } else {
        ws.marketplace.all_apps().len()
    };

    let sync_pill_text = if server_loading {
        tr_str(lang, "正在同步云端市场…", "Syncing live marketplace…").to_string()
    } else if server_synced {
        if lang.starts_with("zh") {
            format!("云端市场已上架 · {total_published_apps} 个真实连接器")
        } else {
            format!("Live Marketplace · {total_published_apps} connectors")
        }
    } else if lang.starts_with("zh") {
        format!("{total_published_apps} 个连接器")
    } else {
        format!("{total_published_apps} connectors")
    };

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.0))
        // Header: Title + Live Sync Pill + Subtitle + Toolbar (Search + "+ 添加自定义项")
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "应用", "Apps")),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(8.0))
                                        .py(px(2.5))
                                        .rounded(px(999.0))
                                        .bg(if server_synced {
                                            rgba(0x31CF761C)
                                        } else {
                                            ob.bg_control()
                                        })
                                        .border_1()
                                        .border_color(if server_synced {
                                            rgba(0x31CF7644)
                                        } else {
                                            ob.border_hairline()
                                        })
                                        .text_size(px(11.0))
                                        .text_color(if server_synced {
                                            ob.success()
                                        } else {
                                            ob.text_muted()
                                        })
                                        .child(sync_pill_text),
                                ),
                        )
                        .child(div().text_size(px(13.5)).text_color(ob.text_muted()).child(
                            tr_str(
                                lang,
                                "连接你的助手使用的工具和服务，所有连接均经实时握手/凭据验证。",
                                "Connect verified tools and MCP services for your agents.",
                            ),
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div().flex_1().min_w(px(0.0)).child(
                                render_editable_field_box(
                                    "mkt-apps-search-input",
                                    &search_field,
                                    tr_str(lang, "搜索", "Search"),
                                    search_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceSearch,
                                            cx,
                                        );
                                    }),
                                ),
                            ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-add-custom-server-btn",
                                format!("+ {}", tr_str(lang, "添加自定义项", "Add custom")),
                                pal,
                            )
                            .h(px(34.0))
                            .px(px(14.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.custom_form.reset_new();
                                    this.marketplace.push_route(
                                        MarketplaceRoute::CustomServerForm {
                                            edit_server_id: None,
                                        },
                                    );
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        );

    if groups.is_empty() {
        let mut others = Vec::new();
        if agents_count > 0 {
            others.push((MarketplaceNavTab::Agents, agents_count));
        }
        if skills_count > 0 {
            others.push((MarketplaceNavTab::Skills, skills_count));
        }
        content = content.child(render_no_match_plush_state(
            tr_str(lang, "没有匹配的应用。", "No matching apps."),
            others,
            pal,
            lang,
            cx,
        ));
    } else {
        for (cat_slug, items) in groups {
            let total = items.len();
            let cat_owned = cat_slug.to_string();
            let rows: Vec<AnyElement> = items
                .iter()
                .take(APP_GROUP_LIMIT)
                .map(|app| {
                    let aid = app.id();
                    let connected = ws.marketplace.is_app_connected(&aid);
                    let connecting = connecting_id.as_deref() == Some(aid.as_str());
                    render_app_row(app, connected, connecting, pal, lang, cx).into_any_element()
                })
                .collect();

            content = content.child(
                div()
                    .w_full()
                    .pt(px(16.0))
                    .border_t_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(render_group_header(
                        SharedString::from(format!("mkt-apps-see-all-{cat_slug}")),
                        category_localized_label(cat_slug, lang),
                        Some(total),
                        total > APP_GROUP_LIMIT,
                        pal,
                        lang,
                        move |this, _cx| {
                            this.marketplace.push_route(MarketplaceRoute::AppGroup {
                                category: cat_owned.clone(),
                            });
                        },
                        cx,
                    ))
                    .child(render_two_col_grid(rows)),
            );
        }
    }

    content.into_any_element()
}

fn render_app_group_page(
    ws: &mut ContentHubWorkspace,
    category: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let search_focused = ws.active_input == ContentHubInputTarget::MarketplaceSearch;
    let search_field = ws.marketplace.search.clone();
    let cat_label = category_localized_label(category, lang);
    let connecting_id = ws.marketplace.connecting_app_id.clone();

    let items: Vec<MarketplaceAppEntry> = ws
        .marketplace
        .filtered_apps(lang)
        .into_iter()
        .filter(|a| a.category().eq_ignore_ascii_case(category))
        .collect();

    let rows: Vec<AnyElement> = items
        .iter()
        .map(|app| {
            let aid = app.id();
            let connected = ws.marketplace.is_app_connected(&aid);
            let connecting = connecting_id.as_deref() == Some(aid.as_str());
            render_app_row(app, connected, connecting, pal, lang, cx).into_any_element()
        })
        .collect();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(cat_label),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(ob.text_muted())
                        .child(format!("{}", items.len())),
                ),
        )
        .child(
            render_editable_field_box(
                "mkt-appgroup-search-input",
                &search_field,
                tr_str(lang, "在当前分类中搜索…", "Search in category…"),
                search_focused,
                false,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.focus_input(ContentHubInputTarget::MarketplaceSearch, cx);
                }),
            ),
        )
        .child(if rows.is_empty() {
            render_no_match_plush_state(
                tr_str(lang, "没有匹配的应用。", "No matching apps."),
                Vec::new(),
                pal,
                lang,
                cx,
            )
            .into_any_element()
        } else {
            render_two_col_grid(rows).into_any_element()
        })
        .into_any_element()
}

fn render_app_detail_page(
    ws: &mut ContentHubWorkspace,
    app_id: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let Some(app) = ws.marketplace.find_app(app_id) else {
        return div()
            .p(px(24.0))
            .text_size(px(13.5))
            .text_color(ob.text_muted())
            .child(tr_str(
                lang,
                "市场目录中未找到该应用。",
                "This app was not found.",
            ))
            .into_any_element();
    };

    if ws
        .marketplace
        .setup_draft
        .as_ref()
        .is_none_or(|d| d.app_id != app_id)
    {
        ws.marketplace.open_setup_for_app(app_id);
    }

    let connected = ws.marketplace.is_app_connected(app_id);
    let conn_status = ws.marketplace.connection_status(app_id).map(str::to_string);
    let last_error = ws
        .marketplace
        .connection_last_error(app_id)
        .map(str::to_string);
    let account_label = ws
        .marketplace
        .connection_account_label(app_id)
        .map(str::to_string);
    let discovered_tools = ws.marketplace.discovered_tools_for_app(app_id);
    let is_connecting = ws.marketplace.connecting_app_id.as_deref() == Some(app_id);
    let is_probing = ws.marketplace.probing_app_id.as_deref() == Some(app_id);
    let install_count = ws.marketplace.app_install_count(app_id);
    let linked_server_id = ws.marketplace.linked_mcp_server_id(app_id);
    let tagline = app.localized_tagline(lang);
    let description = app.localized_description(lang);
    let app_name = app.name().to_string();

    let (pill_bg, pill_border, pill_color, pill_text, show_green_dot) = if is_connecting {
        (
            rgba(0x0A84FF1E),
            rgba(0x0A84FF44),
            ob.accent_text(),
            tr_str(lang, "连接中…", "Connecting…").to_string(),
            false,
        )
    } else if connected {
        (
            rgba(0x31CF7624),
            rgba(0x31CF7655),
            ob.success(),
            tr_str(lang, "已连接", "Connected").to_string(),
            true,
        )
    } else if conn_status.as_deref() == Some("needs_reauth")
        || conn_status.as_deref() == Some("expired")
    {
        (
            rgba(0xF59E0B22),
            rgba(0xF59E0B55),
            ob.warning(),
            tr_str(lang, "需要重新授权", "Needs re-auth").to_string(),
            false,
        )
    } else if conn_status.as_deref() == Some("needs_sign_in") {
        (
            rgba(0xF59E0B22),
            rgba(0xF59E0B55),
            ob.warning(),
            tr_str(lang, "等待授权", "Needs sign-in").to_string(),
            false,
        )
    } else if conn_status.as_deref() == Some("error") {
        (
            rgba(0xEF444422),
            rgba(0xEF444455),
            ob.danger(),
            tr_str(lang, "连接异常", "Connection error").to_string(),
            false,
        )
    } else {
        (
            ob.bg_control(),
            ob.border_hairline(),
            ob.text_muted(),
            tr_str(lang, "未连接", "Not connected").to_string(),
            false,
        )
    };

    let status_pill = div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px(px(8.5))
        .py(px(2.5))
        .rounded(px(999.0))
        .bg(pill_bg)
        .border_1()
        .border_color(pill_border)
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(pill_color)
        .when(show_green_dot, |el| {
            el.child(
                div()
                    .w(px(6.5))
                    .h(px(6.5))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(ob.success()),
            )
        })
        .child(pill_text);

    let share_url = match &app {
        MarketplaceAppEntry::Connector(c) => format!("fabushi://marketplace/apps/{}", c.slug),
        MarketplaceAppEntry::Plugin(p) => format!("fabushi://marketplace/apps/{}", p.slug),
        MarketplaceAppEntry::Published(a) => a
            .website_url
            .clone()
            .or_else(|| a.url.clone())
            .unwrap_or_else(|| format!("fabushi://marketplace/apps/{}", a.slug)),
        MarketplaceAppEntry::Custom(s) => format!("fabushi://mcp/{}", s.id),
    };

    // Hero header: keep `header_actions` a direct non-wrapping `flex_row()` child of the outer
    // `.flex().flex_wrap()` hero row (no intermediate `Display::Block` wrapper). In GPUI 0.2.2 /
    // Taffy 0.9.0, wrapping a `flex_wrap()` container in a `Display::Block` flex item causes
    // `block::determine_content_based_container_width` to run `perform_child_layout` under
    // `MinContent`, stacking "复制链接" / "连接" vertically while keeping the single-line wrapper
    // height so the second button overflows behind the card below.
    let mut header_actions = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            openbot_secondary_btn(
                "mkt-app-copy-link-btn",
                tr_str(lang, "复制链接", "Copy link"),
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _, _, cx| {
                    cx.emit(ContentHubEvent::MarketplaceCopyLink {
                        url: share_url.clone(),
                    });
                }),
            ),
        );

    if let MarketplaceAppEntry::Custom(ref srv) = app {
        let srv_clone = srv.clone();
        header_actions = header_actions.child(
            openbot_primary_cta_btn("mkt-custom-edit-btn", tr_str(lang, "编辑", "Edit"), pal)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.marketplace.custom_form.load_from_server(&srv_clone);
                        this.marketplace
                            .push_route(MarketplaceRoute::CustomServerForm {
                                edit_server_id: Some(srv_clone.id.clone()),
                            });
                        cx.notify();
                    }),
                ),
        );
    } else if !connected {
        let app_for_header_connect = app.clone();
        header_actions = header_actions.child(
            openbot_primary_cta_btn(
                "mkt-app-detail-connect-btn",
                if is_connecting {
                    tr_str(lang, "连接中…", "Connecting…")
                } else {
                    tr_str(lang, "连接", "Connect")
                },
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    trigger_connect_for_app(this, &app_for_header_connect, false, cx);
                }),
            ),
        );
    }

    let mut page = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(14.0))
                .gap_y(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .items_center()
                        .gap(px(14.0))
                        .child(render_app_logo_tile(&app, 48.0).flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w_full()
                                                .whitespace_nowrap()
                                                .truncate()
                                                .text_size(px(20.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ob.text_primary())
                                                .child(app_name.clone()),
                                        )
                                        .child(status_pill),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(tagline),
                                ),
                        ),
                )
                .child(header_actions),
        );

    if !connected {
        if let Some(ref err_msg) = last_error {
            if !err_msg.trim().is_empty() {
                page = page.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(rgba(0xF59E0B1A))
                        .border_1()
                        .border_color(rgba(0xF59E0B55))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.warning())
                                .child(tr_str(
                                    lang,
                                    "连接状态异常 / 需要重新授权",
                                    "Connection error / Re-authorization required",
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .child(err_msg.clone()),
                        ),
                );
            }
        }
    }

    // Setup / Connection Card tailored to Connector, Plugin, Published Connector, or Custom Server
    match &app {
        MarketplaceAppEntry::Connector(conn) => {
            page = page.child(render_native_connector_setup_card(
                ws,
                conn,
                connected,
                is_connecting,
                account_label.as_deref(),
                last_error.as_deref(),
                pal,
                lang,
                cx,
            ));
        }
        MarketplaceAppEntry::Plugin(plugin) => {
            // Try prompts card (1:1 OpenBot `TryCard`)
            if !plugin.prompts.is_empty() {
                let is_zh = lang.starts_with("zh");
                let pname = plugin.name.clone();
                let mut try_card = apple_grouped_card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(lang, "试一试", "Try asking")),
                    );
                for (idx, pr) in plugin.prompts.iter().enumerate() {
                    let prompt_text = if is_zh {
                        pr.zh_text.as_deref().unwrap_or(&pr.text).to_string()
                    } else {
                        pr.text.clone()
                    };
                    let send_text = prompt_text.clone();
                    let send_app = pname.clone();
                    let hover_bg = ob.bg_control_hover();
                    try_card = try_card.child(
                        div()
                            .id(SharedString::from(format!("mkt-plugin-prompt-{idx}")))
                            .cursor_pointer()
                            .w_full()
                            .min_w(px(0.0))
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(9.0))
                            .bg(ob.bg_canvas())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceRunPrompt {
                                        app_name: send_app.clone(),
                                        prompt: send_text.clone(),
                                    });
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.5))
                                    .text_color(ob.text_secondary())
                                    .child(prompt_text),
                            )
                            .child(tg_icon_rgba(IconName::ChevronRight, 13.0, ob.text_muted())),
                    );
                }
                page = page.child(try_card);
            }

            page = page.child(render_plugin_setup_card(
                ws,
                plugin,
                connected,
                account_label.as_deref(),
                pal,
                lang,
                cx,
            ));
        }
        MarketplaceAppEntry::Published(listing) => {
            page = page.child(render_published_app_setup_card(
                ws,
                listing,
                connected,
                is_connecting,
                account_label.as_deref(),
                pal,
                lang,
                cx,
            ));
        }
        MarketplaceAppEntry::Custom(srv) => {
            page = page.child(render_custom_server_info_card(srv, pal, lang));
        }
    }

    // Live Discovered Tools Card (real tools returned from upstream MCP `tools/list` or verified native API)
    if connected || !discovered_tools.is_empty() || matches!(app, MarketplaceAppEntry::Custom(_)) {
        page = page.child(render_discovered_tools_card(
            app_id,
            &discovered_tools,
            is_probing,
            pal,
            lang,
            cx,
        ));
    }

    // Agent access control section (when connected & backed by an MCP server)
    if let Some(ref srv_id) = linked_server_id {
        if !ws.marketplace.bots.is_empty() {
            let allowed_opt = ws.marketplace.server_access.get(srv_id).cloned().flatten();
            let mut access_card = apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if lang.starts_with("zh") {
                            format!("可使用 {app_name} 的助手")
                        } else {
                            format!("Agents that can use {app_name}")
                        }),
                );

            for (idx, bot) in ws.marketplace.bots.iter().enumerate() {
                let is_allowed = match &allowed_opt {
                    None => true,
                    Some(ids) => ids.iter().any(|id| id == &bot.openbot_agent_id),
                };
                let sid = srv_id.clone();
                let aid = bot.openbot_agent_id.clone();
                let hover_bg = ob.bg_control_hover();
                access_card = access_card.child(
                    div()
                        .id(SharedString::from(format!("mkt-access-bot-{idx}")))
                        .cursor_pointer()
                        .w_full()
                        .min_w(px(0.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.emit(ContentHubEvent::MarketplaceToggleServerAgentAccess {
                                    server_id: sid.clone(),
                                    agent_id: aid.clone(),
                                    allowed: !is_allowed,
                                });
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .child(bot.name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(if is_allowed {
                                    rgba(0x31CF7624)
                                } else {
                                    ob.bg_control()
                                })
                                .text_size(px(11.5))
                                .text_color(if is_allowed {
                                    ob.success()
                                } else {
                                    ob.text_muted()
                                })
                                .child(if is_allowed {
                                    tr_str(lang, "可使用", "Allowed")
                                } else {
                                    tr_str(lang, "已禁用", "Disabled")
                                }),
                        ),
                );
            }
            page = page.child(access_card);
        }
    }

    // Information Card
    let (developer, version, links) = match &app {
        MarketplaceAppEntry::Connector(c) => {
            let mut l = Vec::new();
            if let Some(ref u) = c.website_url {
                l.push((tr_str(lang, "网站", "Website"), u.clone()));
            }
            if let Some(ref u) = c.privacy_policy_url {
                l.push((tr_str(lang, "隐私政策", "Privacy Policy"), u.clone()));
            }
            if let Some(ref u) = c.terms_url {
                l.push((tr_str(lang, "条款", "Terms"), u.clone()));
            }
            (c.creator_name.clone(), None, l)
        }
        MarketplaceAppEntry::Plugin(p) => {
            let mut l = Vec::new();
            if let Some(ref u) = p.website_url {
                l.push((tr_str(lang, "网站", "Website"), u.clone()));
            }
            if let Some(ref u) = p.privacy_policy_url {
                l.push((tr_str(lang, "隐私政策", "Privacy Policy"), u.clone()));
            }
            if let Some(ref u) = p.terms_url {
                l.push((tr_str(lang, "条款", "Terms"), u.clone()));
            }
            (p.creator_name.clone(), Some(p.version.clone()), l)
        }
        MarketplaceAppEntry::Published(a) => {
            let mut l = Vec::new();
            if let Some(ref u) = a.website_url {
                l.push((tr_str(lang, "网站", "Website"), u.clone()));
            }
            (
                a.creator_name.clone(),
                (!a.version.is_empty()).then(|| a.version.clone()),
                l,
            )
        }
        MarketplaceAppEntry::Custom(_) => (
            tr_str(lang, "自定义", "Custom").to_string(),
            None,
            Vec::new(),
        ),
    };

    let info_card = apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "信息", "Information")),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .line_height(px(20.0))
                .text_color(ob.text_secondary())
                .child(description),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(10.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(info_fact_row(
                    tr_str(lang, "开发者", "Developer"),
                    developer,
                    pal,
                ))
                .child(info_fact_row(
                    tr_str(lang, "分类", "Category"),
                    category_localized_label(app.category(), lang).to_string(),
                    pal,
                ))
                .when(!matches!(app, MarketplaceAppEntry::Custom(_)), |el| {
                    el.child(info_fact_row(
                        tr_str(lang, "真实连接次数", "Verified installs"),
                        format!("{install_count}"),
                        pal,
                    ))
                })
                .when_some(version, |el, v| {
                    el.child(info_fact_row(tr_str(lang, "版本", "Version"), v, pal))
                })
                .children(links.into_iter().enumerate().map(|(i, (lbl, url))| {
                    let url_open = url.clone();
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(lbl),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("mkt-info-link-{i}")))
                                .min_w(px(0.0))
                                .truncate()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: url_open.clone(),
                                        });
                                    }),
                                )
                                .child(url),
                        )
                })),
        );
    page = page.child(info_card);

    // Danger Zone (Disconnect / Remove)
    if connected || matches!(app, MarketplaceAppEntry::Custom(_)) {
        let is_custom = matches!(app, MarketplaceAppEntry::Custom(_));
        let custom_srv_id = match &app {
            MarketplaceAppEntry::Custom(s) => Some(s.id.clone()),
            _ => None,
        };
        let app_id_disc = app_id.to_string();
        page = page.child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if is_custom {
                                    tr_str(lang, "移除服务器", "Remove server").to_string()
                                } else if lang.starts_with("zh") {
                                    format!("断开 {app_name}")
                                } else {
                                    format!("Disconnect {app_name}")
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(if is_custom {
                                    tr_str(
                                        lang,
                                        "你的助手将无法再使用该服务器，其设置会被删除。",
                                        "Your agents will no longer be able to use this server.",
                                    )
                                } else {
                                    tr_str(
                                        lang,
                                        "移除本机与云端加密凭据并注销实时工具，之后可随时重新连接。",
                                        "Remove local & cloud encrypted credentials and unregister live tools.",
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .id("mkt-app-disconnect-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgba(0xE5393522))
                        .border_1()
                        .border_color(rgba(0xE5393555))
                        .hover(|s| s.bg(rgba(0xE5393538)))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.danger())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(ref sid) = custom_srv_id {
                                    cx.emit(ContentHubEvent::MarketplaceRemoveCustomMcp {
                                        server_id: sid.clone(),
                                    });
                                    this.marketplace.pop_route();
                                } else {
                                    cx.emit(ContentHubEvent::MarketplaceDisconnectApp {
                                        app_id: app_id_disc.clone(),
                                    });
                                }
                                cx.notify();
                            }),
                        )
                        .child(if is_custom {
                            tr_str(lang, "移除", "Remove")
                        } else {
                            tr_str(lang, "断开连接", "Disconnect")
                        }),
                ),
        );
    }

    page.into_any_element()
}

fn render_discovered_tools_card(
    app_id: &str,
    tools: &[MarketplaceToolSchemaDto],
    is_probing: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let app_id_probe = app_id.to_string();
    let title = if lang.starts_with("zh") {
        format!("已发现的实时工具 ({})", tools.len())
    } else {
        format!("Live discovered tools ({})", tools.len())
    };

    let mut card = apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(title),
                )
                .child(
                    openbot_secondary_btn(
                        "mkt-app-reprobe-tools-btn",
                        if is_probing {
                            tr_str(lang, "探测中…", "Probing…")
                        } else {
                            tr_str(lang, "重新探测工具", "Re-probe tools")
                        },
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::MarketplaceProbeApp {
                                app_id: app_id_probe.clone(),
                            });
                        }),
                    ),
                ),
        );

    if tools.is_empty() {
        card = card.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .text_color(ob.text_muted())
                .child(tr_str(
                    lang,
                    "暂未探测到工具列表，点击「重新探测工具」发起实时 MCP tools/list 握手。",
                    "No tools discovered yet. Click \"Re-probe tools\" to run live MCP tools/list.",
                )),
        );
    } else {
        for tool in tools.iter().take(24) {
            card = card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_canvas())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tool.name.clone()),
                    )
                    .when(!tool.description.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(tool.description.clone()),
                        )
                    }),
            );
        }
        if tools.len() > 24 {
            card = card.child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(
                if lang.starts_with("zh") {
                    format!("还有 {} 个工具已注册可供助手调用。", tools.len() - 24)
                } else {
                    format!(
                        "+{} more live tools registered for agents.",
                        tools.len() - 24
                    )
                },
            ));
        }
    }

    card
}

fn render_published_app_setup_card(
    ws: &mut ContentHubWorkspace,
    listing: &MarketplaceAppListingDto,
    connected: bool,
    is_connecting: bool,
    current_label: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let draft = ws.marketplace.setup_draft.clone().unwrap_or_default();
    let pri_focused = ws.active_input == ContentHubInputTarget::MarketplaceSetupPrimary;
    let app_id = listing.app_id.clone();
    let auth_kind = listing.auth_kind.clone();
    let endpoint_display = listing
        .url
        .clone()
        .or_else(|| listing.command.clone())
        .unwrap_or_else(|| listing.server_name.clone());

    let mut card = apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(160.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "已上架连接器", "Published Connector")),
                        )
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "MCP ({}) · {}",
                                    listing.transport.to_uppercase(),
                                    endpoint_display
                                )),
                        ),
                )
                .when_some(current_label, |el, lbl| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(ob.success())
                            .child(format!("✓ {lbl}")),
                    )
                }),
        );

    if auth_kind != "open" {
        let placeholder = if auth_kind == "local" {
            "http://127.0.0.1:8080/mcp"
        } else {
            tr_str(
                lang,
                "输入访问令牌 / API Key…",
                "Enter access token / API key…",
            )
        };
        card = card.child(
            render_editable_field_box(
                "mkt-published-primary-input",
                &draft.primary,
                placeholder,
                pri_focused,
                false,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.focus_input(ContentHubInputTarget::MarketplaceSetupPrimary, cx);
                }),
            ),
        );
    }

    if let Some(ref err) = draft.error {
        card = card.child(
            div()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(rgba(0xE539351E))
                .border_1()
                .border_color(rgba(0xE5393555))
                .text_size(px(12.0))
                .text_color(ob.danger())
                .child(err.clone()),
        );
    }

    let is_local = auth_kind == "local";
    card.child(
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.0))
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "连接时将实时执行 MCP initialize + tools/list 握手校验。",
                        "Live MCP initialize + tools/list verification runs on connect.",
                    )),
            )
            .child(
                openbot_primary_cta_btn(
                    "mkt-published-connect-btn",
                    if is_connecting {
                        tr_str(lang, "验证中…", "Verifying…")
                    } else if connected {
                        tr_str(lang, "重新验证并连接", "Reconnect & verify")
                    } else {
                        tr_str(lang, "验证并连接", "Verify & Connect")
                    },
                    pal,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        let raw = this
                            .marketplace
                            .setup_draft
                            .as_ref()
                            .map(|d| d.primary.text.trim().to_string())
                            .unwrap_or_default();
                        let mut auth_values = BTreeMap::new();
                        let override_url = if is_local && !raw.is_empty() {
                            Some(raw)
                        } else {
                            if !raw.is_empty() {
                                auth_values.insert("oauth_token".to_string(), raw);
                            }
                            None
                        };
                        cx.emit(ContentHubEvent::MarketplaceConnectPublished {
                            app_id: app_id.clone(),
                            auth_values,
                            override_url,
                        });
                    }),
                ),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_native_connector_setup_card(
    ws: &mut ContentHubWorkspace,
    conn: &'static OpenBotConnectorCatalogItem,
    connected: bool,
    is_connecting: bool,
    current_label: Option<&str>,
    _last_error: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let app_entry = MarketplaceAppEntry::Connector(conn);
    let conn_id = conn.connector_id.clone();

    // 1:1 OpenBot Connected GitHub Layout (`image_6.png`):
    // - Card 1: `账号` (`@login` + verified status + reconnect button)
    // - Card 2: `仓库` (`助手只能使用已安装 GitHub App 的仓库。` + `[↗ 选择仓库]` + searchable repo list or empty box)
    if connected && conn_id == "github" {
        let login = ws
            .marketplace
            .github_login_for_connected()
            .unwrap_or_else(|| {
                current_label
                    .unwrap_or("GitHub")
                    .trim_start_matches('@')
                    .to_string()
            });
        let app_slug = ws.marketplace.github_app_slug();
        let client_id = ws.marketplace.github_client_id();
        let install_url = github_app_install_url(&app_slug);
        let revoke_url = github_app_revoke_url(&client_id);
        let all_repos = ws.marketplace.github_repos_for_connected();
        let filter_q = ws.marketplace.github_repo_filter.text.trim().to_lowercase();
        let filtered_repos: Vec<_> = all_repos
            .iter()
            .filter(|r| filter_q.is_empty() || r.full_name.to_lowercase().contains(&filter_q))
            .cloned()
            .collect();
        let repo_filter_field = ws.marketplace.github_repo_filter.clone();
        let repo_filter_focused =
            ws.active_input == ContentHubInputTarget::MarketplaceGitHubRepoFilter;
        let is_probing = ws.marketplace.probing_app_id.as_deref() == Some("connector:github");

        let account_card = apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(lang, "账号", "Account")),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(30.0))
                                    .h(px(30.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(rgb(0x24292F))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(tg_icon_rgba(
                                        IconName::BrandGitHub,
                                        16.0,
                                        rgba(0xFFFFFFFF),
                                    )),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(format!("@{login}")),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                openbot_secondary_btn(
                                    "mkt-github-revoke-link",
                                    tr_str(lang, "管理授权 ↗", "Manage on GitHub ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: revoke_url.clone(),
                                        });
                                    }),
                                ),
                            )
                            .child(
                                openbot_secondary_btn(
                                    "mkt-github-reauth-btn",
                                    tr_str(lang, "切换账号", "Switch account"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceStartGitHubConnect);
                                    }),
                                ),
                            ),
                    ),
            );

        let mut repos_card = apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(if all_repos.is_empty() {
                                        tr_str(lang, "仓库", "Repositories").to_string()
                                    } else if lang.starts_with("zh") {
                                        format!("仓库 ({})", all_repos.len())
                                    } else {
                                        format!("Repositories ({})", all_repos.len())
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .text_size(px(12.5))
                                    .text_color(ob.text_muted())
                                    .child(tr_str(
                                        lang,
                                        "助手只能使用已安装 GitHub App 的仓库。",
                                        "Agents can only access repositories where the GitHub App is installed.",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                openbot_secondary_btn(
                                    "mkt-github-refresh-repos-btn",
                                    if is_probing {
                                        tr_str(lang, "刷新中…", "Refreshing…")
                                    } else {
                                        tr_str(lang, "刷新", "Refresh")
                                    },
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceProbeApp {
                                            app_id: "connector:github".to_string(),
                                        });
                                    }),
                                ),
                            )
                            .child(
                                openbot_secondary_btn(
                                    "mkt-github-choose-repos-btn",
                                    tr_str(lang, "选择仓库 ↗", "Choose repositories ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: install_url.clone(),
                                        });
                                    }),
                                ),
                            ),
                    ),
            );

        if all_repos.is_empty() {
            repos_card = repos_card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(14.0))
                    .py(px(18.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_canvas())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "还没有可用的仓库。点击上方的「选择仓库」，并选择你想让助手使用的仓库。",
                        "No repositories yet. Click \"Choose repositories\" above and pick the repos you want your agents to access.",
                    )),
            );
        } else {
            if all_repos.len() > 6 {
                repos_card = repos_card.child(
                    render_editable_field_box(
                        "mkt-github-repo-filter-input",
                        &repo_filter_field,
                        tr_str(lang, "筛选仓库…", "Filter repositories…"),
                        repo_filter_focused,
                        false,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.focus_input(
                                ContentHubInputTarget::MarketplaceGitHubRepoFilter,
                                cx,
                            );
                        }),
                    ),
                );
            }
            const MAX_VISIBLE_REPOS: usize = 100;
            let mut list_col = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(6.0));
            for repo in filtered_repos.iter().take(MAX_VISIBLE_REPOS) {
                let repo_url = format!("https://github.com/{}", repo.full_name);
                let hover_bg = ob.bg_control_hover();
                list_col = list_col.child(
                    div()
                        .id(SharedString::from(format!(
                            "mkt-gh-repo-{}",
                            repo.full_name
                        )))
                        .cursor_pointer()
                        .w_full()
                        .min_w(px(0.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                    url: repo_url.clone(),
                                });
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .child(repo.full_name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(ob.bg_control())
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(if repo.private {
                                    tr_str(lang, "私有", "Private")
                                } else {
                                    tr_str(lang, "公开", "Public")
                                }),
                        ),
                );
            }
            if filtered_repos.len() > MAX_VISIBLE_REPOS {
                let remaining = filtered_repos.len() - MAX_VISIBLE_REPOS;
                let hint = if lang.starts_with("zh") {
                    format!(
                        "已显示前 {MAX_VISIBLE_REPOS} 个仓库（还有 {remaining} 个），可在上方筛选框输入关键词搜索。"
                    )
                } else {
                    format!(
                        "Showing first {MAX_VISIBLE_REPOS} repositories ({remaining} more). Use the filter box above to search."
                    )
                };
                list_col = list_col.child(
                    div()
                        .pt(px(4.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .child(hint),
                );
            }
            repos_card = repos_card.child(list_col);
        }

        return div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(account_card)
            .child(repos_card);
    }

    // Connected card for all other native connectors (Slack, Discord, Telegram, WhatsApp, Vaults, X)
    if connected {
        let app_for_switch = app_entry.clone();
        let display_acct = current_label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&conn.name)
            .to_string();
        let section_title = match conn_id.as_str() {
            "slack" => tr_str(lang, "工作区", "Workspace"),
            "discord" => tr_str(lang, "服务器", "Server"),
            "telegram" => tr_str(lang, "已绑定的 Telegram 机器人", "Linked Telegram Bot"),
            "whatsapp" => tr_str(lang, "WhatsApp 账号", "WhatsApp Account"),
            "onepassword" | "bitwarden" | "protonpass" => {
                tr_str(lang, "已授权的密码库", "Connected Vault")
            }
            _ => tr_str(lang, "账号", "Account"),
        };

        return apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(section_title),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(ob.success()),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(display_acct),
                            ),
                    )
                    .child(
                        openbot_secondary_btn(
                            "mkt-native-switch-account-btn",
                            tr_str(lang, "重新连接", "Reconnect"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                trigger_connect_for_app(this, &app_for_switch, false, cx);
                            }),
                        ),
                    ),
            );
    }

    // Disconnected native connector: Clean OpenBot 1:1 launch card (ZERO raw red banners or manual token forms!)
    let (headline, body_copy, cta_label) = match conn_id.as_str() {
        "github" => github_disconnected_card_copy(lang, ws.marketplace.github_oauth_enabled()),
        "slack" => (
            tr_str(
                lang,
                "在浏览器中连接 Slack 工作区",
                "Connect your Slack workspace",
            ),
            tr_str(
                lang,
                "直接跳转 Slack 官方授权页完成工作区绑定，授权后你的助手即可读取频道、回复消息并参与团队协作。",
                "Redirect to Slack's official OAuth screen to authorize your workspace so agents can read channels and post replies.",
            ),
            tr_str(lang, "连接 Slack", "Connect Slack"),
        ),
        "discord" => (
            tr_str(
                lang,
                "在浏览器中连接 Discord 服务器",
                "Connect your Discord server",
            ),
            tr_str(
                lang,
                "通过 Discord 官方 OAuth2 授权安装机器人到你的服务器，助手即可在频道中读取与回复消息。",
                "Authorize via Discord OAuth2 to add the assistant to your server.",
            ),
            tr_str(lang, "连接 Discord", "Connect Discord"),
        ),
        "telegram" => (
            tr_str(lang, "一键配对 Telegram", "Connect Telegram"),
            tr_str(
                lang,
                "通过 Telegram 深度链接快速配对私聊或群组，或绑定你自己的 @BotFather 机器人。",
                "Pair a private chat or group via Telegram deep-link, or connect your own @BotFather bot.",
            ),
            tr_str(lang, "连接 Telegram", "Connect Telegram"),
        ),
        "whatsapp" => (
            tr_str(lang, "连接 WhatsApp", "Connect WhatsApp"),
            tr_str(
                lang,
                "通过 Meta WhatsApp Cloud API 引导向导绑定你的企业号码，让助手实时收发 WhatsApp 消息。",
                "Connect your WhatsApp Business number via the guided Meta Cloud API wizard.",
            ),
            tr_str(lang, "连接 WhatsApp", "Connect WhatsApp"),
        ),
        "onepassword" | "bitwarden" | "protonpass" => (
            tr_str(
                lang,
                "自动检测本机密码库 CLI",
                "Connect local password vault CLI",
            ),
            tr_str(
                lang,
                "自动检测本机已安装的命令行工具与登录状态（Proton Pass 支持一键浏览器登录），全程凭证保存在本地安全保管库中。",
                "Automatically detects your local CLI installation and sign-in state (Proton Pass supports 1-click browser login).",
            ),
            tr_str(lang, "检测并连接", "Detect & Connect"),
        ),
        "x" => (
            tr_str(lang, "启用 X 助手连接", "Enable X Assistant"),
            tr_str(
                lang,
                "无需付费 API Key 即可为 Fabushi 助手开启 X 内容协作与动态管理，也支持可选接入 X API v2。",
                "Enable X assistant workflows with zero API key friction, or optionally link an X API v2 Bearer token.",
            ),
            tr_str(lang, "连接 X", "Connect X"),
        ),
        _ => (
            tr_str(lang, "连接服务", "Connect service"),
            tr_str(
                lang,
                "点击下方按钮启动连接向导。",
                "Click below to start the connection wizard.",
            ),
            tr_str(lang, "连接", "Connect"),
        ),
    };

    let app_for_cta = app_entry.clone();
    apple_grouped_card(pal)
        .p(px(18.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(16.0))
        .gap_y(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w(px(220.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(headline),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(12.5))
                        .line_height(px(18.5))
                        .text_color(ob.text_muted())
                        .child(body_copy),
                ),
        )
        .child(
            openbot_primary_cta_btn(
                "mkt-native-launch-wizard-btn",
                if is_connecting {
                    tr_str(lang, "连接中…", "Connecting…")
                } else {
                    cta_label
                },
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    trigger_connect_for_app(this, &app_for_cta, false, cx);
                }),
            ),
        )
}

fn render_plugin_setup_card(
    ws: &mut ContentHubWorkspace,
    plugin: &'static OpenBotPluginCatalogItem,
    connected: bool,
    current_label: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let app_entry = MarketplaceAppEntry::Plugin(plugin);
    let is_connecting = ws.marketplace.connecting_app_id.as_deref() == Some(plugin.id.as_str());

    let endpoint_display = plugin
        .url
        .clone()
        .or_else(|| {
            plugin.command.as_ref().map(|cmd| {
                if plugin.args.is_empty() {
                    cmd.clone()
                } else {
                    format!("{cmd} {}", plugin.args.join(" "))
                }
            })
        })
        .unwrap_or_else(|| plugin.server_name.clone());

    let (subtitle, cta_text) = match plugin.auth_kind.as_str() {
        "open" => (
            tr_str(
                lang,
                "无需登录或密钥，点击即可通过 MCP 协议实时发现工具并接入助手。",
                "No sign-in or API key needed. Connects directly via MCP and discovers live tools.",
            )
            .to_string(),
            if connected {
                tr_str(lang, "重新连接", "Reconnect").to_string()
            } else {
                tr_str(lang, "连接", "Connect").to_string()
            },
        ),
        "key" => (
            tr_str(
                lang,
                "需要服务商提供的 API 密钥，点击打开安全配置窗口完成验证。",
                "Requires an API key from the provider. Click to open the guided setup dialog.",
            )
            .to_string(),
            if connected {
                tr_str(lang, "更新密钥", "Update key").to_string()
            } else {
                tr_str(lang, "配置密钥并连接", "Enter API key").to_string()
            },
        ),
        "local" => (
            tr_str(
                lang,
                "连接你本机运行的桌面端本地 MCP 服务（如 Figma Dev Mode）。",
                "Connects to the local MCP server running inside the desktop app on your computer.",
            )
            .to_string(),
            if connected {
                tr_str(lang, "重新连接本地服务", "Reconnect local").to_string()
            } else {
                tr_str(lang, "连接本地服务", "Connect local app").to_string()
            },
        ),
        _ => (
            if lang.starts_with("zh") {
                format!(
                    "通过真实 OAuth 2.1 (PKCE) 在浏览器中登录 {}，授权后自动同步实时工具。",
                    plugin.name
                )
            } else {
                format!(
                    "Sign in with {} in your browser via OAuth 2.1 (PKCE) to discover live MCP tools.",
                    plugin.name
                )
            },
            if connected {
                tr_str(lang, "重新授权登录", "Re-authenticate").to_string()
            } else if lang.starts_with("zh") {
                format!("前往 {} 登录 ↗", plugin.name)
            } else {
                format!("Sign in with {} ↗", plugin.name)
            },
        ),
    };

    let app_for_cta = app_entry.clone();
    let docs_url = plugin.auth_docs_url.clone();
    let docs_lbl = plugin
        .auth_docs_label
        .clone()
        .unwrap_or_else(|| tr_str(lang, "获取密钥", "Get a key").to_string());

    apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(160.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if connected {
                                    tr_str(lang, "已连接的 MCP 服务", "Connected MCP service")
                                } else {
                                    tr_str(lang, "连接", "Connection")
                                }),
                        )
                        .child(
                            div()
                                .min_w(px(0.0))
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(format!(
                                    "MCP ({}) · {}",
                                    plugin.transport.to_uppercase(),
                                    endpoint_display
                                )),
                        ),
                )
                .when_some(current_label.filter(|_| connected), |el, lbl| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .text_color(ob.success())
                            .child(
                                div()
                                    .w(px(6.5))
                                    .h(px(6.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(ob.success()),
                            )
                            .child(lbl.to_string()),
                    )
                }),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_secondary())
                                .child(subtitle),
                        )
                        .when_some(docs_url.filter(|_| plugin.auth_kind == "key"), |el, u| {
                            el.child(
                                div()
                                    .id("mkt-plugin-detail-docs-link")
                                    .cursor_pointer()
                                    .text_size(px(12.0))
                                    .text_color(ob.accent_text())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                url: u.clone(),
                                            });
                                        }),
                                    )
                                    .child(format!("{docs_lbl} ↗")),
                            )
                        }),
                )
                .child(
                    openbot_primary_cta_btn(
                        "mkt-plugin-launch-connect-btn",
                        if is_connecting {
                            tr_str(lang, "连接中…", "Connecting…").to_string()
                        } else {
                            cta_text
                        },
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            trigger_connect_for_app(this, &app_for_cta, false, cx);
                        }),
                    ),
                ),
        )
}

fn render_custom_server_info_card(
    srv: &McpServerConfig,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let is_stdio = srv.transport == McpTransport::Stdio;
    let cmd = srv.command.as_deref().unwrap_or("");
    let addr = if is_stdio {
        if srv.args.is_empty() {
            cmd.to_string()
        } else {
            format!("{cmd} {}", srv.args.join(" "))
        }
    } else {
        srv.url.as_deref().unwrap_or("").to_string()
    };

    apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "服务器", "Server")),
        )
        .child(info_fact_row(
            tr_str(lang, "传输方式", "Transport"),
            if is_stdio {
                "STDIO".to_string()
            } else {
                "Streamable HTTP".to_string()
            },
            pal,
        ))
        .child(info_fact_row(
            if is_stdio {
                tr_str(lang, "命令", "Command")
            } else {
                tr_str(lang, "地址", "Address")
            },
            addr,
            pal,
        ))
        .when(!srv.env.is_empty(), |el| {
            el.child(info_fact_row(
                tr_str(lang, "环境变量", "Environment variables"),
                format!(
                    "{} {}",
                    srv.env.len(),
                    tr_str(lang, "项已配置", "configured")
                ),
                pal,
            ))
        })
        .when(!srv.headers.is_empty(), |el| {
            el.child(info_fact_row(
                tr_str(lang, "请求头", "Headers"),
                format!(
                    "{} {}",
                    srv.headers.len(),
                    tr_str(lang, "项已配置", "configured")
                ),
                pal,
            ))
        })
}

fn render_custom_server_form_page(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let form = ws.marketplace.custom_form.clone();
    let is_edit = form.edit_server_id.is_some();
    let is_stdio = form.transport == McpTransport::Stdio;
    let active_bg = ob.bg_control_active();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let text_muted = ob.text_muted();

    let transport_switch = div()
        .p(px(3.0))
        .rounded(px(10.0))
        .bg(ob.bg_canvas())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .gap(px(2.0))
        .child(
            div()
                .id("mkt-custom-transport-stdio")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .when(is_stdio, |el| el.bg(active_bg))
                .when(!is_stdio, |el| el.hover(move |s| s.bg(hover_bg)))
                .text_size(px(12.0))
                .font_weight(if is_stdio {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_stdio { text_pri } else { text_muted })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.marketplace.custom_form.transport = McpTransport::Stdio;
                        cx.notify();
                    }),
                )
                .child("STDIO"),
        )
        .child(
            div()
                .id("mkt-custom-transport-http")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .when(!is_stdio, |el| el.bg(active_bg))
                .when(is_stdio, |el| el.hover(move |s| s.bg(hover_bg)))
                .text_size(px(12.0))
                .font_weight(if !is_stdio {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if !is_stdio { text_pri } else { text_muted })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.marketplace.custom_form.transport = McpTransport::Http;
                        cx.notify();
                    }),
                )
                .child("Streamable HTTP"),
        );

    let mut page = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if is_edit {
                            tr_str(lang, "编辑自定义 MCP 服务器", "Edit custom MCP server")
                        } else {
                            tr_str(lang, "添加自定义 MCP 服务器", "Connect a custom MCP server")
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "支持 STDIO 本地命令行或 Streamable HTTP 远程端点，保存后所有授权助手即可调用。",
                            "Connect any STDIO command or Streamable HTTP MCP endpoint for your agents.",
                        )),
                ),
        )
        // Server Details card
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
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
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "服务器详情", "Server details")),
                        )
                        .child(transport_switch),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "名称 *", "Name *")),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-name-input",
                                &form.name,
                                tr_str(lang, "例如：my-internal-mcp", "e.g. my-internal-mcp"),
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomName,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomName,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "简介（上架到市场时展示，可选）",
                                    "Tagline (shown when publishing to Marketplace, optional)",
                                )),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-tagline-input",
                                &form.tagline,
                                tr_str(
                                    lang,
                                    "例如：查询内部工单系统与发布状态",
                                    "e.g. Query internal tickets and deploy status",
                                ),
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomTagline,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomTagline,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                ),
        );

    if is_stdio {
        page = page.child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang,
                            "启动配置 (STDIO)",
                            "Launch configuration (STDIO)",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "命令 *", "Command *")),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-cmd-input",
                                &form.command,
                                "npx",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomCommand,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomCommand,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "参数 (空格分隔)",
                                    "Arguments (space-separated)",
                                )),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-args-input",
                                &form.args,
                                "-y @modelcontextprotocol/server-filesystem ~/code",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomArgs,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomArgs,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "环境变量 (每行一条 KEY=VALUE)",
                                    "Environment variables (KEY=VALUE per line)",
                                )),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-env-input",
                                &form.env_lines,
                                "API_KEY=sk-...",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomEnv,
                                true,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomEnv,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "工作目录 (可选)",
                                    "Working directory (optional)",
                                )),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-workdir-input",
                                &form.working_dir,
                                "~/code",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomWorkDir,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomWorkDir,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                ),
        );
    } else {
        page = page.child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang,
                            "端点配置 (Streamable HTTP)",
                            "Endpoint configuration (Streamable HTTP)",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "服务器地址 *", "Server URL *")),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-url-input",
                                &form.url,
                                "https://mcp.example.com/mcp",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomUrl,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomUrl,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "请求头 (每行一条 Key: Value)",
                                    "Headers (Key: Value per line)",
                                )),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-custom-headers-input",
                                &form.header_lines,
                                "Authorization: Bearer ...",
                                ws.active_input == ContentHubInputTarget::MarketplaceCustomHeaders,
                                true,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceCustomHeaders,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                ),
        );
    }

    if let Some(ref err) = form.error {
        page = page.child(
            div()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(9.0))
                .bg(rgba(0xE539351E))
                .border_1()
                .border_color(rgba(0xE5393555))
                .text_size(px(12.5))
                .text_color(ob.danger())
                .child(err.clone()),
        );
    }

    if let Some((ok, ref msg)) = form.test_result {
        page = page.child(
            div()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(9.0))
                .bg(if ok {
                    rgba(0x31CF761E)
                } else {
                    rgba(0xF59E0B1E)
                })
                .border_1()
                .border_color(if ok {
                    rgba(0x31CF7655)
                } else {
                    rgba(0xF59E0B55)
                })
                .text_size(px(12.5))
                .text_color(if ok { ob.success() } else { ob.warning() })
                .child(msg.clone()),
        );
    }

    page = page.child(
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                openbot_secondary_btn(
                    "mkt-custom-test-btn",
                    tr_str(lang, "测试连接", "Test connection"),
                    pal,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        let f = &this.marketplace.custom_form;
                        cx.emit(ContentHubEvent::MarketplaceTestCustomMcp {
                            name: f.name.text.trim().to_string(),
                            transport: f.transport,
                            command: f.command.text.trim().to_string(),
                            args: f.parsed_args(),
                            env: f.parsed_env(),
                            working_dir: f.working_dir.text.trim().to_string(),
                            url: f.url.text.trim().to_string(),
                            headers: f.parsed_headers(),
                        });
                    }),
                ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        openbot_secondary_btn(
                            "mkt-custom-cancel-btn",
                            tr_str(lang, "取消", "Cancel"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.marketplace.pop_route();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        openbot_secondary_btn(
                            "mkt-custom-publish-btn",
                            tr_str(lang, "发布上架到市场", "Publish to Marketplace"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let f = &this.marketplace.custom_form;
                                cx.emit(ContentHubEvent::MarketplacePublishCustomApp {
                                    name: f.name.text.trim().to_string(),
                                    tagline: f.tagline.text.trim().to_string(),
                                    category: "other".to_string(),
                                    transport: f.transport,
                                    command: f.command.text.trim().to_string(),
                                    args: f.parsed_args(),
                                    env: f.parsed_env(),
                                    url: f.url.text.trim().to_string(),
                                    headers: f.parsed_headers(),
                                });
                            }),
                        ),
                    )
                    .child(
                        openbot_primary_cta_btn(
                            "mkt-custom-save-btn",
                            tr_str(lang, "连接并保存", "Connect & Save"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let f = &this.marketplace.custom_form;
                                cx.emit(ContentHubEvent::MarketplaceSaveCustomMcp {
                                    edit_server_id: f.edit_server_id.clone(),
                                    name: f.name.text.trim().to_string(),
                                    transport: f.transport,
                                    command: f.command.text.trim().to_string(),
                                    args: f.parsed_args(),
                                    env: f.parsed_env(),
                                    working_dir: f.working_dir.text.trim().to_string(),
                                    url: f.url.text.trim().to_string(),
                                    headers: f.parsed_headers(),
                                });
                            }),
                        ),
                    ),
            ),
    );

    page.into_any_element()
}

fn render_agent_featured_card(
    agent: &'static OpenBotAgentCatalogItem,
    added: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let ctrl_bg = ob.bg_control();
    let ctrl_hover = ob.bg_control_active();
    let slug_open = agent.slug.clone();
    let slug_act = agent.slug.clone();
    let hue = AvatarHue::from_degrees(agent.avatar_hue);

    let footer_str = if agent.routines.is_empty() {
        if lang.starts_with("zh") {
            format!("{} 个技能", agent.skills.len())
        } else {
            format!("{} skills", agent.skills.len())
        }
    } else if lang.starts_with("zh") {
        format!(
            "{} 个技能 · {} 个自动化任务",
            agent.skills.len(),
            agent.routines.len()
        )
    } else {
        format!(
            "{} skills · {} routines",
            agent.skills.len(),
            agent.routines.len()
        )
    };

    let btn_el: AnyElement = if added {
        div()
            .id(SharedString::from(format!(
                "mkt-agent-feat-open-{slug_act}"
            )))
            .cursor_pointer()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(ctrl_bg)
            .border_1()
            .border_color(ob.border_hairline())
            .hover(move |s| s.bg(ctrl_hover))
            .text_size(px(12.0))
            .text_color(ob.text_primary())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ContentHubEvent::MarketplaceOpenAgentChat {
                        slug: slug_act.clone(),
                    });
                }),
            )
            .child(tr_str(lang, "打开对话", "Open chat"))
            .into_any_element()
    } else {
        div()
            .id(SharedString::from(format!("mkt-agent-feat-add-{slug_act}")))
            .cursor_pointer()
            .px(px(11.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(ctrl_bg)
            .border_1()
            .border_color(ob.border_hairline())
            .hover(move |s| s.bg(ctrl_hover))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ob.text_primary())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ContentHubEvent::MarketplaceAddAgent {
                        slug: slug_act.clone(),
                    });
                }),
            )
            .child(format!("+ {}", tr_str(lang, "添加", "Add")))
            .into_any_element()
    };

    let excerpt: String = agent
        .description
        .lines()
        .next()
        .unwrap_or(&agent.title)
        .to_string();

    div()
        .id(SharedString::from(format!(
            "mkt-agent-feat-card-{}",
            agent.slug
        )))
        .cursor_pointer()
        .flex_1()
        .min_w(px(210.0))
        .p(px(16.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.marketplace.push_route(MarketplaceRoute::AgentDetail {
                    slug: slug_open.clone(),
                });
                cx.notify();
            }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(render_plush_seed_avatar(
                            &agent.slug,
                            hue,
                            None,
                            AvatarMood::Idle,
                            0.0,
                            true,
                            46.0,
                        ))
                        .child(btn_el),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(agent.name.clone()),
                        )
                        .child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(
                            if lang.starts_with("zh") {
                                format!("作者：{}", agent.creator_name)
                            } else {
                                format!("by {}", agent.creator_name)
                            },
                        )),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .max_h(px(36.0))
                        .overflow_hidden()
                        .text_color(ob.text_secondary())
                        .child(excerpt),
                ),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(footer_str),
        )
}

fn render_agent_row(
    agent: &'static OpenBotAgentCatalogItem,
    added: bool,
    yours: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let ctrl_bg = ob.bg_control();
    let ctrl_hover = ob.bg_control_active();
    let slug_open = agent.slug.clone();
    let slug_act = agent.slug.clone();
    let hue = AvatarHue::from_degrees(agent.avatar_hue);

    let action_el: AnyElement = if added && yours {
        openbot_secondary_btn(
            SharedString::from(format!("mkt-agent-openchat-{slug_act}")),
            tr_str(lang, "打开对话", "Open chat"),
            pal,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ContentHubEvent::MarketplaceOpenAgentChat {
                    slug: slug_act.clone(),
                });
            }),
        )
        .into_any_element()
    } else if added {
        div()
            .flex_shrink_0()
            .px(px(10.0))
            .py(px(5.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.5))
            .text_color(ob.text_muted())
            .child(tg_icon_rgba(IconName::SelectCheck, 13.0, ob.success()))
            .child(tr_str(lang, "已添加", "Added"))
            .into_any_element()
    } else {
        div()
            .id(SharedString::from(format!("mkt-agent-add-{slug_act}")))
            .flex_shrink_0()
            .cursor_pointer()
            .px(px(11.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(ctrl_bg)
            .border_1()
            .border_color(ob.border_hairline())
            .hover(move |s| s.bg(ctrl_hover))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ob.text_primary())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ContentHubEvent::MarketplaceAddAgent {
                        slug: slug_act.clone(),
                    });
                }),
            )
            .child(format!("+ {}", tr_str(lang, "添加", "Add")))
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!("mkt-agent-row-{}", agent.slug)))
        .cursor_pointer()
        .w_full()
        .px(px(8.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.marketplace.push_route(MarketplaceRoute::AgentDetail {
                    slug: slug_open.clone(),
                });
                cx.notify();
            }),
        )
        .child(render_plush_seed_avatar(
            &agent.slug,
            hue,
            None,
            AvatarMood::Idle,
            0.0,
            true,
            40.0,
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(agent.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .whitespace_nowrap()
                                .child(if lang.starts_with("zh") {
                                    format!("作者：{}", agent.creator_name)
                                } else {
                                    format!("by {}", agent.creator_name)
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(agent.title.clone()),
                ),
        )
        .child(action_el)
}

fn render_agents_browse(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let found = ws.marketplace.filtered_agents();
    let search_focused = ws.active_input == ContentHubInputTarget::MarketplaceSearch;
    let search_field = ws.marketplace.search.clone();
    let searching = !search_field.text.trim().is_empty();

    let mine: Vec<&'static OpenBotAgentCatalogItem> = found
        .iter()
        .copied()
        .filter(|a| ws.marketplace.is_agent_added(a))
        .collect();
    let available: Vec<&'static OpenBotAgentCatalogItem> = found
        .iter()
        .copied()
        .filter(|a| !ws.marketplace.is_agent_added(a))
        .collect();

    // Featured top 3 (matching OpenBot screenshot: Research Desk, Change Reviewer, Scope Writer)
    let mut featured: Vec<&'static OpenBotAgentCatalogItem> = if searching {
        Vec::new()
    } else {
        let mut picks: Vec<&'static OpenBotAgentCatalogItem> =
            available.iter().copied().filter(|a| a.featured).collect();
        picks.sort_by_key(|a| match a.slug.as_str() {
            "research-desk" => 0,
            "code-review-partner" => 1,
            "scope-writer" => 2,
            _ => 3,
        });
        picks.truncate(3);
        picks
    };
    if !searching && featured.is_empty() {
        featured = available.iter().copied().take(3).collect();
    }

    let mut content = div().w_full().flex().flex_col().gap(px(22.0)).child(
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(24.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "助手", "Agents")),
                            )
                            .child(div().text_size(px(13.5)).text_color(ob.text_muted()).child(
                                tr_str(
                                    lang,
                                    "带有自身指令和技能的现成助手。",
                                    "Ready-made agents with their own instructions and skills.",
                                ),
                            )),
                    )
                    .child(render_source_switch(
                        "mkt-agent-src",
                        ws.marketplace.agent_source,
                        true,
                        pal,
                        lang,
                        cx,
                    )),
            )
            .child(
                render_editable_field_box(
                    "mkt-agents-search-input",
                    &search_field,
                    tr_str(lang, "搜索", "Search"),
                    search_focused,
                    false,
                    pal,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.focus_input(ContentHubInputTarget::MarketplaceSearch, cx);
                    }),
                ),
            ),
    );

    if found.is_empty() {
        let mut others = Vec::new();
        let apps_n = ws.marketplace.filtered_apps(lang).len();
        let skills_n = ws.marketplace.filtered_skills().len();
        if apps_n > 0 {
            others.push((MarketplaceNavTab::Apps, apps_n));
        }
        if skills_n > 0 {
            others.push((MarketplaceNavTab::Skills, skills_n));
        }
        content = content.child(render_no_match_plush_state(
            tr_str(lang, "没有匹配的助手。", "No matching agents."),
            others,
            pal,
            lang,
            cx,
        ));
        return content.into_any_element();
    }

    if !mine.is_empty() {
        let rows: Vec<AnyElement> = mine
            .iter()
            .map(|a| render_agent_row(a, true, true, pal, lang, cx).into_any_element())
            .collect();
        content = content.child(
            div()
                .w_full()
                .pt(px(16.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(render_group_header(
                    "mkt-agents-yours-hdr",
                    tr_str(lang, "我的助手", "Your agents"),
                    Some(mine.len()),
                    false,
                    pal,
                    lang,
                    |_, _| {},
                    cx,
                ))
                .child(render_two_col_grid(rows)),
        );
    }

    if !featured.is_empty() {
        content = content.child(
            div()
                .w_full()
                .pt(px(16.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "精选", "Featured")),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_wrap()
                        .gap(px(12.0))
                        .children(featured.into_iter().map(|ag| {
                            let added = ws.marketplace.is_agent_added(ag);
                            render_agent_featured_card(ag, added, pal, lang, cx)
                        })),
                ),
        );
    }

    for &cat_slug in &SKILL_CATEGORIES {
        let bucket: Vec<&'static OpenBotAgentCatalogItem> = available
            .iter()
            .copied()
            .filter(|a| a.category.eq_ignore_ascii_case(cat_slug))
            .collect();
        if bucket.is_empty() {
            continue;
        }
        let total = bucket.len();
        let cat_owned = cat_slug.to_string();
        let rows: Vec<AnyElement> = bucket
            .iter()
            .take(AGENT_GROUP_LIMIT)
            .map(|a| render_agent_row(a, false, false, pal, lang, cx).into_any_element())
            .collect();
        content = content.child(
            div()
                .w_full()
                .pt(px(16.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(render_group_header(
                    SharedString::from(format!("mkt-agents-see-all-{cat_slug}")),
                    category_localized_label(cat_slug, lang),
                    Some(total),
                    total > AGENT_GROUP_LIMIT,
                    pal,
                    lang,
                    move |this, _cx| {
                        this.marketplace.push_route(MarketplaceRoute::AgentGroup {
                            category: cat_owned.clone(),
                        });
                    },
                    cx,
                ))
                .child(render_two_col_grid(rows)),
        );
    }

    content.into_any_element()
}

fn render_agent_group_page(
    ws: &mut ContentHubWorkspace,
    category: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let items: Vec<&'static OpenBotAgentCatalogItem> = ws
        .marketplace
        .filtered_agents()
        .into_iter()
        .filter(|a| a.category.eq_ignore_ascii_case(category))
        .collect();
    let rows: Vec<AnyElement> = items
        .iter()
        .map(|a| {
            let added = ws.marketplace.is_agent_added(a);
            render_agent_row(a, added, added, pal, lang, cx).into_any_element()
        })
        .collect();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(category_localized_label(category, lang)),
        )
        .child(render_two_col_grid(rows))
        .into_any_element()
}

fn render_agent_detail_page(
    ws: &mut ContentHubWorkspace,
    slug: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let Some(agent) = ws
        .marketplace
        .catalog()
        .agents
        .iter()
        .find(|a| a.slug == slug)
    else {
        return div()
            .p(px(24.0))
            .text_color(ob.text_muted())
            .child(tr_str(lang, "市场中没有该助手。", "Agent not found."))
            .into_any_element();
    };

    let added = ws.marketplace.is_agent_added(agent);
    let slug_act = agent.slug.clone();
    let hue = AvatarHue::from_degrees(agent.avatar_hue);

    let primary_action = if added {
        openbot_primary_cta_btn(
            "mkt-agent-detail-open-chat",
            tr_str(lang, "打开对话", "Open chat"),
            pal,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _, _, cx| {
                cx.emit(ContentHubEvent::MarketplaceOpenAgentChat {
                    slug: slug_act.clone(),
                });
            }),
        )
    } else {
        openbot_primary_cta_btn(
            "mkt-agent-detail-add-btn",
            format!("+ {}", tr_str(lang, "添加助手", "Add agent")),
            pal,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _, _, cx| {
                cx.emit(ContentHubEvent::MarketplaceAddAgent {
                    slug: slug_act.clone(),
                });
            }),
        )
    };

    let mut page = div().w_full().flex().flex_col().gap(px(18.0)).child(
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(render_plush_seed_avatar(
                        &agent.slug,
                        hue,
                        None,
                        AvatarMood::Idle,
                        0.0,
                        true,
                        52.0,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(20.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(agent.name.clone()),
                                    )
                                    .when(agent.verified, |el| {
                                        el.child(tg_icon_rgba(
                                            IconName::ShieldMod,
                                            15.0,
                                            ob.success(),
                                        ))
                                    }),
                            )
                            .child(div().text_size(px(13.0)).text_color(ob.text_muted()).child(
                                format!(
                                    "{} · {}",
                                    agent.title,
                                    if lang.starts_with("zh") {
                                        format!("作者：{}", agent.creator_name)
                                    } else {
                                        format!("by {}", agent.creator_name)
                                    }
                                ),
                            )),
                    ),
            )
            .child(primary_action),
    );

    // Included Skills
    if !agent.skills.is_empty() {
        let mut sk_card = apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(lang, "包含技能", "Included Skills")),
            );
        for (i, sk_slug) in agent.skills.iter().enumerate() {
            let meta = ws
                .marketplace
                .catalog()
                .skills
                .iter()
                .find(|s| s.slug == *sk_slug);
            let title = meta
                .map(|m| m.name.clone())
                .unwrap_or_else(|| sk_slug.clone());
            let desc = meta
                .map(|m| m.description.clone())
                .unwrap_or_else(|| format!("SKILL.md · {sk_slug}"));
            let open_slug = sk_slug.clone();
            let hover_bg = ob.bg_control_hover();
            sk_card = sk_card.child(
                div()
                    .id(SharedString::from(format!("mkt-agent-inc-skill-{i}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.marketplace.active_tab = MarketplaceNavTab::Skills;
                            this.marketplace.push_route(MarketplaceRoute::SkillDetail {
                                slug: open_slug.clone(),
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
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .truncate()
                                    .child(desc),
                            ),
                    )
                    .child(tg_icon_rgba(IconName::ChevronRight, 13.0, ob.text_muted())),
            );
        }
        page = page.child(sk_card);
    }

    // Included Routines
    if !agent.routines.is_empty() {
        let mut rt_card = apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(lang, "包含自动化任务", "Included Routines")),
            );
        for rt in &agent.routines {
            rt_card = rt_card.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_canvas())
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(rt.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(rt.schedule_summary.clone()),
                    ),
            );
        }
        page = page.child(rt_card);
    }

    // Instructions / Description card
    page = page.child(
        apple_grouped_card(pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(lang, "指令与信息", "Instructions & Information")),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(19.0))
                    .text_color(ob.text_secondary())
                    .child(agent.description.clone()),
            )
            .child(
                div()
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(info_fact_row(
                        tr_str(lang, "作者", "Creator"),
                        agent.creator_name.clone(),
                        pal,
                    ))
                    .child(info_fact_row(
                        tr_str(lang, "分类", "Category"),
                        category_localized_label(&agent.category, lang).to_string(),
                        pal,
                    ))
                    .child(info_fact_row(
                        tr_str(lang, "版本", "Version"),
                        format!("v{}", agent.version),
                        pal,
                    )),
            ),
    );

    page.into_any_element()
}

fn render_skill_row(
    ws: &ContentHubWorkspace,
    skill: &'static OpenBotSkillCatalogItem,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let hover_bg = ob.bg_control_hover();
    let ctrl_bg = ob.bg_control();
    let ctrl_hover = ob.bg_control_active();
    let installed_agents = ws.marketplace.agents_with_skill(&skill.slug);
    let installed_count = installed_agents.len();
    let slug_open = skill.slug.clone();
    let slug_btn = skill.slug.clone();
    let first_bot_id = ws
        .marketplace
        .bots
        .first()
        .map(|b| b.openbot_agent_id.clone());

    let btn_label = if installed_count > 0 {
        if lang.starts_with("zh") {
            format!("已安装 ({installed_count})")
        } else {
            format!("Installed ({installed_count})")
        }
    } else {
        format!("+ {}", tr_str(lang, "添加", "Add"))
    };

    div()
        .id(SharedString::from(format!("mkt-skill-row-{}", skill.slug)))
        .cursor_pointer()
        .w_full()
        .px(px(8.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.marketplace.push_route(MarketplaceRoute::SkillDetail {
                    slug: slug_open.clone(),
                });
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(38.0))
                .h(px(38.0))
                .flex_shrink_0()
                .rounded(px(9.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon_rgba(IconName::FileDoc, 17.0, ob.text_secondary())),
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
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(skill.name.clone()),
                        )
                        .when(skill.verified, |el| {
                            el.child(tg_icon_rgba(IconName::ShieldMod, 12.5, ob.success()))
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(skill.description.clone()),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("mkt-skill-add-{}", skill.slug)))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .bg(if installed_count > 0 {
                    rgba(0x31CF761F)
                } else {
                    ctrl_bg
                })
                .border_1()
                .border_color(if installed_count > 0 {
                    rgba(0x31CF7644)
                } else {
                    ob.border_hairline()
                })
                .hover(move |s| s.bg(ctrl_hover))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if installed_count > 0 {
                    ob.success()
                } else {
                    ob.text_primary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.marketplace.bots.len() == 1 {
                            if let Some(ref aid) = first_bot_id {
                                let already = installed_count > 0;
                                cx.emit(ContentHubEvent::MarketplaceToggleSkillForAgent {
                                    slug: slug_btn.clone(),
                                    agent_id: aid.clone(),
                                    install: !already,
                                });
                                return;
                            }
                        }
                        this.marketplace.push_route(MarketplaceRoute::SkillDetail {
                            slug: slug_btn.clone(),
                        });
                        cx.notify();
                    }),
                )
                .child(btn_label),
        )
}

fn render_skills_browse(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let skills = ws.marketplace.filtered_skills();
    let search_focused = ws.active_input == ContentHubInputTarget::MarketplaceSearch;
    let search_field = ws.marketplace.search.clone();
    let sort_mode = ws.marketplace.skill_sort;
    let active_bg = ob.bg_control_active();
    let hover_bg = ob.bg_control_hover();
    let text_pri = ob.text_primary();
    let text_muted = ob.text_muted();

    let mine: Vec<&'static OpenBotSkillCatalogItem> = skills
        .iter()
        .copied()
        .filter(|s| !ws.marketplace.agents_with_skill(&s.slug).is_empty())
        .collect();

    let sort_pills = [
        (
            MarketplaceSkillSortMode::Installs,
            "installs",
            tr_str(lang, "按安装量", "Installs"),
        ),
        (
            MarketplaceSkillSortMode::Updated,
            "updated",
            tr_str(lang, "按更新", "Updated"),
        ),
        (
            MarketplaceSkillSortMode::Name,
            "name",
            tr_str(lang, "按名称", "Name"),
        ),
    ];

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "技能", "Skills")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "教助手完成某项任务或使用某个工具的指令。",
                                            "Instructions that teach an agent how to do a job or use a tool.",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-skills-import-archive-btn",
                                        tr_str(lang, "导入插件压缩包", "Import Archive (.zip)"),
                                        pal,
                                    )
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .text_size(px(12.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::PickAndImportPluginArchive);
                                        }),
                                    ),
                                )
                                .child(render_source_switch(
                                    "mkt-skill-src",
                                    ws.marketplace.skill_source,
                                    false,
                                    pal,
                                    lang,
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div().flex_1().min_w(px(0.0)).child(
                                render_editable_field_box(
                                    "mkt-skills-search-input",
                                    &search_field,
                                    tr_str(lang, "搜索技能…", "Search skills…"),
                                    search_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceSearch,
                                            cx,
                                        );
                                    }),
                                ),
                            ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .children(sort_pills.into_iter().map(|(mode, slug, lbl)| {
                                    let active = sort_mode == mode;
                                    div()
                                        .id(SharedString::from(format!("mkt-skill-sort-{slug}")))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(6.0))
                                        .rounded(px(8.0))
                                        .when(active, |el| el.bg(active_bg))
                                        .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                                        .text_size(px(12.0))
                                        .text_color(if active { text_pri } else { text_muted })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.marketplace.skill_sort = mode;
                                                cx.notify();
                                            }),
                                        )
                                        .child(lbl)
                                })),
                        ),
                ),
        );

    if skills.is_empty() {
        let mut others = Vec::new();
        let apps_n = ws.marketplace.filtered_apps(lang).len();
        let agents_n = ws.marketplace.filtered_agents().len();
        if apps_n > 0 {
            others.push((MarketplaceNavTab::Apps, apps_n));
        }
        if agents_n > 0 {
            others.push((MarketplaceNavTab::Agents, agents_n));
        }
        content = content.child(render_no_match_plush_state(
            tr_str(lang, "没有匹配的技能。", "No matching skills."),
            others,
            pal,
            lang,
            cx,
        ));
        return content.into_any_element();
    }

    if !mine.is_empty() {
        let rows: Vec<AnyElement> = mine
            .iter()
            .take(SKILL_GROUP_LIMIT)
            .map(|s| render_skill_row(ws, s, pal, lang, cx).into_any_element())
            .collect();
        content = content.child(
            div()
                .w_full()
                .pt(px(16.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(render_group_header(
                    "mkt-skills-yours-see-all",
                    tr_str(lang, "我的技能", "Your skills"),
                    Some(mine.len()),
                    mine.len() > SKILL_GROUP_LIMIT,
                    pal,
                    lang,
                    |this, _cx| {
                        this.marketplace.push_route(MarketplaceRoute::SkillGroup {
                            group: "yours".to_string(),
                        });
                    },
                    cx,
                ))
                .child(render_two_col_grid(rows)),
        );
    }

    for &cat_slug in &SKILL_CATEGORIES {
        let bucket: Vec<&'static OpenBotSkillCatalogItem> = skills
            .iter()
            .copied()
            .filter(|s| s.category.eq_ignore_ascii_case(cat_slug))
            .collect();
        if bucket.is_empty() {
            continue;
        }
        let total = bucket.len();
        let cat_owned = cat_slug.to_string();
        let rows: Vec<AnyElement> = bucket
            .iter()
            .take(SKILL_GROUP_LIMIT)
            .map(|s| render_skill_row(ws, s, pal, lang, cx).into_any_element())
            .collect();
        content = content.child(
            div()
                .w_full()
                .pt(px(16.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(render_group_header(
                    SharedString::from(format!("mkt-skills-see-all-{cat_slug}")),
                    category_localized_label(cat_slug, lang),
                    Some(total),
                    total > SKILL_GROUP_LIMIT,
                    pal,
                    lang,
                    move |this, _cx| {
                        this.marketplace.push_route(MarketplaceRoute::SkillGroup {
                            group: cat_owned.clone(),
                        });
                    },
                    cx,
                ))
                .child(render_two_col_grid(rows)),
        );
    }

    content.into_any_element()
}

fn render_skill_group_page(
    ws: &mut ContentHubWorkspace,
    group: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let title = if group == "yours" {
        tr_str(lang, "我的技能", "Your skills")
    } else {
        category_localized_label(group, lang)
    };
    let items: Vec<&'static OpenBotSkillCatalogItem> = ws
        .marketplace
        .filtered_skills()
        .into_iter()
        .filter(|s| {
            if group == "yours" {
                !ws.marketplace.agents_with_skill(&s.slug).is_empty()
            } else {
                s.category.eq_ignore_ascii_case(group)
            }
        })
        .collect();
    let rows: Vec<AnyElement> = items
        .iter()
        .map(|s| render_skill_row(ws, s, pal, lang, cx).into_any_element())
        .collect();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(render_two_col_grid(rows))
        .into_any_element()
}

fn render_skill_detail_page(
    ws: &mut ContentHubWorkspace,
    slug: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let Some(skill) = ws
        .marketplace
        .catalog()
        .skills
        .iter()
        .find(|s| s.slug == slug)
    else {
        return div()
            .p(px(24.0))
            .text_color(ob.text_muted())
            .child(tr_str(lang, "市场中没有该技能。", "Skill not found."))
            .into_any_element();
    };

    let mut assign_card = apple_grouped_card(pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "安装到助手", "Install on Agents")),
        );

    if ws.marketplace.bots.is_empty() {
        assign_card = assign_card.child(
            div()
                .text_size(px(12.5))
                .text_color(ob.text_muted())
                .child(tr_str(
                    lang,
                    "还没有助手。请先在「助手」标签添加一个助手，或在「消息」中创建助手。",
                    "No agents yet. Add one from the Agents tab first.",
                )),
        );
    } else {
        for (idx, bot) in ws.marketplace.bots.iter().enumerate() {
            let installed = bot
                .installed_skill_slugs
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&skill.slug));
            let sk_slug = skill.slug.clone();
            let aid = bot.openbot_agent_id.clone();
            let hover_bg = ob.bg_control_hover();
            assign_card = assign_card.child(
                div()
                    .id(SharedString::from(format!("mkt-skill-assign-bot-{idx}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::MarketplaceToggleSkillForAgent {
                                slug: sk_slug.clone(),
                                agent_id: aid.clone(),
                                install: !installed,
                            });
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(ob.text_primary())
                            .child(bot.name.clone()),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(if installed {
                                rgba(0x31CF7624)
                            } else {
                                ob.bg_control()
                            })
                            .text_size(px(12.0))
                            .text_color(if installed {
                                ob.success()
                            } else {
                                ob.text_primary()
                            })
                            .child(if installed {
                                tr_str(lang, "✓ 已安装（点击卸载）", "✓ Installed (remove)")
                            } else {
                                tr_str(lang, "+ 安装", "+ Install")
                            }),
                    ),
            );
        }
    }

    let skill_preview = if skill.skill_md.trim().is_empty() {
        skill.description.clone()
    } else {
        skill.skill_md.chars().take(2400).collect()
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(46.0))
                        .h(px(46.0))
                        .rounded(px(11.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon_rgba(IconName::FileDoc, 20.0, ob.text_primary())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(20.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(skill.name.clone()),
                                )
                                .when(skill.verified, |el| {
                                    el.child(tg_icon_rgba(IconName::ShieldMod, 15.0, ob.success()))
                                }),
                        )
                        .child(div().text_size(px(13.0)).text_color(ob.text_muted()).child(
                            format!(
                                "{} · {}",
                                skill.creator_name,
                                category_localized_label(&skill.category, lang)
                            ),
                        )),
                ),
        )
        .child(assign_card)
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child("SKILL.md"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.5))
                        .text_color(ob.text_secondary())
                        .child(skill_preview),
                ),
        )
        .into_any_element()
}

fn info_fact_row(label: &str, value: String, pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .text_color(ob.text_muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.5))
                .text_color(ob.text_primary())
                .child(value),
        )
}

fn route_crumb_label(ws: &ContentHubWorkspace, route: &MarketplaceRoute, lang: &str) -> String {
    match route {
        MarketplaceRoute::Browse => ws.marketplace.active_tab.localized_label(lang).to_string(),
        MarketplaceRoute::AppGroup { category } | MarketplaceRoute::AgentGroup { category } => {
            category_localized_label(category, lang).to_string()
        }
        MarketplaceRoute::AppDetail { app_id } => ws
            .marketplace
            .find_app(app_id)
            .map(|a| a.name().to_string())
            .unwrap_or_else(|| app_id.clone()),
        MarketplaceRoute::CustomServerForm { edit_server_id } => {
            if edit_server_id.is_some() {
                tr_str(lang, "编辑服务器", "Edit server").to_string()
            } else {
                tr_str(lang, "添加自定义项", "Add custom").to_string()
            }
        }
        MarketplaceRoute::AgentDetail { slug } => ws
            .marketplace
            .catalog()
            .agents
            .iter()
            .find(|a| a.slug == *slug)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| slug.clone()),
        MarketplaceRoute::SkillGroup { group } => {
            if group == "yours" {
                tr_str(lang, "我的技能", "Your skills").to_string()
            } else {
                category_localized_label(group, lang).to_string()
            }
        }
        MarketplaceRoute::SkillDetail { slug } => ws
            .marketplace
            .catalog()
            .skills
            .iter()
            .find(|s| s.slug == *slug)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| slug.clone()),
    }
}

/// Renders the unified OpenBot 1:1 Marketplace workspace (`市场`).
pub fn render_marketplace_hub_view(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let active_tab = ws.marketplace.active_tab;
    let current_route = ws.marketplace.current_route().clone();
    let searching = !ws.marketplace.search.text.trim().is_empty();
    let your_apps = ws.marketplace.your_connected_apps();

    let count_badge = |tab: MarketplaceNavTab| -> Option<String> {
        if !searching {
            return None;
        }
        match tab {
            MarketplaceNavTab::Apps => Some(ws.marketplace.filtered_apps(&lang).len().to_string()),
            MarketplaceNavTab::Agents => Some(ws.marketplace.filtered_agents().len().to_string()),
            MarketplaceNavTab::Skills => Some(ws.marketplace.filtered_skills().len().to_string()),
            _ => None,
        }
    };

    // Left 256px Marketplace Navigation Sidebar (1:1 OpenBot + Mini Apps below Skills)
    let mut left_sidebar = div()
        .id("openbot-marketplace-left-nav")
        .w(px(MARKETPLACE_SIDEBAR_WIDTH))
        .flex_shrink_0()
        .h_full()
        .bg(ob.bg_sidebar())
        .border_r_1()
        .border_color(ob.border_hairline())
        .px(px(12.0))
        .py(px(16.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .px(px(10.0))
                .pb(px(10.0))
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(&lang, "市场", "Marketplace")),
        );

    // 1. Primary OpenBot 3 entries: 应用 (Connectors/Apps), 助手 (Agents), 技能 (Skills)
    for tab in MarketplaceNavTab::PRIMARY_TABS {
        let icon = match tab {
            MarketplaceNavTab::Apps => IconName::MarketplaceBlocks,
            MarketplaceNavTab::Agents => IconName::BotRobot,
            MarketplaceNavTab::Skills => IconName::FileDoc,
            _ => IconName::MarketplaceBlocks,
        };
        let is_viewing_owned_app = matches!(
            current_route,
            MarketplaceRoute::AppDetail { ref app_id } if your_apps.iter().any(|a| a.id() == *app_id)
        );
        let active = active_tab == tab && !(tab == MarketplaceNavTab::Apps && is_viewing_owned_app);
        left_sidebar = left_sidebar.child(
            render_nav_row(
                SharedString::from(format!("mkt-nav-{}", tab.slug())),
                icon,
                tab.localized_label(&lang),
                active,
                count_badge(tab),
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.marketplace.select_tab(tab);
                    this.selected_creation_id = None;
                    this.selected_catalog_item = None;
                    this.selected_detail_creation = None;
                    cx.notify();
                }),
            ),
        );
    }

    // 2. Separated section below `技能`: 小程序应用 (Mini Apps, with Games integrated as a category)
    left_sidebar = left_sidebar
        .child(
            div()
                .my(px(10.0))
                .mx(px(6.0))
                .h(px(1.0))
                .bg(ob.border_hairline()),
        )
        .child(
            div()
                .px(px(10.0))
                .pb(px(4.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_muted())
                .child(tr_str(&lang, "小程序", "Mini Apps")),
        );

    let online_miniapp_count = app_store_view::deduplicated_online_miniapp_count(ws);
    let plugins_total_count = ws.installed_fapp_records.len()
        + ws.remote_fapp_catalog
            .iter()
            .filter(|i| {
                i.distribution_kind
                    == gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind::FappBundle
                    && !ws
                        .installed_fapp_records
                        .iter()
                        .any(|r| r.app_id == i.id)
            })
            .count();

    for tab in MarketplaceNavTab::MEDIA_STORE_TABS {
        let icon = match tab {
            MarketplaceNavTab::MiniApps => IconName::HubAppStore,
            MarketplaceNavTab::Plugins => IconName::MarketplacePlug,
            _ => IconName::HubAppStore,
        };
        let active = active_tab == tab;
        let badge = match tab {
            MarketplaceNavTab::MiniApps if online_miniapp_count > 0 => {
                Some(online_miniapp_count.to_string())
            }
            MarketplaceNavTab::Plugins if plugins_total_count > 0 => {
                Some(plugins_total_count.to_string())
            }
            _ => None,
        };
        left_sidebar = left_sidebar.child(
            render_nav_row(
                SharedString::from(format!("mkt-nav-{}", tab.slug())),
                icon,
                tab.localized_label(&lang),
                active,
                badge,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.select_marketplace_tab_with_refresh(tab, cx);
                }),
            ),
        );
    }
    left_sidebar = left_sidebar.child(
        render_nav_row(
            "mkt-nav-submit-miniapp",
            IconName::HubPublish,
            tr_str(&lang, "发布小程序 / 插件", "Submit MiniApp / Plugin"),
            false,
            None,
            pal,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_this, _, _, cx| {
                cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                    initial_tab: crate::views::content_hub::MiniAppStudioTab::Website,
                });
            }),
        ),
    );

    // 3. Dynamic `你的应用` (`Your apps`) section: connected Connector apps + installed `.fapp` Plugins
    //    + saved Personal Web Shortcuts + saved Online Mini Apps (strictly deduplicated).
    let installed_fapps_sidebar: Vec<_> = ws.installed_fapp_records.clone();
    let saved_hosted_sidebar: Vec<_> = ws.installed_hosted_records.clone();
    let installed_online_miniapps_sidebar: Vec<_> = ws
        .installed_miniapps
        .iter()
        .filter(|m| {
            !crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url)
                && !ws
                    .installed_hosted_records
                    .iter()
                    .any(|rec| app_store_view::miniapp_entry_matches_hosted_record(m, rec))
        })
        .cloned()
        .collect();
    let total_your_apps = your_apps.len()
        + installed_fapps_sidebar.len()
        + saved_hosted_sidebar.len()
        + installed_online_miniapps_sidebar.len();

    if total_your_apps > 0 {
        left_sidebar = left_sidebar
            .child(
                div()
                    .my(px(10.0))
                    .mx(px(6.0))
                    .h(px(1.0))
                    .bg(ob.border_hairline()),
            )
            .child(
                div()
                    .px(px(10.0))
                    .pb(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_muted())
                            .child(tr_str(&lang, "你的应用", "Your apps")),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_dim())
                            .child(format!("{total_your_apps}")),
                    ),
            );
        for app in &your_apps {
            let aid = app.id();
            let active = active_tab == MarketplaceNavTab::Apps
                && matches!(
                    current_route,
                    MarketplaceRoute::AppDetail { ref app_id } if *app_id == aid
                );
            let hover_bg = ob.bg_control_hover();
            let active_bg = ob.bg_control_active();
            let aid_click = aid.clone();
            left_sidebar = left_sidebar.child(
                div()
                    .id(SharedString::from(format!("mkt-your-app-{aid}")))
                    .cursor_pointer()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .when(active, |el| el.bg(active_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_your_miniapp_key = None;
                            this.marketplace.active_tab = MarketplaceNavTab::Apps;
                            this.marketplace.open_setup_for_app(&aid_click);
                            this.marketplace.stack = vec![
                                MarketplaceRoute::Browse,
                                MarketplaceRoute::AppDetail {
                                    app_id: aid_click.clone(),
                                },
                            ];
                            cx.notify();
                        }),
                    )
                    .child(render_app_logo_tile(app, 20.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(if active {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .child(app.name().to_string()),
                    ),
            );
        }
        for rec in &installed_fapps_sidebar {
            let key = format!("fapp:{}", rec.app_id);
            let active = active_tab == MarketplaceNavTab::Plugins
                && ws.selected_your_miniapp_key.as_deref() == Some(key.as_str());
            let hover_bg = ob.bg_control_hover();
            let active_bg = ob.bg_control_active();
            let key_click = key.clone();
            let icon_emoji = rec
                .manifest
                .icon_emoji
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "🧩".to_string());
            left_sidebar = left_sidebar.child(
                div()
                    .id(SharedString::from(format!("mkt-your-fapp-{}", rec.app_id)))
                    .cursor_pointer()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .when(active, |el| el.bg(active_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_your_miniapp_key = Some(key_click.clone());
                            this.marketplace.active_tab = MarketplaceNavTab::Plugins;
                            this.active_sub_tab = "installed".to_string();
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(5.0))
                            .bg(rgba(0x22C55E22))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .child(icon_emoji),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(if active {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .child(rec.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgba(0x22C55E22))
                            .text_size(px(9.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x22C55E))
                            .child(tr_str(&lang, "插件", "Plugin")),
                    ),
            );
        }
        for rec in &saved_hosted_sidebar {
            let key = format!("hosted:{}", rec.app_id);
            let active = active_tab == MarketplaceNavTab::MiniApps
                && ws.active_sub_tab == "installed"
                && ws.selected_your_miniapp_key.as_deref() == Some(key.as_str());
            let hover_bg = ob.bg_control_hover();
            let active_bg = ob.bg_control_active();
            let key_click = key.clone();
            let icon_emoji = rec
                .manifest
                .icon_emoji
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "🌐".to_string());
            left_sidebar = left_sidebar.child(
                div()
                    .id(SharedString::from(format!("mkt-your-hosted-{}", rec.app_id)))
                    .cursor_pointer()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .when(active, |el| el.bg(active_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_your_miniapp_key = Some(key_click.clone());
                            this.marketplace.active_tab = MarketplaceNavTab::MiniApps;
                            this.active_sub_tab = "installed".to_string();
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(5.0))
                            .bg(ob.bg_control_active())
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .child(icon_emoji),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(if active {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .child(rec.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(ob.bg_control())
                            .text_size(px(9.5))
                            .text_color(ob.text_muted())
                            .child(tr_str(&lang, "网页", "Web")),
                    ),
            );
        }
        for mapp in &installed_online_miniapps_sidebar {
            let key = format!("miniapp:{}:{}", mapp.bot_username, mapp.short_name);
            let active = active_tab == MarketplaceNavTab::MiniApps
                && ws.active_sub_tab == "installed"
                && ws.selected_your_miniapp_key.as_deref() == Some(key.as_str());
            let hover_bg = ob.bg_control_hover();
            let active_bg = ob.bg_control_active();
            let key_click = key.clone();
            left_sidebar = left_sidebar.child(
                div()
                    .id(SharedString::from(format!(
                        "mkt-your-miniapp-{}-{}",
                        mapp.bot_username, mapp.short_name
                    )))
                    .cursor_pointer()
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .when(active, |el| el.bg(active_bg))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_your_miniapp_key = Some(key_click.clone());
                            this.marketplace.active_tab = MarketplaceNavTab::MiniApps;
                            this.active_sub_tab = "installed".to_string();
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(5.0))
                            .bg(rgba(0x3B82F622))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon_rgba(IconName::HubAppStore, 12.0, ob.accent())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(if active {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .child(mapp.title.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(ob.bg_control())
                            .text_size(px(9.5))
                            .text_color(ob.text_muted())
                            .child(tr_str(&lang, "小程序", "Mini App")),
                    ),
            );
        }
    }

    // Optional Breadcrumb Topbar (shown when stack depth > 1 on primary OpenBot tabs)
    let show_crumbs = matches!(
        active_tab,
        MarketplaceNavTab::Apps | MarketplaceNavTab::Agents | MarketplaceNavTab::Skills
    ) && ws.marketplace.stack.len() > 1;

    let crumb_bar: Option<Div> = if show_crumbs {
        let stack_snap = ws.marketplace.stack.clone();
        let last_idx = stack_snap.len().saturating_sub(1);
        let hover_bg = ob.bg_control_hover();
        let text_pri = ob.text_primary();
        let mut bar = div()
            .h(px(44.0))
            .flex_shrink_0()
            .w_full()
            .min_w(px(0.0))
            .px(px(24.0))
            .border_b_1()
            .border_color(ob.border_hairline())
            .bg(ob.bg_canvas())
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(6.0));
        for (idx, route) in stack_snap.iter().enumerate() {
            let lbl = route_crumb_label(ws, route, &lang);
            if idx > 0 {
                bar = bar.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .child("›"),
                );
            }
            if idx < last_idx {
                bar = bar.child(
                    div()
                        .id(SharedString::from(format!("mkt-crumb-{idx}")))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(hover_bg).text_color(text_pri))
                        .text_size(px(13.5))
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
        Some(bar)
    } else {
        None
    };

    // Right Scrollable Body
    let notice = ws.marketplace.notice_banner.clone();

    let inner_body: AnyElement = match active_tab {
        MarketplaceNavTab::Apps => match current_route {
            MarketplaceRoute::Browse => render_apps_browse(ws, pal, &lang, cx),
            MarketplaceRoute::AppGroup { ref category } => {
                render_app_group_page(ws, category, pal, &lang, cx)
            }
            MarketplaceRoute::AppDetail { ref app_id } => {
                render_app_detail_page(ws, app_id, pal, &lang, cx)
            }
            MarketplaceRoute::CustomServerForm { .. } => {
                render_custom_server_form_page(ws, pal, &lang, cx)
            }
            _ => render_apps_browse(ws, pal, &lang, cx),
        },
        MarketplaceNavTab::Agents => match current_route {
            MarketplaceRoute::Browse => render_agents_browse(ws, pal, &lang, cx),
            MarketplaceRoute::AgentGroup { ref category } => {
                render_agent_group_page(ws, category, pal, &lang, cx)
            }
            MarketplaceRoute::AgentDetail { ref slug } => {
                render_agent_detail_page(ws, slug, pal, &lang, cx)
            }
            _ => render_agents_browse(ws, pal, &lang, cx),
        },
        MarketplaceNavTab::Skills => match current_route {
            MarketplaceRoute::Browse => render_skills_browse(ws, pal, &lang, cx),
            MarketplaceRoute::SkillGroup { ref group } => {
                render_skill_group_page(ws, group, pal, &lang, cx)
            }
            MarketplaceRoute::SkillDetail { ref slug } => {
                render_skill_detail_page(ws, slug, pal, &lang, cx)
            }
            _ => render_skills_browse(ws, pal, &lang, cx),
        },
        MarketplaceNavTab::Plugins => app_store_view::render_plugins_embedded_body(ws, cx),
        MarketplaceNavTab::MiniApps
        | MarketplaceNavTab::Books
        | MarketplaceNavTab::Games => app_store_view::render_app_store_embedded_body(ws, cx),
    };

    let wizard_open = ws.marketplace.wizard_modal.is_some();
    let error = if wizard_open {
        None
    } else {
        ws.marketplace.error_banner.clone()
    };
    let wizard_overlay =
        crate::views::content_hub::marketplace_wizard_modal::render_connector_wizard_modal(
            ws, pal, &lang, cx,
        );

    let right_pane = div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .bg(ob.bg_canvas())
        .flex()
        .flex_col()
        .overflow_hidden()
        .when_some(crumb_bar, |el, bar| el.child(bar))
        .child(
            div()
                .id("openbot-marketplace-body-scroll")
                .flex_1()
                .min_h(px(0.0))
                .min_w(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(
                    // Use a 1-column CSS Grid (`repeat(1, minmax(0, 1fr))`) for the centered
                    // `max_w(880px)` canvas so Taffy 0.9.0 always resolves a definite track width
                    // and never poisons `final_layout_entry` during preliminary MinContent passes
                    // (which previously shrunk `.w_full()` notice banners and caused wide text cards
                    // like GitHub Connector setup/info cards to overflow past the viewport edge).
                    div()
                        .w_full()
                        .max_w(px(OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH))
                        .mx_auto()
                        .px(px(28.0))
                        .py(px(28.0))
                        .grid()
                        .grid_cols(1)
                        .gap_y(px(16.0))
                        .when_some(error, |el, err| {
                            el.child(
                                div()
                                    .w_full()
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
                                            .id("mkt-dismiss-err")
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
                        .when_some(notice, |el, msg| {
                            el.child(
                                div()
                                    .w_full()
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
                                            .id("mkt-dismiss-notice")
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
                        .child(inner_body),
                ),
        );

    div()
        .id("openbot-marketplace-root")
        .relative()
        .size_full()
        .bg(ob.bg_canvas())
        .flex()
        .flex_row()
        .overflow_hidden()
        .child(left_sidebar)
        .child(right_pane)
        .when_some(wizard_overlay, |el, overlay| el.child(overlay))
        .into_any_element()
}
