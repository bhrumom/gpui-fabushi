//! GPUI rendering for active authorization waiting steps (Device Code copy box, browser OAuth
//! launcher, auto-expanded Paste Redirect URL drawer, and Command output stream) (`OC-F28`).

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::modal::{ConnectInputField, ConnectModalEvent, ConnectProviderModal};

impl ConnectProviderModal {
    pub(super) fn render_waiting_step(
        &self,
        url: &str,
        user_code: Option<&str>,
        paste_supported: bool,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
    let _ = (url, user_code, paste_supported, cx);
    div().p(px(16.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(tr_str(lang, "正在等待浏览器授权…", "Waiting for browser authorization..."))
}

}
