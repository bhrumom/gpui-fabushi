//! Live Fabushi Subscription section (`OC-F29`), upgrading the legacy Premium view
//! to real `/api/v1/billing/*` plan state via [`BillingClient`] and [`SettingsBillingSections`]
//! while strictly preserving all exported legacy struct/function symbols.

use crate::i18n::tr_str;
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::sections::settings_billing::{
    format_cny_fen, format_usd_micros, SettingsBillingSections,
};
use crate::views::settings::settings_theme_ui::{
    settings_card_bg, settings_container, settings_group_card, settings_section_block,
    settings_static_row,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::{BillingClient, BillingPlansCatalogResponse};
use gpui_telegram_proto::billing::{
    BillingPaymentRail, BillingPlanId, BillingSummary, BudgetPolicy, ScopedApiKey,
};

#[derive(Debug, Clone)]
pub struct PremiumTier {
    pub months: u32,
    pub title: &'static str,
    pub price_per_month: f32,
    pub total_price: f32,
    pub discount_pct: u32,
}

pub struct SettingsPremiumSections {
    pub is_premium_active: bool,
    pub selected_months: u32,
    pub tiers: Vec<PremiumTier>,
    pub is_visible: bool,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_subscribe_months: Option<u32>,
    /// Live Fabushi Subscription & Billing Center state wired to `/api/v1/billing/*`.
    pub billing: SettingsBillingSections,
}

impl SettingsPremiumSections {
    pub fn new() -> Self {
        let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12);
        Self {
            is_premium_active: true,
            selected_months: 12,
            tiers: vec![
                PremiumTier {
                    months: 12,
                    title: "Go Teams",
                    price_per_month: 20.00,
                    total_price: 40.00,
                    discount_pct: 0,
                },
                PremiumTier {
                    months: 6,
                    title: "Go Plus",
                    price_per_month: 40.00,
                    total_price: 40.00,
                    discount_pct: 0,
                },
                PremiumTier {
                    months: 1,
                    title: "Go",
                    price_per_month: 10.00,
                    total_price: 10.00,
                    discount_pct: 0,
                },
            ],
            is_visible: true,
            palette,
            language_id: "en".into(),
            pending_subscribe_months: None,
            billing: SettingsBillingSections::new_live(palette, "en"),
        }
    }

    pub fn new_live(
        is_premium_active: bool,
        palette: TdesktopThemePalette,
        language_id: &str,
    ) -> Self {
        let mut s = Self::new();
        s.is_premium_active = is_premium_active;
        s.palette = palette;
        s.language_id = language_id.into();
        s.billing = SettingsBillingSections::new_live(palette, language_id);
        s
    }

    pub fn attach_billing_client(&mut self, client: BillingClient) {
        self.billing.attach_billing_client(client);
    }

    /// Hydrates subscription status strictly from server-verified [`BillingSummary`].
    pub fn sync_billing_summary(&mut self, summary: BillingSummary) {
        self.is_premium_active = summary.plan_tier.is_go_plan();
        self.billing.apply_summary(summary);
    }

    pub fn sync_billing_plans(&mut self, plans: BillingPlansCatalogResponse) {
        self.billing.apply_plans(plans);
    }

    pub fn sync_api_keys(&mut self, keys: Vec<ScopedApiKey>) {
        self.billing.apply_api_keys(keys);
    }

    pub fn sync_budgets(&mut self, budgets: Vec<BudgetPolicy>) {
        self.billing.apply_budgets(budgets);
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

    pub fn select_tier(&mut self, months: u32) {
        self.selected_months = months;
        let mapped_plan = match months {
            12 => BillingPlanId::GoTeam,
            6 => BillingPlanId::GoPlus,
            _ => BillingPlanId::Go,
        };
        self.billing.select_plan(mapped_plan);
    }

    /// Queues server-verified subscription checkout; never self-escalates `is_premium` via user settings.
    pub fn subscribe(&mut self, months: u32) {
        self.select_tier(months);
        self.pending_subscribe_months = Some(months);
    }

    pub fn toggle_visibility(&mut self) {
        self.is_visible = !self.is_visible;
    }

    fn plan_for_months(months: u32) -> BillingPlanId {
        match months {
            12 => BillingPlanId::GoTeam,
            6 => BillingPlanId::GoPlus,
            _ => BillingPlanId::Go,
        }
    }
}

impl Default for SettingsPremiumSections {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SettingsPremiumSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let selected_plan = self.billing.selected_plan;
        let current_plan = self.billing.current_plan;
        let use_cny = matches!(
            self.billing.selected_rail,
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat
        );

        let plan_cards = div().flex().flex_row().gap(px(10.0)).children(
            self.billing
                .catalog
                .iter()
                .filter(|p| {
                    matches!(
                        p.plan_id,
                        BillingPlanId::Free
                            | BillingPlanId::Go
                            | BillingPlanId::GoPlus
                            | BillingPlanId::GoTeam
                    )
                })
                .cloned()
                .map(|entry| {
                    let pid = entry.plan_id;
                    let is_sel = pid == selected_plan;
                    let is_curr = pid == current_plan;
                    let months_equiv = match pid {
                        BillingPlanId::GoTeam => 12,
                        BillingPlanId::GoPlus => 6,
                        _ => 1,
                    };
                    let price_str = if entry.monthly_usd_micros == 0 {
                        tr_str(&lang, "免费", "$0/mo").to_string()
                    } else if use_cny {
                        let sfx = if entry.per_seat { "/席位/月" } else { "/月" };
                        format!("{}{sfx}", format_cny_fen(entry.monthly_cny_fen))
                    } else {
                        let sfx = if entry.per_seat { "/seat/mo" } else { "/mo" };
                        format!("{}{sfx}", format_usd_micros(entry.monthly_usd_micros))
                    };
                    div()
                        .flex_1()
                        .p(px(14.0))
                        .rounded(px(12.0))
                        .bg(if is_sel {
                            ob.bg_control_hover()
                        } else {
                            settings_card_bg(pal)
                        })
                        .border_1()
                        .border_color(if is_sel {
                            ob.text_primary()
                        } else {
                            ob.frame_card_border()
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.selected_months = months_equiv;
                                this.billing.select_plan(pid);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(pal.scaled_px(13.5)))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ob.text_primary())
                                                .child(entry.name),
                                        )
                                        .when(is_curr, |el| {
                                            el.child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(6.0))
                                                    .bg(ob.bg_control())
                                                    .text_size(px(pal.scaled_px(10.5)))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.success())
                                                    .child(tr_str(&lang, "当前方案", "Current")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(14.0)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(price_str),
                                )
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(11.5)))
                                        .text_color(ob.text_muted())
                                        .child(
                                            entry
                                                .features
                                                .first()
                                                .cloned()
                                                .unwrap_or_default(),
                                        ),
                                ),
                        )
                }),
        );

        let rail_buttons = div().flex().flex_row().gap(px(8.0)).children(
            [
                (BillingPaymentRail::Stripe, "Stripe"),
                (
                    BillingPaymentRail::Alipay,
                    if is_zh { "支付宝" } else { "Alipay" },
                ),
                (
                    BillingPaymentRail::Wechat,
                    if is_zh { "微信支付" } else { "WeChat Pay" },
                ),
            ]
            .into_iter()
            .map(|(rail, label)| {
                let active = self.billing.selected_rail == rail;
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(if active {
                        ob.surface_light()
                    } else {
                        ob.bg_control()
                    })
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        ob.text_on_light()
                    } else {
                        ob.text_primary()
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.billing.select_payment_rail(rail);
                            cx.notify();
                        }),
                    )
                    .child(label)
            }),
        );

        let balance_display = format_usd_micros(self.billing.credit_balance_micros);
        let billing_rows: Vec<AnyElement> = vec![
            settings_static_row(
                tr_str(&lang, "工作区额度余额", "Workspace Credit Balance"),
                Some(tr_str(
                    &lang,
                    "来自 /api/v1/billing/summary 的实时工作区余额",
                    "Live workspace balance synced from /api/v1/billing/summary",
                )),
                div()
                    .text_size(px(pal.scaled_px(14.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(balance_display),
                pal,
            ),
            settings_static_row(
                tr_str(&lang, "超额用量 (Extra Usage)", "Extra Usage Overflow"),
                Some(tr_str(
                    &lang,
                    "Go 窗口满载时自动使用预充额度续跑",
                    "Overflow seamlessly to prepaid credits when Go windows reach 100%",
                )),
                div()
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if self.billing.extra_usage_enabled {
                        ob.success()
                    } else {
                        ob.text_muted()
                    })
                    .child(if self.billing.extra_usage_enabled {
                        tr_str(&lang, "已开启", "Enabled")
                    } else {
                        tr_str(&lang, "已关闭", "Disabled")
                    }),
                pal,
            ),
            settings_static_row(
                tr_str(&lang, "支付方式", "Payment Rail"),
                None,
                rail_buttons,
                pal,
            ),
        ];

        let selected_months = self.selected_months;
        let checkout_plan = Self::plan_for_months(selected_months);

        settings_container(pal)
            .child(settings_section_block(
                tr_str(&lang, "Fabushi AI 订阅方案", "Fabushi Subscription Plans"),
                Some(if self.is_premium_active {
                    tr_str(
                        &lang,
                        "已激活服务器验证订阅方案",
                        "Server-verified paid subscription active",
                    )
                } else {
                    tr_str(
                        &lang,
                        "选择 Free / Go / Go Plus / Go Teams 并通过加密验证支付通道结账",
                        "Choose Free / Go / Go Plus / Go Teams with verified multi-rail checkout",
                    )
                }),
                pal,
                plan_cards,
            ))
            .child(settings_section_block(
                tr_str(&lang, "实时计费状态", "Live Billing Overview"),
                None,
                pal,
                settings_group_card(pal, billing_rows),
            ))
            .child(
                div()
                    .w_full()
                    .py(px(11.0))
                    .rounded(px(10.0))
                    .bg(ob.surface_light())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(pal.scaled_px(13.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_on_light())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.subscribe(selected_months);
                            cx.notify();
                        }),
                    )
                    .child(if is_zh {
                        format!("前往结算 ({checkout_plan})")
                    } else {
                        format!("Continue to Checkout ({checkout_plan})")
                    }),
            )
            .into_any_element()
    }
}
