//! Centered OpenBot 1:1 Connector & MCP OAuth Wizard Dialog overlay (`McpConnectShell` +
//! `GitHubConnectorPanel` Device Activation + `McpSignInDialog` + `McpKeyDialog` + `McpLocalDialog` +
//! Slack/Discord OAuth + Telegram deep-link + Vault CLI + X Assistant).

use std::collections::BTreeMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use openbot_runtime::platform::connector_driver::{
    build_slack_app_manifest_url, github_app_install_url,
};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::content_hub::apple_primitives::{
    openbot_primary_cta_btn, openbot_secondary_btn, parse_hex_color, render_editable_field_box,
};
use crate::views::content_hub::marketplace_state::{
    ConnectorOAuthPhase, ConnectorWizardModal, GitHubDevicePhase, McpOAuthPhase,
};
use crate::views::content_hub::{ContentHubEvent, ContentHubInputTarget, ContentHubWorkspace};

fn wizard_brand_icon(key: &str) -> Option<IconName> {
    match key {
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

fn wizard_monogram(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('A');
        let b = words[1].chars().next().unwrap_or('P');
        format!("{a}{b}").to_uppercase()
    } else {
        name.chars().take(2).collect::<String>().to_uppercase()
    }
}

/// Dual-logo connecting bridge matching OpenBot's `McpConnectShell` & `GitHubConnectorPanel`:
/// `[Fabushi Emblem]  • • • • • •  [Target App Icon]`
fn render_wizard_icon_bridge(
    target_key: &str,
    target_name: &str,
    target_hex: &str,
    is_connected: bool,
    pal: TdesktopThemePalette,
) -> Div {
    let ob = pal.openbot_palette();
    let target_bg = parse_hex_color(target_hex, 0x24292F);

    let left_tile = div()
        .w(px(48.0))
        .h(px(48.0))
        .rounded(px(12.0))
        .bg(ob.bg_control_active())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_center()
        .child(tg_icon_rgba(IconName::MarketplacePlug, 22.0, ob.text_primary()));

    let right_tile = {
        let base = div()
            .w(px(48.0))
            .h(px(48.0))
            .rounded(px(12.0))
            .bg(rgb(target_bg))
            .border_1()
            .border_color(rgba(0xFFFFFF22))
            .flex()
            .items_center()
            .justify_center();
        if let Some(ic) = wizard_brand_icon(target_key) {
            base.child(tg_icon_rgba(ic, 24.0, rgba(0xFFFFFFFF)))
        } else {
            base.text_size(px(16.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(wizard_monogram(target_name))
        }
    };

    let bridge = if is_connected {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(div().w(px(22.0)).h(px(1.5)).bg(ob.success()))
            .child(
                div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(rgba(0x31CF7626))
                    .border_1()
                    .border_color(ob.success())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon_rgba(IconName::SelectCheck, 12.0, ob.success())),
            )
            .child(div().w(px(22.0)).h(px(1.5)).bg(ob.success()))
    } else {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .children((0..6).map(|i| {
                let alpha = match i {
                    2 | 3 => ob.text_primary(),
                    1 | 4 => ob.text_muted(),
                    _ => ob.text_dim(),
                };
                div().w(px(4.0)).h(px(4.0)).rounded_full().bg(alpha)
            }))
    };

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(14.0))
        .child(left_tile)
        .child(bridge)
        .child(right_tile)
}

/// Exact OpenBot `(1) ─────── (2)` stepper shown in GitHub Device Activation (`image_4.png`).
fn render_wizard_stepper(active_step: u8, pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    let step1_done = active_step >= 2;

    let step1 = if step1_done {
        div()
            .w(px(22.0))
            .h(px(22.0))
            .rounded_full()
            .bg(ob.success())
            .flex()
            .items_center()
            .justify_center()
            .child(tg_icon_rgba(IconName::SelectCheck, 12.0, rgba(0xFFFFFFFF)))
    } else {
        div()
            .w(px(22.0))
            .h(px(22.0))
            .rounded_full()
            .bg(ob.text_primary())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ob.bg_canvas())
            .child("1")
    };

    let step2 = if active_step == 2 {
        div()
            .w(px(22.0))
            .h(px(22.0))
            .rounded_full()
            .bg(ob.text_primary())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ob.bg_canvas())
            .child("2")
    } else {
        div()
            .w(px(22.0))
            .h(px(22.0))
            .rounded_full()
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ob.text_muted())
            .child("2")
    };

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(step1)
        .child(
            div()
                .w(px(54.0))
                .h(px(1.5))
                .bg(if step1_done {
                    ob.success()
                } else {
                    ob.border_hairline()
                }),
        )
        .child(step2)
}

fn render_waiting_pill(text: String, pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(999.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(ob.accent_text()))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ob.text_secondary())
                        .child(text),
                ),
        )
}

fn render_inline_error(err: &str, pal: TdesktopThemePalette) -> Div {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(10.0))
        .bg(rgba(0xE539351E))
        .border_1()
        .border_color(rgba(0xE5393555))
        .text_size(px(12.0))
        .line_height(px(17.5))
        .text_color(ob.danger())
        .child(err.to_string())
}

