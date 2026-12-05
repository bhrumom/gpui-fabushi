//! Centered OpenBot 1:1 Connector & MCP OAuth Wizard Dialog overlay (`McpConnectShell` +
//! `GitHubConnectorPanel` Device Activation + `McpSignInDialog` + `McpKeyDialog` + `McpLocalDialog` +
//! Slack/Discord OAuth + Telegram deep-link + Vault CLI + X Assistant).

use std::collections::BTreeMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_harness::marketplace::{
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

pub fn render_connector_wizard_modal(
    ws: &mut ContentHubWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Option<AnyElement> {
    let _wiz = ws.marketplace.wizard_modal.as_ref()?;
    let title = tr_str(lang, "连接器配置向导", "Connector Setup Wizard").to_string();
    Some(
        div()
            .id("marketplace-connector-wizard-modal")
            .p(px(20.0))
            .rounded(px(14.0))
            .bg(rgb(pal.modal_bg))
            .border_1()
            .border_color(rgb(pal.border_fg))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(title),
            )
            .child(
                div()
                    .id("marketplace-wizard-close")
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.card_bg))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.marketplace.wizard_modal = None;
                        cx.notify();
                    }))
                    .child(tr_str(lang, "关闭", "Close")),
            )
            .into_any_element(),
    )
}
