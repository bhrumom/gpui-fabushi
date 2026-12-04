//! Live Fabushi Credits & Wallet section (`OC-F29`).
//!
//! Replaces legacy hardcoded Telegram mock transactions with live `/api/v1/billing/summary`
//! workspace credits, prepaid top-up presets (`$10`/`$50`/`$100`/Custom), and live invoice
//! ledger syncing while strictly preserving all exported symbols (`K_FIRST_PAGE_LIMIT`,
//! `StarsTransaction`, `SettingsCreditsSections`, and every public method).

use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon_rgba, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::sections::settings_billing::{
    format_usd_micros, SettingsBillingSections, TOPUP_PRESETS_MICROS,
};
use crate::views::settings::settings_theme_ui::{
    settings_action_row_desc, settings_card, settings_container, settings_empty_state,
    settings_group_card, settings_section_block, settings_static_row,
};
use gpui::*;
use gpui_telegram_client::BillingClient;
use gpui_telegram_proto::billing::BillingSummary;

pub const K_FIRST_PAGE_LIMIT: usize = 20;

#[derive(Debug, Clone)]
pub struct StarsTransaction {
    pub id: String,
    pub title: String,
    pub date: String,
    pub amount: i64,
    pub is_outgoing: bool,
}

pub struct SettingsCreditsSections {
    pub balance_stars: u64,
    pub currency_code: String,
    pub transactions: Vec<StarsTransaction>,
    pub ton_balance: f64,
    pub is_withdrawal_enabled: bool,
    pub is_visible: bool,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_topup_stars: Option<u64>,
    pub pending_withdraw: bool,
    /// Live Fabushi Subscription & Billing Center state wired to `/api/v1/billing/*`.
    pub billing: SettingsBillingSections,
}

impl SettingsCreditsSections {
    pub fn new() -> Self {
        Self::new_live(
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            balance_stars: 0,
            currency_code: "USD".into(),
            transactions: Vec::new(),
            ton_balance: 0.0,
            is_withdrawal_enabled: false,
            is_visible: true,
            palette,
            language_id: language_id.into(),
            pending_topup_stars: None,
            pending_withdraw: false,
            billing: SettingsBillingSections::new_live(palette, language_id),
        }
    }

    pub fn attach_billing_client(&mut self, client: BillingClient) {
        self.billing.attach_billing_client(client);
    }

    /// Hydrates live Fabushi workspace credit balance and invoice ledger from `/api/v1/billing/summary`.
    pub fn sync_billing_summary(&mut self, summary: BillingSummary) {
        self.currency_code = summary.currency.clone();
        self.balance_stars = (summary.credit_balance_micros.max(0) / 10_000) as u64;
        self.transactions = summary
            .invoices
            .iter()
            .take(K_FIRST_PAGE_LIMIT)
            .map(|inv| StarsTransaction {
                id: inv.invoice_id.clone(),
                title: format!("{} ({})", inv.entry_kind, inv.rail),
                date: inv.status.clone(),
                amount: inv.total_micros / 10_000,
                is_outgoing: inv.entry_kind.eq_ignore_ascii_case("usage"),
            })
            .collect();
        self.billing.apply_summary(summary);
    }

    pub fn sync_wallet(
        &mut self,
        stars: u64,
        ton_balance: f64,
        transactions: Vec<StarsTransaction>,
    ) {
        self.balance_stars = stars;
        self.ton_balance = ton_balance;
        self.is_withdrawal_enabled = stars >= 1000 || ton_balance > 0.0;
        self.transactions = transactions;
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
        self.billing.set_palette(palette);
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        let lang = language_id.into();
        self.language_id = lang.clone();
        self.billing.set_language(lang);
    }

    pub fn add_stars(&mut self, amount: u64) {
        self.balance_stars = self.balance_stars.saturating_add(amount);
        if self.balance_stars >= 1000 {
            self.is_withdrawal_enabled = true;
        }
    }

    pub fn can_withdraw(&self) -> bool {
        self.is_withdrawal_enabled && self.balance_stars >= 1000
    }

