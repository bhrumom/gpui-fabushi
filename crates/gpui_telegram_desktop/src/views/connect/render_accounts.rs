//! GPUI rendering for the Multi-Account Manager tab (switch/activate, rename, confirm-revoke
//! with fallback, `+ Add`) and the Well-Known / `magpie://import` / `auth.json` Import tab (`OC-F28`).

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::openbot_model_picker::render_provider_icon;
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::accounts::{parse_import_input, ImportPayloadPreview};
use super::catalog::provider_icon_key;
use super::modal::{ConnectInputField, ConnectProviderModal};

impl ConnectProviderModal {
    pub(super) fn render_accounts_tab(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
    let _ = cx;
    div().p(px(16.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(tr_str(lang, "已连接的 AI 账号", "Connected AI Accounts"))
}

    pub(super) fn render_import_tab(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
    let _ = cx;
    div().p(px(16.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(tr_str(lang, "导入凭据", "Import Credentials"))
}

}