/// Renders the centered OpenBot 1:1 connector wizard dialog when `ws.marketplace.wizard_modal` is active.
pub fn render_connector_wizard_modal(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Option<AnyElement> {
    let modal = ws.marketplace.wizard_modal.clone()?;
    let ob = pal.openbot_palette();
    let pri_field = ws.marketplace.wizard_primary.clone();
    let sec_field = ws.marketplace.wizard_secondary.clone();
    let cb_field = ws.marketplace.wizard_callback.clone();
    let pri_focused = ws.active_input == ContentHubInputTarget::MarketplaceWizardPrimary;
    let sec_focused = ws.active_input == ContentHubInputTarget::MarketplaceWizardSecondary;
    let cb_focused = ws.active_input == ContentHubInputTarget::MarketplaceWizardCallback;

    let body: Div = match modal {
        // ====================================================================
        // 1a. GitHub One-Click Browser OAuth 2.0 Web Application Flow Modal
        // ====================================================================
        ConnectorWizardModal::GitHubOAuth {
            phase,
            authorize_url,
            login,
            repo_count,
            error,
            show_pat_fallback,
        } => {
            let is_connected = phase == ConnectorOAuthPhase::Connected;
            let active_step = if is_connected { 2 } else { 1 };
            let app_slug = ws.marketplace.github_app_slug();
            let install_url = github_app_install_url(&app_slug);

            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(16.0))
                .child(render_wizard_icon_bridge(
                    "github",
                    "GitHub",
                    "#24292F",
                    is_connected,
                    pal,
                ))
                .child(render_wizard_stepper(active_step, pal));

            match phase {
                ConnectorOAuthPhase::Idle | ConnectorOAuthPhase::WaitingBrowser => {
                    let reopen = authorize_url.clone().unwrap_or_default();
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "在浏览器中授权 GitHub",
                                            "Authorize GitHub in browser",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "GitHub 授权页已在浏览器中打开，直接点击 Authorize 即可完成连接，无需填写验证码。",
                                            "GitHub opened in your browser. Click Authorize there to finish connecting — no verification code needed.",
                                        )),
                                ),
                        )
                        .child(render_waiting_pill(
                            tr_str(lang, "正在等待 GitHub 授权回调…", "Waiting for GitHub…")
                                .to_string(),
                            pal,
                        ))
                        .child(
                            div()
                                .w_full()
                                .pt(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-gh-oauth-switch-device-btn",
                                        tr_str(lang, "改用验证码", "Use device code"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(
                                                ContentHubEvent::MarketplaceStartGitHubDeviceFlow,
                                            );
                                        }),
                                    ),
                                )
                                .when(!reopen.is_empty(), |el| {
                                    el.child(
                                        openbot_primary_cta_btn(
                                            "mkt-gh-oauth-reopen-btn",
                                            tr_str(lang, "打开 GitHub ↗", "Open GitHub ↗"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |_this, _, _, cx| {
                                                cx.emit(
                                                    ContentHubEvent::MarketplaceOpenExternalUrl {
                                                        url: reopen.clone(),
                                                    },
                                                );
                                            }),
                                        ),
                                    )
                                }),
                        );
                }
                ConnectorOAuthPhase::Connected => {
                    let who = login.unwrap_or_else(|| "GitHub".to_string());
                    let sub = if repo_count > 0 {
                        if lang.starts_with("zh") {
                            format!("@{who} 已连接，当前已授权 {repo_count} 个仓库。你也可以继续前往 GitHub 调整仓库范围。")
                        } else {
                            format!("@{who} is connected with {repo_count} repositories. You can adjust access on GitHub anytime.")
                        }
                    } else if lang.starts_with("zh") {
                        format!("@{who} 已连接！点击下方「选择仓库」在 GitHub 上勾选希望助手访问的仓库。")
                    } else {
                        format!("@{who} is connected! Click \"Choose repositories\" below to pick repos for your agents.")
                    };
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "选择要授权的仓库",
                                            "Choose repositories",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(ob.text_muted())
                                        .child(sub),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .pt(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-gh-oauth-done-btn",
                                        tr_str(lang, "完成", "Done"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.marketplace.close_wizard_modal();
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_primary_cta_btn(
                                        "mkt-gh-oauth-step2-choose-repos-btn",
                                        tr_str(lang, "选择仓库 ↗", "Choose repositories ↗"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                url: install_url.clone(),
                                            });
                                            this.marketplace.close_wizard_modal();
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        );
                }
                ConnectorOAuthPhase::Error => {
                    col = col
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(
                                    lang,
                                    "GitHub 连接未完成",
                                    "GitHub sign-in didn't finish",
                                )),
                        )
                        .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-gh-oauth-err-device-btn",
                                        tr_str(lang, "改用验证码连接", "Use device code"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(
                                                ContentHubEvent::MarketplaceStartGitHubDeviceFlow,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_primary_cta_btn(
                                        "mkt-gh-oauth-retry-btn",
                                        tr_str(lang, "重试浏览器授权", "Try again"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceStartGitHubConnect);
                                        }),
                                    ),
                                ),
                        );
                }
            }

            if !is_connected {
                col = col.child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("mkt-gh-oauth-toggle-pat-fallback")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::GitHubOAuth {
                                            ref mut show_pat_fallback,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_pat_fallback = !*show_pat_fallback;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(if show_pat_fallback {
                                    tr_str(
                                        lang,
                                        "收起 Personal Access Token 选项 ▴",
                                        "Hide Personal Access Token ▴",
                                    )
                                } else {
                                    tr_str(
                                        lang,
                                        "或使用 Personal Access Token 连接 ▾",
                                        "Or connect with a Personal Access Token ▾",
                                    )
                                }),
                        )
                        .when(show_pat_fallback, |el| {
                            el.child(
                                render_editable_field_box(
                                    "mkt-gh-oauth-pat-fallback-input",
                                    &pri_field,
                                    "ghp_... / github_pat_...",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .when_some(
                                error.filter(|_| phase != ConnectorOAuthPhase::Error),
                                |e_el, e| e_el.child(render_inline_error(&e, pal)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        openbot_secondary_btn(
                                            "mkt-gh-oauth-pat-submit-btn",
                                            tr_str(lang, "验证 Token 并连接", "Verify token"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let tok = this
                                                    .marketplace
                                                    .wizard_primary
                                                    .text
                                                    .trim()
                                                    .to_string();
                                                if tok.is_empty() {
                                                    return;
                                                }
                                                cx.emit(
                                                    ContentHubEvent::MarketplaceConnectNative {
                                                        connector_id: "github".to_string(),
                                                        account_label: None,
                                                        credential: Some(tok),
                                                        metadata: BTreeMap::new(),
                                                    },
                                                );
                                            }),
                                        ),
                                    ),
                            )
                        }),
                );
            }
            col
        }

        // ====================================================================
        // 1b. GitHub Device Activation Modal (fallback when Web OAuth unset)
        // ====================================================================
        ConnectorWizardModal::GitHubDevice {
            phase,
            user_code,
            verification_uri,
            copied,
            login,
            repo_count,
            error,
            show_pat_fallback,
        } => {
            let is_connected = phase == GitHubDevicePhase::Connected;
            let active_step = if is_connected { 2 } else { 1 };
            let app_slug = ws.marketplace.github_app_slug();
            let install_url = github_app_install_url(&app_slug);

            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(16.0))
                .child(render_wizard_icon_bridge(
                    "github",
                    "GitHub",
                    "#24292F",
                    is_connected,
                    pal,
                ))
                .child(render_wizard_stepper(active_step, pal));

            match phase {
                GitHubDevicePhase::RequestingCode => {
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "正在准备 GitHub 连接", "Connecting to GitHub")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "正在向 GitHub 请求一次性设备验证码…",
                                            "Requesting a one-time device code from GitHub…",
                                        )),
                                ),
                        )
                        .child(render_waiting_pill(
                            tr_str(lang, "正在连接 GitHub…", "Contacting GitHub…").to_string(),
                            pal,
                        ));
                }
                GitHubDevicePhase::CodeReady => {
                    let clean_chars: Vec<char> = user_code
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect();
                    let left_half: Vec<char> = clean_chars.iter().take(4).copied().collect();
                    let right_half: Vec<char> = clean_chars.iter().skip(4).take(4).copied().collect();
                    let code_for_tile_copy = user_code.clone();
                    let code_for_btn_copy = user_code.clone();
                    let uri_open = verification_uri.clone();
                    let copy_toast = tr_str(lang, "已复制 GitHub 验证码", "GitHub code copied").to_string();
                    let copy_toast_2 = copy_toast.clone();

                    let render_tile = |ch: char| {
                        div()
                            .w(px(38.0))
                            .h(px(46.0))
                            .rounded(px(9.0))
                            .bg(ob.bg_canvas())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(ch.to_string())
                    };

                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "在 GitHub 上输入该验证码",
                                            "Enter this code on GitHub",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "GitHub 已在浏览器中打开，在那里输入验证码即可完成连接。",
                                            "GitHub opened in your browser. Enter the code there to finish connecting.",
                                        )),
                                ),
                        )
                        // 8 individual character boxes (`A729 - 1F33`)
                        .child(
                            div()
                                .id("mkt-gh-device-code-boxes")
                                .cursor_pointer()
                                .my(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceCopyText {
                                            text: code_for_tile_copy.clone(),
                                            label: copy_toast.clone(),
                                        });
                                    }),
                                )
                                .children(left_half.into_iter().map(render_tile))
                                .child(
                                    div()
                                        .px(px(4.0))
                                        .text_size(px(18.0))
                                        .text_color(ob.text_muted())
                                        .child("—"),
                                )
                                .children(right_half.into_iter().map(render_tile)),
                        )
                        .child(render_waiting_pill(
                            tr_str(lang, "正在等待 GitHub…", "Waiting for GitHub…").to_string(),
                            pal,
                        ))
                        .child(
                            div()
                                .w_full()
                                .pt(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-gh-copy-code-btn",
                                        if copied {
                                            tr_str(lang, "✓ 已复制验证码", "✓ Code copied")
                                        } else {
                                            tr_str(lang, "复制验证码", "Copy code")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceCopyText {
                                                text: code_for_btn_copy.clone(),
                                                label: copy_toast_2.clone(),
                                            });
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_primary_cta_btn(
                                        "mkt-gh-open-browser-btn",
                                        tr_str(lang, "打开 GitHub ↗", "Open GitHub ↗"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                url: uri_open.clone(),
                                            });
                                        }),
                                    ),
                                ),
                        );
                }
                GitHubDevicePhase::Connected => {
                    let who = login.unwrap_or_else(|| "GitHub".to_string());
                    let sub = if repo_count > 0 {
                        if lang.starts_with("zh") {
                            format!("@{who} 已连接，当前已授权 {repo_count} 个仓库。你也可以继续前往 GitHub 调整仓库范围。")
                        } else {
                            format!("@{who} is connected with {repo_count} repositories. You can adjust access on GitHub anytime.")
                        }
                    } else if lang.starts_with("zh") {
                        format!("@{who} 已连接！点击下方「选择仓库」在 GitHub 上勾选希望助手访问的仓库。")
                    } else {
                        format!("@{who} is connected! Click \"Choose repositories\" below to pick repos for your agents.")
                    };
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "选择要授权的仓库",
                                            "Choose repositories",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(ob.text_muted())
                                        .child(sub),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .pt(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(10.0))
                                .child(
                                    openbot_secondary_btn(
                                        "mkt-gh-done-btn",
                                        tr_str(lang, "完成", "Done"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.marketplace.close_wizard_modal();
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_primary_cta_btn(
                                        "mkt-gh-step2-choose-repos-btn",
                                        tr_str(lang, "选择仓库 ↗", "Choose repositories ↗"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                url: install_url.clone(),
                                            });
                                            this.marketplace.close_wizard_modal();
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        );
                }
                GitHubDevicePhase::Error => {
                    col = col
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "GitHub 连接未完成", "GitHub sign-in didn't finish")),
                        )
                        .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-gh-retry-device-btn",
                                tr_str(lang, "重新获取验证码", "Try again"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceStartGitHubDeviceFlow);
                                }),
                            ),
                        );
                }
            }

            // Collapsible Personal Access Token fallback (hidden by default so UI matches OpenBot!)
            if !is_connected {
                col = col.child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("mkt-gh-toggle-pat-fallback")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::GitHubDevice {
                                            ref mut show_pat_fallback,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_pat_fallback = !*show_pat_fallback;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(if show_pat_fallback {
                                    tr_str(lang, "收起 Personal Access Token 选项 ▴", "Hide Personal Access Token ▴")
                                } else {
                                    tr_str(lang, "或使用 Personal Access Token 连接 ▾", "Or connect with a Personal Access Token ▾")
                                }),
                        )
                        .when(show_pat_fallback, |el| {
                            el.child(
                                render_editable_field_box(
                                    "mkt-gh-pat-fallback-input",
                                    &pri_field,
                                    "ghp_... / github_pat_...",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .when_some(error.filter(|_| phase != GitHubDevicePhase::Error), |e_el, e| {
                                e_el.child(render_inline_error(&e, pal))
                            })
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        openbot_secondary_btn(
                                            "mkt-gh-pat-submit-btn",
                                            tr_str(lang, "验证 Token 并连接", "Verify token"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                                if tok.is_empty() {
                                                    return;
                                                }
                                                cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                    connector_id: "github".to_string(),
                                                    account_label: None,
                                                    credential: Some(tok),
                                                    metadata: BTreeMap::new(),
                                                });
                                            }),
                                        ),
                                    ),
                            )
                        }),
                );
            }
            col
        }

        // ====================================================================
        // 2. MCP OAuth 2.1 Browser Sign-In Modal (`McpSignInDialog.tsx` 1:1!)
        // ====================================================================
        ConnectorWizardModal::McpOAuthSignIn {
            app_id: _,
            slug,
            name,
            brand_hex,
            phase,
            authorize_url,
            copied_link,
            show_paste_callback,
            show_token_fallback,
            tool_count,
            error,
        } => {
            let is_connected = phase == McpOAuthPhase::Connected;
            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(15.0))
                .child(render_wizard_icon_bridge(
                    &slug,
                    &name,
                    &brand_hex,
                    is_connected,
                    pal,
                ));

            match phase {
                McpOAuthPhase::Discovering => {
                    col = col
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("正在连接 {name}")
                                } else {
                                    format!("Connecting to {name}")
                                }),
                        )
                        .child(render_waiting_pill(
                            tr_str(
                                lang,
                                "正在发现 OAuth 2.1 授权端点并启动本地回调…",
                                "Discovering OAuth 2.1 endpoints and starting callback…",
                            )
                            .to_string(),
                            pal,
                        ));
                }
                McpOAuthPhase::WaitingBrowser => {
                    let auth_copy = authorize_url.clone().unwrap_or_default();
                    let auth_open = authorize_url.clone().unwrap_or_default();
                    let copy_lbl = tr_str(lang, "已复制登录链接", "Sign-in link copied").to_string();
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(17.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(if lang.starts_with("zh") {
                                            format!("在浏览器中登录 {name}")
                                        } else {
                                            format!("Sign in with {name}")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "浏览器已打开授权页，点击同意授权后将自动跳回并完成连接。",
                                            "Your browser opened the sign-in page. Approve access to finish connecting automatically.",
                                        )),
                                ),
                        )
                        .child(render_waiting_pill(
                            if lang.starts_with("zh") {
                                format!("正在等待 {name} 授权回调…")
                            } else {
                                format!("Waiting for {name}…")
                            },
                            pal,
                        ))
                        .when(!auth_open.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(10.0))
                                    .child(
                                        openbot_secondary_btn(
                                            "mkt-mcp-copy-auth-link",
                                            if copied_link {
                                                tr_str(lang, "✓ 已复制链接", "✓ Link copied")
                                            } else {
                                                tr_str(lang, "复制登录链接", "Copy sign-in link")
                                            },
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |_this, _, _, cx| {
                                                cx.emit(ContentHubEvent::MarketplaceCopyText {
                                                    text: auth_copy.clone(),
                                                    label: copy_lbl.clone(),
                                                });
                                            }),
                                        ),
                                    )
                                    .child(
                                        openbot_primary_cta_btn(
                                            "mkt-mcp-reopen-browser",
                                            tr_str(lang, "重新打开浏览器 ↗", "Open browser ↗"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |_this, _, _, cx| {
                                                cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                    url: auth_open.clone(),
                                                });
                                            }),
                                        ),
                                    ),
                            )
                        });
                }
                McpOAuthPhase::VerifyingTools => {
                    col = col
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "授权成功，正在加载工具", "Authorized — loading tools")),
                        )
                        .child(render_waiting_pill(
                            if lang.starts_with("zh") {
                                format!("正在向 {name} 探测实时 MCP 工具列表…")
                            } else {
                                format!("Discovering live MCP tools from {name}…")
                            },
                            pal,
                        ));
                }
                McpOAuthPhase::Connected => {
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(if lang.starts_with("zh") {
                                            format!("{name} 已连接")
                                        } else {
                                            format!("{name} connected")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(if lang.starts_with("zh") {
                                            format!("已发现 {tool_count} 个实时工具并同步到你的助手。")
                                        } else {
                                            format!("Discovered {tool_count} live tools for your agents.")
                                        }),
                                ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-mcp-oauth-done-btn",
                                tr_str(lang, "完成", "Done"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.close_wizard_modal();
                                    cx.notify();
                                }),
                            ),
                        );
                }
                McpOAuthPhase::Error => {
                    let slug_retry = slug.clone();
                    col = col
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("{name} 授权未能完成")
                                } else {
                                    format!("Couldn't connect {name}")
                                }),
                        )
                        .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-mcp-oauth-retry-btn",
                                tr_str(lang, "重试浏览器登录", "Retry browser sign-in"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceStartOAuth {
                                        slug: slug_retry.clone(),
                                        override_url: None,
                                    });
                                }),
                            ),
                        );
                }
            }

            // Collapsible manual callback paste + Bearer token fallback
            if !is_connected {
                let slug_tok = slug.clone();
                col = col.child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .when(phase == McpOAuthPhase::WaitingBrowser, |el| {
                            el.child(
                                div()
                                    .id("mkt-mcp-toggle-paste-cb")
                                    .cursor_pointer()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                                ref mut show_paste_callback,
                                                ..
                                            }) = this.marketplace.wizard_modal
                                            {
                                                *show_paste_callback = !*show_paste_callback;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(
                                        lang,
                                        "浏览器未自动跳回？粘贴回调链接 ▾",
                                        "Browser didn't redirect back? Paste callback URL ▾",
                                    )),
                            )
                            .when(show_paste_callback, |p_el| {
                                p_el.child(
                                    render_editable_field_box(
                                        "mkt-mcp-cb-url-input",
                                        &cb_field,
                                        "http://127.0.0.1:28417/mcp-auth?code=...&state=...",
                                        cb_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardCallback,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    div().flex().justify_end().child(
                                        openbot_secondary_btn(
                                            "mkt-mcp-cb-submit-btn",
                                            tr_str(lang, "提交回调完成登录", "Complete sign-in"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let u = this.marketplace.wizard_callback.text.trim().to_string();
                                                if !u.is_empty() {
                                                    cx.emit(ContentHubEvent::MarketplaceSubmitOAuthCallbackUrl {
                                                        url: u,
                                                    });
                                                }
                                            }),
                                        ),
                                    ),
                                )
                            })
                        })
                        .child(
                            div()
                                .id("mkt-mcp-toggle-token-fallback")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                            ref mut show_token_fallback,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_token_fallback = !*show_token_fallback;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "或手动粘贴 Bearer Token ▾",
                                    "Or paste a Bearer token ▾",
                                )),
                        )
                        .when(show_token_fallback, |t_el| {
                            t_el.child(
                                render_editable_field_box(
                                    "mkt-mcp-token-fallback-input",
                                    &pri_field,
                                    tr_str(lang, "输入 Bearer / Access Token…", "Paste Bearer / Access Token…"),
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    openbot_secondary_btn(
                                        "mkt-mcp-token-submit-btn",
                                        tr_str(lang, "验证 Token 并连接", "Connect with token"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                            if tok.is_empty() {
                                                return;
                                            }
                                            let mut vals = BTreeMap::new();
                                            vals.insert("oauth_token".to_string(), tok);
                                            cx.emit(ContentHubEvent::MarketplaceConnectPlugin {
                                                slug: slug_tok.clone(),
                                                auth_values: vals,
                                                override_url: None,
                                            });
                                        }),
                                    ),
                                ),
                            )
                        }),
                );
            }
            col
        }

        // ====================================================================
        // 3. MCP API Key Setup Modal (`McpKeyDialog.tsx` 1:1!)
        // ====================================================================
        ConnectorWizardModal::McpKeySetup {
            app_id: _,
            slug,
            name,
            brand_hex,
            field1_id,
            field1_label,
            field1_placeholder,
            field1_hint,
            field2_id,
            field2_label,
            field2_placeholder,
            docs_url,
            docs_label,
            busy,
            error,
        } => {
            let docs_text = docs_label
                .unwrap_or_else(|| tr_str(lang, "获取密钥", "Get a key").to_string());
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(&slug, &name, &brand_hex, false, pal))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("连接 {name}")
                                } else {
                                    format!("Connect {name}")
                                }),
                        )
                        .when_some(docs_url, |el, u| {
                            el.child(
                                div()
                                    .id("mkt-wizard-key-docs-link")
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .text_color(ob.accent_text())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                                url: u.clone(),
                                            });
                                        }),
                                    )
                                    .child(format!("{docs_text} ↗")),
                            )
                        }),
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
                                .child(field1_label),
                        )
                        .child(
                            render_editable_field_box(
                                "mkt-wizard-key-f1",
                                &pri_field,
                                &field1_placeholder,
                                pri_focused,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::MarketplaceWizardPrimary,
                                        cx,
                                    );
                                }),
                            ),
                        )
                        .when_some(field1_hint, |el, h| {
                            el.child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(h))
                        }),
                )
                .when_some(field2_label, |el, lbl2| {
                    let ph2 = field2_placeholder.unwrap_or_default();
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(lbl2),
                            )
                            .child(
                                render_editable_field_box(
                                    "mkt-wizard-key-f2",
                                    &sec_field,
                                    &ph2,
                                    sec_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardSecondary,
                                            cx,
                                        );
                                    }),
                                ),
                            ),
                    )
                })
                .when_some(error, |el, e| el.child(render_inline_error(&e, pal)))
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            openbot_secondary_btn(
                                "mkt-wizard-key-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceCancelConnectorWizard);
                                }),
                            ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-wizard-key-submit",
                                if busy {
                                    tr_str(lang, "验证中…", "Connecting…")
                                } else {
                                    tr_str(lang, "连接", "Connect")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(ConnectorWizardModal::McpKeySetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    }) = this.marketplace.wizard_modal
                                    {
                                        *busy = true;
                                        *error = None;
                                    }
                                    let mut vals = BTreeMap::new();
                                    vals.insert(
                                        field1_id.clone(),
                                        this.marketplace.wizard_primary.text.trim().to_string(),
                                    );
                                    if let Some(ref f2) = field2_id {
                                        vals.insert(
                                            f2.clone(),
                                            this.marketplace.wizard_secondary.text.trim().to_string(),
                                        );
                                    }
                                    cx.emit(ContentHubEvent::MarketplaceConnectPlugin {
                                        slug: slug.clone(),
                                        auth_values: vals,
                                        override_url: None,
                                    });
                                    cx.notify();
                                }),
                            ),
                        ),
                )
        }

        // ====================================================================
        // 4. MCP Local Setup Modal (`McpLocalDialog.tsx` 1:1 — e.g. Figma)
        // ====================================================================
        ConnectorWizardModal::McpLocalSetup {
            app_id: _,
            slug,
            name,
            brand_hex,
            steps,
            note,
            default_url,
            busy,
            error,
        } => {
            let mut steps_col = div().w_full().flex().flex_col().gap(px(6.0));
            for (i, st) in steps.iter().enumerate() {
                steps_col = steps_col.child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(ob.text_secondary())
                        .child(format!("{}. {st}", i + 1)),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(&slug, &name, &brand_hex, false, pal))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("连接本地 {name}")
                                } else {
                                    format!("Connect local {name}")
                                }),
                        ),
                )
                .when(!steps.is_empty(), |el| el.child(steps_col))
                .when_some(note, |el, n| {
                    el.child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(n))
                })
                .child(
                    render_editable_field_box(
                        "mkt-wizard-local-url",
                        &pri_field,
                        &default_url,
                        pri_focused,
                        false,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.focus_input(ContentHubInputTarget::MarketplaceWizardPrimary, cx);
                        }),
                    ),
                )
                .when(busy, |el| {
                    el.child(render_waiting_pill(
                        tr_str(lang, "正在探测本地 MCP 服务…", "Connecting to local MCP server…")
                            .to_string(),
                        pal,
                    ))
                })
                .when_some(error, |el, e| el.child(render_inline_error(&e, pal)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            openbot_secondary_btn(
                                "mkt-wizard-local-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceCancelConnectorWizard);
                                }),
                            ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-wizard-local-retry",
                                if busy {
                                    tr_str(lang, "连接中…", "Connecting…")
                                } else {
                                    tr_str(lang, "重试连接", "Connect")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(ConnectorWizardModal::McpLocalSetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    }) = this.marketplace.wizard_modal
                                    {
                                        *busy = true;
                                        *error = None;
                                    }
                                    let u = this.marketplace.wizard_primary.text.trim().to_string();
                                    cx.emit(ContentHubEvent::MarketplaceConnectPlugin {
                                        slug: slug.clone(),
                                        auth_values: BTreeMap::new(),
                                        override_url: (!u.is_empty()).then_some(u),
                                    });
                                    cx.notify();
                                }),
                            ),
                        ),
                )
        }

        // ====================================================================
        // 5. Slack Browser OAuth Modal (1-click Redirect + Manifest + Token fallback)
        // ====================================================================
        ConnectorWizardModal::SlackOAuth {
            phase,
            server_oauth_ready,
            authorize_url,
            show_custom_oauth,
            show_token_fallback,
            workspace_name,
            error,
        } => {
            let is_connected = phase == ConnectorOAuthPhase::Connected;
            let cb_url = ws
                .marketplace
                .oauth_config
                .as_ref()
                .map(|c| format!("{}/api/v1/marketplace/oauth/slack/callback", c.public_base_url));
            let manifest_url = build_slack_app_manifest_url(cb_url.as_deref());

            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(
                    "slack",
                    "Slack",
                    "#4A154B",
                    is_connected,
                    pal,
                ));

            match phase {
                ConnectorOAuthPhase::WaitingBrowser => {
                    let reopen = authorize_url.clone().unwrap_or_default();
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(17.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "在浏览器中授权 Slack", "Authorize Slack in browser")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "请在刚打开的 Slack 页面选择工作区并点击允许，完成后会自动返回连接状态。",
                                            "Select your workspace and click Allow in Slack to finish connecting.",
                                        )),
                                ),
                        )
                        .child(render_waiting_pill(
                            tr_str(lang, "正在等待 Slack 授权回调…", "Waiting for Slack…").to_string(),
                            pal,
                        ))
                        .when(!reopen.is_empty(), |el| {
                            el.child(
                                openbot_primary_cta_btn(
                                    "mkt-slack-reopen-oauth",
                                    tr_str(lang, "重新打开 Slack ↗", "Open Slack ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: reopen.clone(),
                                        });
                                    }),
                                ),
                            )
                        });
                }
                ConnectorOAuthPhase::Connected => {
                    let ws_name = workspace_name.unwrap_or_else(|| "Slack".to_string());
                    col = col
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("Slack 工作区「{ws_name}」已连接")
                                } else {
                                    format!("Connected to {ws_name}")
                                }),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-slack-done-btn",
                                tr_str(lang, "完成", "Done"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.close_wizard_modal();
                                    cx.notify();
                                }),
                            ),
                        );
                }
                ConnectorOAuthPhase::Idle | ConnectorOAuthPhase::Error => {
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(17.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "连接 Slack 工作区", "Connect Slack")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(ob.text_muted())
                                        .child(if server_oauth_ready {
                                            tr_str(
                                                lang,
                                                "点击下方按钮跳转 Slack 官方页面登录并授权你的工作区。",
                                                "Continue to Slack to sign in and authorize your workspace.",
                                            )
                                        } else {
                                            tr_str(
                                                lang,
                                                "点击下方一键跳转 Slack 官方页面，自动预填全部 15 项 Fabushi 助手权限创建应用并授权工作区。",
                                                "Launch Slack's official App Manifest page pre-filled with all 15 Fabushi scopes to authorize your workspace.",
                                            )
                                        }),
                                ),
                        )
                        .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                        .child(if server_oauth_ready {
                            openbot_primary_cta_btn(
                                "mkt-slack-start-oauth-btn",
                                tr_str(lang, "前往 Slack 授权登录 ↗", "Continue to Slack ↗"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                                        connector_id: "slack".to_string(),
                                        place: None,
                                        custom_client_id: None,
                                        custom_client_secret: None,
                                    });
                                }),
                            )
                        } else {
                            openbot_primary_cta_btn(
                                "mkt-slack-manifest-btn",
                                tr_str(
                                    lang,
                                    "在 Slack 一键创建并安装应用 ↗",
                                    "Create & Install in Slack ↗",
                                ),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                        url: manifest_url.clone(),
                                    });
                                    if let Some(ConnectorWizardModal::SlackOAuth {
                                        ref mut show_token_fallback,
                                        ..
                                    }) = this.marketplace.wizard_modal
                                    {
                                        *show_token_fallback = true;
                                    }
                                    cx.notify();
                                }),
                            )
                        });
                }
            }

            if !is_connected {
                col = col.child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .when(!server_oauth_ready, |el| {
                            el.child(
                                div()
                                    .id("mkt-slack-toggle-custom-oauth")
                                    .cursor_pointer()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(ConnectorWizardModal::SlackOAuth {
                                                ref mut show_custom_oauth,
                                                ref mut show_token_fallback,
                                                ..
                                            }) = this.marketplace.wizard_modal
                                            {
                                                *show_custom_oauth = !*show_custom_oauth;
                                                if *show_custom_oauth {
                                                    *show_token_fallback = false;
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(
                                        lang,
                                        "填写自定义 Slack Client ID / Secret 发起浏览器 OAuth ▾",
                                        "Use custom Slack Client ID & Secret for browser OAuth ▾",
                                    )),
                            )
                            .when(show_custom_oauth, |c_el| {
                                c_el.child(
                                    render_editable_field_box(
                                        "mkt-slack-cid-input",
                                        &pri_field,
                                        "Slack Client ID",
                                        pri_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardPrimary,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    render_editable_field_box(
                                        "mkt-slack-csec-input",
                                        &sec_field,
                                        "Slack Client Secret",
                                        sec_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardSecondary,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    div().flex().justify_end().child(
                                        openbot_primary_cta_btn(
                                            "mkt-slack-custom-oauth-go",
                                            tr_str(lang, "跳转 Slack 授权 ↗", "Authorize with Slack ↗"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let cid = this.marketplace.wizard_primary.text.trim().to_string();
                                                let csec = this.marketplace.wizard_secondary.text.trim().to_string();
                                                if cid.is_empty() || csec.is_empty() {
                                                    return;
                                                }
                                                cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                                                    connector_id: "slack".to_string(),
                                                    place: None,
                                                    custom_client_id: Some(cid),
                                                    custom_client_secret: Some(csec),
                                                });
                                            }),
                                        ),
                                    ),
                                )
                            })
                        })
                        .child(
                            div()
                                .id("mkt-slack-toggle-token")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::SlackOAuth {
                                            ref mut show_token_fallback,
                                            ref mut show_custom_oauth,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_token_fallback = !*show_token_fallback;
                                            if *show_token_fallback {
                                                *show_custom_oauth = false;
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "已有安装后的 Bot Token (xoxb-...)？直接粘贴验证 ▾",
                                    "Already have a Bot Token (xoxb-...)? Paste to connect ▾",
                                )),
                        )
                        .when(show_token_fallback, |t_el| {
                            t_el.child(
                                render_editable_field_box(
                                    "mkt-slack-xoxb-input",
                                    &pri_field,
                                    "xoxb-...",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    openbot_secondary_btn(
                                        "mkt-slack-xoxb-submit",
                                        tr_str(lang, "验证并连接", "Verify & Connect"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                            if tok.is_empty() {
                                                return;
                                            }
                                            cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                connector_id: "slack".to_string(),
                                                account_label: None,
                                                credential: Some(tok),
                                                metadata: BTreeMap::new(),
                                            });
                                        }),
                                    ),
                                ),
                            )
                        }),
                );
            }
            col
        }

        // ====================================================================
        // 6. Discord Browser OAuth Modal
        // ====================================================================
        ConnectorWizardModal::DiscordOAuth {
            phase,
            server_oauth_ready,
            authorize_url,
            show_custom_oauth,
            show_token_fallback,
            guild_name,
            error,
        } => {
            let is_connected = phase == ConnectorOAuthPhase::Connected;
            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(
                    "discord",
                    "Discord",
                    "#5865F2",
                    is_connected,
                    pal,
                ));

            match phase {
                ConnectorOAuthPhase::WaitingBrowser => {
                    let reopen = authorize_url.clone().unwrap_or_default();
                    col = col
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "在浏览器中授权 Discord", "Authorize Discord in browser")),
                        )
                        .child(render_waiting_pill(
                            tr_str(lang, "正在等待 Discord 授权回调…", "Waiting for Discord…").to_string(),
                            pal,
                        ))
                        .when(!reopen.is_empty(), |el| {
                            el.child(
                                openbot_primary_cta_btn(
                                    "mkt-discord-reopen",
                                    tr_str(lang, "重新打开 Discord ↗", "Open Discord ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: reopen.clone(),
                                        });
                                    }),
                                ),
                            )
                        });
                }
                ConnectorOAuthPhase::Connected => {
                    let gname = guild_name.unwrap_or_else(|| "Discord".to_string());
                    col = col
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if lang.starts_with("zh") {
                                    format!("Discord「{gname}」已连接")
                                } else {
                                    format!("Connected to {gname}")
                                }),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-discord-done",
                                tr_str(lang, "完成", "Done"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.marketplace.close_wizard_modal();
                                    cx.notify();
                                }),
                            ),
                        );
                }
                ConnectorOAuthPhase::Idle | ConnectorOAuthPhase::Error => {
                    col = col
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(17.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "连接 Discord 服务器", "Connect Discord")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_muted())
                                        .child(if server_oauth_ready {
                                            tr_str(
                                                lang,
                                                "跳转 Discord 官方页面选择要安装助手的服务器。",
                                                "Continue to Discord to pick the server to add the bot to.",
                                            )
                                        } else {
                                            tr_str(
                                                lang,
                                                "前往 Discord Developer Portal 创建机器人，然后通过 OAuth 或 Bot Token 完成绑定。",
                                                "Open Discord Developer Portal to create a bot, then authorize via OAuth or Bot Token.",
                                            )
                                        }),
                                ),
                        )
                        .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                        .child(if server_oauth_ready {
                            openbot_primary_cta_btn(
                                "mkt-discord-start-oauth",
                                tr_str(lang, "前往 Discord 授权 ↗", "Continue to Discord ↗"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                                        connector_id: "discord".to_string(),
                                        place: None,
                                        custom_client_id: None,
                                        custom_client_secret: None,
                                    });
                                }),
                            )
                        } else {
                            openbot_primary_cta_btn(
                                "mkt-discord-dev-portal",
                                tr_str(lang, "打开 Discord Developer Portal ↗", "Open Discord Portal ↗"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                        url: "https://discord.com/developers/applications".to_string(),
                                    });
                                    if let Some(ConnectorWizardModal::DiscordOAuth {
                                        ref mut show_token_fallback,
                                        ..
                                    }) = this.marketplace.wizard_modal
                                    {
                                        *show_token_fallback = true;
                                    }
                                    cx.notify();
                                }),
                            )
                        });
                }
            }

            if !is_connected {
                col = col.child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .when(!server_oauth_ready, |el| {
                            el.child(
                                div()
                                    .id("mkt-discord-toggle-custom-oauth")
                                    .cursor_pointer()
                                    .w_full()
                                    .flex()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(ConnectorWizardModal::DiscordOAuth {
                                                ref mut show_custom_oauth,
                                                ref mut show_token_fallback,
                                                ..
                                            }) = this.marketplace.wizard_modal
                                            {
                                                *show_custom_oauth = !*show_custom_oauth;
                                                if *show_custom_oauth {
                                                    *show_token_fallback = false;
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(
                                        lang,
                                        "填写 Discord Client ID / Secret 发起浏览器 OAuth ▾",
                                        "Use Discord Client ID & Secret for browser OAuth ▾",
                                    )),
                            )
                            .when(show_custom_oauth, |c_el| {
                                c_el.child(
                                    render_editable_field_box(
                                        "mkt-discord-cid",
                                        &pri_field,
                                        "Discord Client ID",
                                        pri_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardPrimary,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    render_editable_field_box(
                                        "mkt-discord-csec",
                                        &sec_field,
                                        "Discord Client Secret",
                                        sec_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardSecondary,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    div().flex().justify_end().child(
                                        openbot_primary_cta_btn(
                                            "mkt-discord-custom-go",
                                            tr_str(lang, "跳转 Discord 授权 ↗", "Authorize Discord ↗"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let cid = this.marketplace.wizard_primary.text.trim().to_string();
                                                let csec = this.marketplace.wizard_secondary.text.trim().to_string();
                                                if cid.is_empty() || csec.is_empty() {
                                                    return;
                                                }
                                                cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                                                    connector_id: "discord".to_string(),
                                                    place: None,
                                                    custom_client_id: Some(cid),
                                                    custom_client_secret: Some(csec),
                                                });
                                            }),
                                        ),
                                    ),
                                )
                            })
                        })
                        .child(
                            div()
                                .id("mkt-discord-toggle-token")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::DiscordOAuth {
                                            ref mut show_token_fallback,
                                            ref mut show_custom_oauth,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_token_fallback = !*show_token_fallback;
                                            if *show_token_fallback {
                                                *show_custom_oauth = false;
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "已有 Discord Bot Token？直接粘贴验证 ▾",
                                    "Already have a Discord Bot Token? Paste to connect ▾",
                                )),
                        )
                        .when(show_token_fallback, |t_el| {
                            t_el.child(
                                render_editable_field_box(
                                    "mkt-discord-token-input",
                                    &pri_field,
                                    "MT...",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    openbot_secondary_btn(
                                        "mkt-discord-token-submit",
                                        tr_str(lang, "验证并连接", "Verify & Connect"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                            if tok.is_empty() {
                                                return;
                                            }
                                            cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                connector_id: "discord".to_string(),
                                                account_label: None,
                                                credential: Some(tok),
                                                metadata: BTreeMap::new(),
                                            });
                                        }),
                                    ),
                                ),
                            )
                        }),
                );
            }
            col
        }

        // ====================================================================
        // 7. Telegram Deep-Link & BotFather Modal
        // ====================================================================
        ConnectorWizardModal::TelegramLink {
            phase,
            hosted_bot_username,
            link_url,
            place_group,
            show_botfather_token,
            bot_label,
            error,
        } => {
            let is_connected = phase == ConnectorOAuthPhase::Connected;
            let has_hosted = hosted_bot_username.is_some();
            let mut col = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(
                    "telegram",
                    "Telegram",
                    "#26A5E4",
                    is_connected,
                    pal,
                ));

            if is_connected {
                let lbl = bot_label.unwrap_or_else(|| "Telegram".to_string());
                col = col
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(if lang.starts_with("zh") {
                                format!("Telegram ({lbl}) 已连接")
                            } else {
                                format!("Telegram ({lbl}) connected")
                            }),
                    )
                    .child(
                        openbot_primary_cta_btn(
                            "mkt-tg-done",
                            tr_str(lang, "完成", "Done"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.marketplace.close_wizard_modal();
                                cx.notify();
                            }),
                        ),
                    );
            } else {
                col = col
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(17.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "连接 Telegram", "Connect Telegram")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(ob.text_muted())
                                    .child(if let Some(ref bot) = hosted_bot_username {
                                        if lang.starts_with("zh") {
                                            format!("在 Telegram 中打开 @{bot} 并点击 Start 即可自动完成配对。")
                                        } else {
                                            format!("Open @{bot} in Telegram and tap Start to link automatically.")
                                        }
                                    } else {
                                        tr_str(
                                            lang,
                                            "前往 @BotFather 获取机器人 Token，验证后即可让助手在 Telegram 收发消息。",
                                            "Get a bot token from @BotFather and paste it below to connect.",
                                        )
                                        .to_string()
                                    }),
                            ),
                    )
                    .when(has_hosted && phase == ConnectorOAuthPhase::WaitingBrowser, |el| {
                        let reopen = link_url.clone().unwrap_or_default();
                        el.child(render_waiting_pill(
                            tr_str(lang, "正在等待 Telegram 中点击 Start…", "Waiting for Telegram Start…")
                                .to_string(),
                            pal,
                        ))
                        .when(!reopen.is_empty(), |r_el| {
                            r_el.child(
                                openbot_primary_cta_btn(
                                    "mkt-tg-reopen-deep-link",
                                    tr_str(lang, "在 Telegram 中打开 ↗", "Open in Telegram ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: reopen.clone(),
                                        });
                                    }),
                                ),
                            )
                        })
                    })
                    .when(has_hosted && phase != ConnectorOAuthPhase::WaitingBrowser, |el| {
                        let place = if place_group { "group" } else { "private" };
                        el.child(
                            openbot_primary_cta_btn(
                                "mkt-tg-start-deep-link",
                                tr_str(lang, "打开 Telegram 一键配对 ↗", "Pair in Telegram ↗"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceStartConnectorOAuth {
                                        connector_id: "telegram".to_string(),
                                        place: Some(place.to_string()),
                                        custom_client_id: None,
                                        custom_client_secret: None,
                                    });
                                }),
                            ),
                        )
                    })
                    .when(!has_hosted, |el| {
                        el.child(
                            openbot_secondary_btn(
                                "mkt-tg-open-botfather",
                                tr_str(lang, "打开 @BotFather 创建机器人 ↗", "Open @BotFather ↗"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                        url: "https://connect.ombhrum.com/BotFather".to_string(),
                                    });
                                }),
                            ),
                        )
                    })
                    .when_some(error.clone(), |el, e| el.child(render_inline_error(&e, pal)))
                    .when(show_botfather_token || !has_hosted, |el| {
                        el.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    render_editable_field_box(
                                        "mkt-tg-botfather-input",
                                        &pri_field,
                                        "123456:ABC-DEF...",
                                        pri_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::MarketplaceWizardPrimary,
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    div().flex().justify_end().child(
                                        openbot_primary_cta_btn(
                                            "mkt-tg-botfather-submit",
                                            tr_str(lang, "验证并连接", "Verify & Connect"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                                if tok.is_empty() {
                                                    return;
                                                }
                                                cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                    connector_id: "telegram".to_string(),
                                                    account_label: None,
                                                    credential: Some(tok),
                                                    metadata: BTreeMap::new(),
                                                });
                                            }),
                                        ),
                                    ),
                                ),
                        )
                    });
            }
            col
        }

        // ====================================================================
        // 8. WhatsApp Guided Modal
        // ====================================================================
        ConnectorWizardModal::WhatsAppLink { busy, error } => {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(
                    "whatsapp",
                    "WhatsApp",
                    "#25D366",
                    false,
                    pal,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "连接 WhatsApp", "Connect WhatsApp")),
                        )
                        .child(
                            div()
                                .id("mkt-wa-meta-portal")
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: "https://developers.facebook.com/apps/".to_string(),
                                        });
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "打开 Meta WhatsApp Cloud API 控制台 ↗",
                                    "Open Meta WhatsApp Cloud API Console ↗",
                                )),
                        ),
                )
                .child(
                    render_editable_field_box(
                        "mkt-wa-phone-id",
                        &pri_field,
                        "Phone Number ID (e.g. 109876543210123)",
                        pri_focused,
                        false,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.focus_input(ContentHubInputTarget::MarketplaceWizardPrimary, cx);
                        }),
                    ),
                )
                .child(
                    render_editable_field_box(
                        "mkt-wa-token",
                        &sec_field,
                        "Meta Cloud API Access Token (EAAG...)",
                        sec_focused,
                        false,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.focus_input(ContentHubInputTarget::MarketplaceWizardSecondary, cx);
                        }),
                    ),
                )
                .when_some(error, |el, e| el.child(render_inline_error(&e, pal)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            openbot_secondary_btn(
                                "mkt-wa-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceCancelConnectorWizard);
                                }),
                            ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-wa-submit",
                                if busy {
                                    tr_str(lang, "验证中…", "Connecting…")
                                } else {
                                    tr_str(lang, "验证并连接", "Verify & Connect")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(ConnectorWizardModal::WhatsAppLink {
                                        ref mut busy,
                                        ref mut error,
                                    }) = this.marketplace.wizard_modal
                                    {
                                        *busy = true;
                                        *error = None;
                                    }
                                    let pid = this.marketplace.wizard_primary.text.trim().to_string();
                                    let tok = this.marketplace.wizard_secondary.text.trim().to_string();
                                    let mut meta = BTreeMap::new();
                                    if !pid.is_empty() {
                                        meta.insert("phone_number_id".to_string(), pid.clone());
                                    }
                                    cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                        connector_id: "whatsapp".to_string(),
                                        account_label: (!pid.is_empty()).then_some(pid),
                                        credential: (!tok.is_empty()).then_some(tok),
                                        metadata: meta,
                                    });
                                    cx.notify();
                                }),
                            ),
                        ),
                )
        }

        // ====================================================================
        // 9. Vault CLI Modal (1Password / Bitwarden / Proton Pass)
        // ====================================================================
        ConnectorWizardModal::VaultCli {
            connector_id,
            name,
            brand_hex,
            probe,
            busy,
            show_token_fallback,
            error,
        } => {
            let cid_probe = connector_id.clone();
            let cid_tok = connector_id.clone();
            let is_proton = connector_id == "protonpass";
            let (installed, authed, ver, detail) = match probe {
                Some(ref p) => (
                    p.installed,
                    p.authenticated,
                    p.version.clone(),
                    p.detail.clone(),
                ),
                None => (false, false, None, None),
            };
            let install_docs = match connector_id.as_str() {
                "onepassword" => "https://developer.1password.com/docs/cli/get-started/",
                "bitwarden" => "https://bitwarden.com/help/cli/",
                _ => "https://proton.me/pass/download",
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge(
                    &connector_id,
                    &name,
                    &brand_hex,
                    authed,
                    pal,
                ))
                .child(
                    div()
                        .text_size(px(17.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if lang.starts_with("zh") {
                            format!("连接 {name}")
                        } else {
                            format!("Connect {name}")
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(ob.bg_canvas())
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
                                .text_size(px(12.5))
                                .child(
                                    div()
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "1. 本地 CLI 工具", "1. Local CLI installed")),
                                )
                                .child(
                                    div()
                                        .text_color(if installed { ob.success() } else { ob.warning() })
                                        .child(if busy {
                                            tr_str(lang, "检测中…", "Checking…").to_string()
                                        } else if installed {
                                            format!("✓ {}", ver.unwrap_or_else(|| "已安装".into()))
                                        } else {
                                            tr_str(lang, "未安装", "Not found").to_string()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(px(12.5))
                                .child(
                                    div()
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "2. 账号登录状态", "2. Authenticated session")),
                                )
                                .child(
                                    div()
                                        .text_color(if authed { ob.success() } else { ob.text_muted() })
                                        .child(if authed {
                                            tr_str(lang, "✓ 已登录", "✓ Signed in")
                                        } else {
                                            tr_str(lang, "等待登录", "Not signed in")
                                        }),
                                ),
                        )
                        .when_some(detail, |el, d| {
                            el.child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(d))
                        }),
                )
                .when_some(error, |el, e| el.child(render_inline_error(&e, pal)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .when(!installed, |el| {
                            el.child(
                                openbot_secondary_btn(
                                    "mkt-vault-install-docs",
                                    tr_str(lang, "安装指引 ↗", "Install CLI ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceOpenExternalUrl {
                                            url: install_docs.to_string(),
                                        });
                                    }),
                                ),
                            )
                        })
                        .when(is_proton && installed && !authed, |el| {
                            el.child(
                                openbot_primary_cta_btn(
                                    "mkt-proton-browser-login",
                                    tr_str(lang, "在浏览器登录 Proton Pass ↗", "Sign in via browser ↗"),
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceStartProtonPassBrowserLogin);
                                    }),
                                ),
                            )
                        })
                        .child(
                            openbot_primary_cta_btn(
                                "mkt-vault-recheck",
                                if busy {
                                    tr_str(lang, "检测中…", "Checking…")
                                } else {
                                    tr_str(lang, "重新检测并连接", "Re-check & Connect")
                                },
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MarketplaceProbeVaultCli {
                                        connector_id: cid_probe.clone(),
                                    });
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("mkt-vault-toggle-token")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::VaultCli {
                                            ref mut show_token_fallback,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_token_fallback = !*show_token_fallback;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "或使用 Service Account / Session Token 连接 ▾",
                                    "Or connect with a Service Account / Session token ▾",
                                )),
                        )
                        .when(show_token_fallback, |t_el| {
                            t_el.child(
                                render_editable_field_box(
                                    "mkt-vault-tok-input",
                                    &pri_field,
                                    "ops_... / BW_SESSION...",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    openbot_secondary_btn(
                                        "mkt-vault-tok-submit",
                                        tr_str(lang, "验证并连接", "Verify & Connect"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                            if tok.is_empty() {
                                                return;
                                            }
                                            cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                connector_id: cid_tok.clone(),
                                                account_label: None,
                                                credential: Some(tok),
                                                metadata: BTreeMap::new(),
                                            });
                                        }),
                                    ),
                                ),
                            )
                        }),
                )
        }

        // ====================================================================
        // 10. X (Twitter) OpenBot Agent Assistant Modal
        // ====================================================================
        ConnectorWizardModal::XSetup {
            busy,
            show_api_token,
            error,
        } => {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(render_wizard_icon_bridge("x", "X", "#111111", false, pal))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(17.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "启用 X 助手连接", "Connect X")),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(19.0))
                                .text_color(ob.text_muted())
                                .child(tr_str(
                                    lang,
                                    "无需付费 X API 即可直接为 Fabushi 助手开启 X 内容起草、搜索与日常协作能力。",
                                    "Enable X assistant workflows for Fabushi with zero paid API key required.",
                                )),
                        ),
                )
                .when_some(error, |el, e| el.child(render_inline_error(&e, pal)))
                .child(
                    openbot_primary_cta_btn(
                        "mkt-x-enable-assistant-btn",
                        if busy {
                            tr_str(lang, "正在启用…", "Enabling…")
                        } else {
                            tr_str(lang, "一键启用 X 助手连接", "Enable X Assistant")
                        },
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _, _, cx| {
                            cx.emit(ContentHubEvent::MarketplaceSetupXConnector);
                        }),
                    ),
                )
                .child(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("mkt-x-toggle-api-token")
                                .cursor_pointer()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ConnectorWizardModal::XSetup {
                                            ref mut show_api_token,
                                            ..
                                        }) = this.marketplace.wizard_modal
                                        {
                                            *show_api_token = !*show_api_token;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "高级：使用 X API v2 Bearer Token 连接 ▾",
                                    "Advanced: connect with X API v2 Bearer Token ▾",
                                )),
                        )
                        .when(show_api_token, |t_el| {
                            t_el.child(
                                render_editable_field_box(
                                    "mkt-x-bearer-input",
                                    &pri_field,
                                    "X API v2 Bearer Token (AAAA...)",
                                    pri_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MarketplaceWizardPrimary,
                                            cx,
                                        );
                                    }),
                                ),
                            )
                            .child(
                                div().flex().justify_end().child(
                                    openbot_secondary_btn(
                                        "mkt-x-bearer-submit",
                                        tr_str(lang, "验证 API Token 并连接", "Verify API token"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            let tok = this.marketplace.wizard_primary.text.trim().to_string();
                                            if tok.is_empty() {
                                                return;
                                            }
                                            cx.emit(ContentHubEvent::MarketplaceConnectNative {
                                                connector_id: "x".to_string(),
                                                account_label: None,
                                                credential: Some(tok),
                                                metadata: BTreeMap::new(),
                                            });
                                        }),
                                    ),
                                ),
                            )
                        }),
                )
        }
    };

    let overlay = div()
        .id("mkt-connector-wizard-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_this, _, _, cx| {
                cx.emit(ContentHubEvent::MarketplaceCancelConnectorWizard);
            }),
        )
        .child(
            div()
                .id("mkt-connector-wizard-card")
                .w(px(460.0))
                .max_w_full()
                .p(px(24.0))
                .rounded(px(18.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .id("mkt-connector-wizard-close")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(8.0))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MarketplaceCancelConnectorWizard);
                                    }),
                                )
                                .child("✕"),
                        ),
                )
                .child(body),
        );

    Some(overlay.into_any_element())
}
