//! Legacy compatibility detail pages for [`SettingsWorkspaceView`] (superseded by
//! canonical Fabushi `SettingsBillingSections` in `views::settings::sections::settings_billing`).

use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::settings_theme_ui::{
    settings_action_row, settings_card, settings_empty_state, settings_info_row,
    settings_section_header, settings_subsection_title, settings_toggle_row,
};
use crate::views::settings_workspace::{SettingsMutation, SettingsWorkspaceView};
use gpui::prelude::FluentBuilder;
use gpui::*;

pub fn render_premium_stars_page(
    view: &SettingsWorkspaceView,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<SettingsWorkspaceView>,
) -> AnyElement {
    div().flex().flex_col().gap(px(12.0))
        .child(settings_card(pal)
            .child(settings_section_header(
                IconName::PremiumStar,
                tr_str(lang, "发布士订阅与账单", "Fabushi Subscription & Billing"),
                Some(tr_str(lang, "请前往统一账单中心管理计划、发票与 API 密钥。", "Manage plans, invoices, and API keys in Fabushi Billing Center.")),
                pal,
            ))
            .child(settings_info_row(
                tr_str(lang, "当前额度余额", "Fabushi Credits Balance"),
                &format!("{} Credits", view.state_snapshot.stars_balance),
                pal,
            ))
            .child(settings_action_row(IconName::WalletStars, tr_str(lang, "充值 100 额度", "Top Up 100 Credits"), "+100", pal, false, |this| {
                this.pending_mutation = Some(SettingsMutation::BuyOrTopUpStars(100));
            }, cx))
            .child(settings_action_row(IconName::WalletStars, tr_str(lang, "充值 500 额度", "Top Up 500 Credits"), "+500", pal, false, |this| {
                this.pending_mutation = Some(SettingsMutation::BuyOrTopUpStars(500));
            }, cx)))
        .into_any_element()
}

pub fn render_ton_wallet_page(
    view: &SettingsWorkspaceView,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<SettingsWorkspaceView>,
) -> AnyElement {
    let txs = view.state_snapshot.wallet_transactions.clone();
    div().flex().flex_col().gap(px(12.0))
        .child(settings_card(pal)
            .child(settings_section_header(IconName::WalletStars, tr_str(lang, "发布士额度钱包", "Fabushi Credits Wallet"), None, pal))
            .child(settings_info_row(tr_str(lang, "工作区余额", "Workspace Credit Balance"), &format!("{:.2} Credits", view.state_snapshot.ton_balance), pal))
            .child(settings_action_row(IconName::SendPlane, tr_str(lang, "划转工作区额度", "Transfer Credits"), "", pal, false, |this| {
                this.pending_mutation = Some(SettingsMutation::SendTonTransfer);
            }, cx)))
        .child(settings_card(pal)
            .child(settings_subsection_title(tr_str(lang, "近期账单记录", "Recent Transactions"), pal))
            .map(|el| {
                if txs.is_empty() {
                    el.child(settings_empty_state(IconName::WalletStars, tr_str(lang, "暂无额度交易", "No transactions yet"), pal))
                } else {
                    el.children(txs.into_iter().map(|tx| {
                        settings_info_row(&tx.title, &format!("{:.2} Credits", tx.amount_ton), pal)
                    }))
                }
            }))
        .into_any_element()
}

pub fn render_business_passport_page(
    view: &SettingsWorkspaceView,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<SettingsWorkspaceView>,
) -> AnyElement {
    div().flex().flex_col().gap(px(12.0))
        .child(settings_card(pal)
            .child(settings_section_header(IconName::BotRobot, tr_str(lang, "工作区与身份认证", "Workspace & Identity"), None, pal))
            .child(settings_toggle_row(IconName::ClockSending, tr_str(lang, "展示工作区服务时段", "Workspace Availability Hours"), None, view.business_hours_enabled, pal, |this| {
                this.business_hours_enabled = !this.business_hours_enabled;
            }, cx))
            .child(settings_info_row(tr_str(lang, "快捷回复模板", "Quick Replies"), &format!("{}", view.business_quick_replies), pal))
            .child(settings_info_row(tr_str(lang, "已验证身份凭证", "Verified Identity Documents"), &format!("{}", view.passport_verified_docs), pal)))
        .into_any_element()
}
