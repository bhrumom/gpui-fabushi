//! Unified Fabushi Marketplace Hub view (Apps, Agents, Skills, MiniApps, Books, Games).

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::views::content_hub::marketplace_state::MarketplaceNavTab;
use crate::views::content_hub::marketplace_wizard_modal::render_connector_wizard_modal;
use crate::views::content_hub::ContentHubWorkspace;

pub fn github_disconnected_card_copy(
    lang: &str,
    web_oauth_enabled: bool,
) -> (&'static str, &'static str, &'static str) {
    if web_oauth_enabled {
        (
            tr_str(lang, "在浏览器中一键连接 GitHub", "Connect GitHub in your browser"),
            tr_str(
                lang,
                "点击连接后将直接跳转 GitHub 官方授权页一键完成安全授权（无需输入验证码），之后可精确选择开放给助手的仓库。",
                "Clicking Connect opens GitHub's official authorization page for one-click sign-in (no verification code needed), then lets you choose repositories for your agents.",
            ),
            tr_str(lang, "连接 GitHub", "Connect GitHub"),
        )
    } else {
        (
            tr_str(lang, "通过 GitHub 设备授权连接", "Connect with GitHub Device Flow"),
            tr_str(
                lang,
                "点击连接后将自动在浏览器打开 github.com/login/device，输入屏幕上的 8 位验证码即可完成安全授权，之后可精确选择开放给助手的仓库。",
                "Clicking Connect opens github.com/login/device in your browser. Enter the 8-character code to link your account and choose repositories for your agents.",
            ),
            tr_str(lang, "连接 GitHub", "Connect GitHub"),
        )
    }
}

pub fn render_marketplace_hub_view(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.clone();
    let active_tab = ws.marketplace.active_tab;
    let wizard = render_connector_wizard_modal(ws, pal, &lang, cx);
    let catalog = fabushi_harness::marketplace::openbot_marketplace_catalog();

    let tab_bar = div()
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .children(
            MarketplaceNavTab::PRIMARY_TABS
                .into_iter()
                .chain(MarketplaceNavTab::MEDIA_STORE_TABS)
                .enumerate()
                .map(|(i, tab)| {
                    let selected = tab == active_tab;
                    div()
                        .id(("mkt-tab", i))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .bg(rgb(if selected { pal.accent } else { pal.card_bg }))
                        .text_size(px(13.0))
                        .text_color(rgb(if selected { 0xFFFFFF } else { pal.text_primary }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.marketplace.active_tab = tab;
                            cx.notify();
                        }))
                        .child(tab.localized_label(&lang))
                }),
        );

    let body: AnyElement = match active_tab {
        MarketplaceNavTab::MiniApps => super::app_store_view::render_app_store_embedded_body(ws, cx),
        MarketplaceNavTab::Books => super::books_view::render_books_embedded_body(ws, cx),
        MarketplaceNavTab::Games => super::games_view::render_games_embedded_body(ws, cx),
        _ => div()
            .p(px(16.0))
            .rounded(px(12.0))
            .bg(rgb(pal.card_bg))
            .border_1()
            .border_color(rgb(pal.border_fg))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(&lang, "Fabushi 扩展市场", "Fabushi Marketplace")),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(format!(
                        "{} apps · {} agents · {} skills · {} connected",
                        catalog.connectors.len() + catalog.plugins.len(),
                        catalog.agents.len(),
                        catalog.skills.len(),
                        ws.marketplace.connected_apps.len(),
                    )),
            )
            .into_any_element(),
    };

    div()
        .id("fabushi-marketplace-root")
        .relative()
        .flex_1()
        .size_full()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(tab_bar)
        .child(body)
        .when_some(wizard, |el, modal| el.child(modal))
        .into_any_element()
}