    pub fn topup(&mut self, amount: u64) {
        self.balance_stars = self.balance_stars.saturating_add(amount);
        if self.balance_stars >= 1000 {
            self.is_withdrawal_enabled = true;
        }
        self.pending_topup_stars = Some(amount);
        let lang = self.language_id.as_str();
        self.transactions.insert(
            0,
            StarsTransaction {
                id: format!("tx_{}", self.transactions.len() + 1),
                title: tr_str(lang, "星币充值", "Credits Top-Up").into(),
                date: tr_str(lang, "刚刚", "Just now").into(),
                amount: amount as i64,
                is_outgoing: false,
            },
        );
    }

    pub fn credits(&self) -> u64 {
        self.balance_stars
    }

    pub fn toggle_visibility(&mut self) {
        self.is_visible = !self.is_visible;
    }
}

impl Default for SettingsCreditsSections {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SettingsCreditsSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let balance_display = if self.billing.summary.is_some() {
            format_usd_micros(self.billing.credit_balance_micros)
        } else {
            format!("{} {}", self.balance_stars, self.currency_code)
        };
        let txs = self.transactions.clone();

        let auto_desc = if self.billing.auto_recharge.enabled {
            format!(
                "{} -> +{}",
                format_usd_micros(self.billing.auto_recharge.trigger_usd_micros),
                format_usd_micros(self.billing.auto_recharge.topup_usd_micros),
            )
        } else {
            tr_str(&lang, "余额偏低时自动充值（当前关闭）", "Auto-recharge disabled").to_string()
        };

        let tx_body: AnyElement = if txs.is_empty() {
            settings_card(pal)
                .child(settings_empty_state(
                    IconName::WalletStars,
                    tr_str(&lang, "暂无账单与额度流水记录", "No live billing ledger entries yet."),
                    pal,
                ))
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = txs
                .into_iter()
                .map(|tx| {
                    let amount_fg = if tx.is_outgoing {
                        ob.danger()
                    } else {
                        ob.success()
                    };
                    let sign = if tx.amount > 0 { "+" } else { "" };
                    settings_static_row(
                        &tx.title,
                        Some(&tx.date),
                        div()
                            .text_size(px(pal.scaled_px(13.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(amount_fg)
                            .child(format!("{sign}{}", tx.amount)),
                        pal,
                    )
                })
                .collect();
            settings_group_card(pal, rows)
        };

        let preset_row = div().flex().flex_row().gap(px(8.0)).children(
            TOPUP_PRESETS_MICROS.into_iter().map(|amt_micros| {
                let cents = (amt_micros / 10_000) as u64;
                div()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(12.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let _ = this.billing.select_topup_preset(amt_micros);
                            this.topup(cents);
                            cx.notify();
                        }),
                    )
                    .child(format!("+ {}", format_usd_micros(amt_micros)))
            }),
        );

        settings_container(pal)
            .child(settings_section_block(
                tr_str(&lang, "工作区预充额度", "Workspace Credit Balance"),
                Some(tr_str(
                    &lang,
                    "通过 Stripe / 支付宝 / 微信支付充值，支持超额用量无缝扣费与透明费率",
                    "Prepaid AI credits via Stripe, Alipay, or WeChat Pay with zero-negative-balance enforcement",
                )),
                pal,
                settings_group_card(
                    pal,
                    vec![
                        div()
                            .w_full()
                            .px(px(pal.scaled_px(16.0)))
                            .py(px(pal.scaled_px(14.0)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(pal.scaled_px(12.0)))
                                            .text_color(ob.text_muted())
                                            .child(tr_str(&lang, "可用余额", "Available Balance")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(tg_icon_rgba(
                                                IconName::WalletStars,
                                                20.0,
                                                ob.text_primary(),
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(pal.scaled_px(22.0)))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(balance_display),
                                            ),
                                    ),
                            )
                            .child(preset_row)
                            .into_any_element(),
                        settings_action_row_desc(
                            Some(IconName::WalletStars),
                            tr_str(&lang, "自动充值与提现", "Auto-Recharge & Payout"),
                            Some(&auto_desc),
                            if self.can_withdraw() {
                                tr_str(&lang, "提现", "Withdraw")
                            } else {
                                tr_str(&lang, "未达门槛", "Unavailable")
                            },
                            pal,
                            false,
                            |this| {
                                if this.can_withdraw() {
                                    this.pending_withdraw = true;
                                }
                            },
                            cx,
                        ),
                    ],
                ),
            ))
            .child(settings_section_block(
                tr_str(&lang, "实时账单流水", "Live Credit Ledger"),
                None,
                pal,
                tx_body,
            ))
            .into_any_element()
    }
}
