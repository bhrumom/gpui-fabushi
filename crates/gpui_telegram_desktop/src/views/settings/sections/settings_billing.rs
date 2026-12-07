//! Live Fabushi Subscription & Billing Center (`OC-F29`).
//!
//! Connects directly to `/api/v1/billing/*` through [`gpui_telegram_client::BillingClient`]
//! for Free / Go / Go Plus / Go Teams plan cards, Stripe / Alipay / WeChat Pay checkout
//! launchers, Billing Portal, Credit Balance & Top-Up (`$10` / `$50` / `$100` / Custom) with
//! transparent `4.6% + $0.31` fee calculation, Auto-Recharge, Extra Usage & Pay-with-Credit
//! live toggles, Invoices & Receipts, scoped `fb_sk_*` API Keys (one-time secret display),
//! Workspace Budgets CRUD, and Redeem Codes.

use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon_rgba, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::app_shell::provider_reauth::{
    open_external_url_in_system_browser, validate_external_browser_url,
};
use crate::views::settings::settings_theme_ui::{
    settings_card, settings_card_bg, settings_container, settings_empty_state, settings_group_card,
    settings_section_block, settings_static_row,
};
use fabushi_subscription::catalog::{
    calculate_topup_fee_micros, plan_catalog, subscription_price_usd_micros, MICROS_PER_USD,
};
use fabushi_subscription::fx::{
    CheckoutQuote, DEFAULT_CNY_PER_USD_FEN, TimePassPricing, clamp_cny_per_usd_fen,
    usd_micros_to_cny_fen as fx_usd_micros_to_cny_fen,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::{
    BillingClient, BillingPlansCatalogResponse, CreateApiKeyRequest, CreateBudgetRequest,
    PatchBudgetRequest, PaySubscriptionWithCreditRequest,
};
use gpui_telegram_proto::billing::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, AutoRechargeRule,
    BillingInvoice, BillingPaymentRail, BillingPlanId, BillingSummary, BudgetAudienceType,
    BudgetCoverage, BudgetPer, BudgetPolicy, BudgetScope, CheckoutRequest, CheckoutResponse,
    OrderStatusResponse, PaymentRailAvailability, PlanCatalogEntry, RedeemCodeRequest,
    ScopedApiKey,
};

/// Preset prepaid credit top-up tiers (`$10`, `$50`, `$100` in micro-dollars).
pub const TOPUP_PRESETS_MICROS: [i64; 3] = [10_000_000, 50_000_000, 100_000_000];
/// Minimum team seat count for `BillingPlanId::GoTeam`.
pub const GO_TEAM_MIN_SEATS: u32 = 2;

/// Subscription billing cadence or one-time duration pass selection (`30d` / `90d` / `365d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BillingDurationChoice {
    #[default]
    MonthlyAutoRenew,
    Pass30Days,
    Pass90Days,
    Pass365Days,
}

impl BillingDurationChoice {
    pub const ALL: [Self; 4] = [
        Self::MonthlyAutoRenew,
        Self::Pass30Days,
        Self::Pass90Days,
        Self::Pass365Days,
    ];

    /// Returns `Some(days)` for non-auto-renewing one-time passes, or `None` for monthly auto-renew.
    pub const fn duration_days(self) -> Option<u32> {
        match self {
            Self::MonthlyAutoRenew => None,
            Self::Pass30Days => Some(30),
            Self::Pass90Days => Some(90),
            Self::Pass365Days => Some(365),
        }
    }

    /// Returns the display label for the duration option pill.
    pub fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::MonthlyAutoRenew, true) => "包月订阅",
            (Self::MonthlyAutoRenew, false) => "Monthly",
            (Self::Pass30Days, true) => "30 天卡",
            (Self::Pass30Days, false) => "30d Pass",
            (Self::Pass90Days, true) => "90 天季卡 (-5%)",
            (Self::Pass90Days, false) => "90d (-5%)",
            (Self::Pass365Days, true) => "365 天年卡 (-15%)",
            (Self::Pass365Days, false) => "365d (-15%)",
        }
    }

    /// Computes exact `(usd_micros, cny_fen)` for `plan_id` and `seat_count` using `TimePassPricing`.
    pub fn price_for_plan(self, entry: &PlanCatalogEntry, seat_count: u32) -> (i64, i64) {
        if entry.plan_id == BillingPlanId::Free || entry.monthly_usd_micros == 0 {
            return (0, 0);
        }
        let seats = if entry.per_seat {
            seat_count.max(entry.min_seats)
        } else {
            1
        };
        if let Some(days) = self.duration_days() {
            if let Ok(tp) = TimePassPricing::calculate(entry.plan_id, seats, days) {
                return (tp.usd_micros, tp.cny_fen);
            }
        }
        (
            entry.monthly_usd_micros.saturating_mul(i64::from(seats)),
            entry.monthly_cny_fen.saturating_mul(i64::from(seats)),
        )
    }
}

/// Live payment status of an active in-app Alipay / WeChat QR checkout modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrCheckoutStatus {
    Pending,
    Paid,
    Expired,
    Failed,
}

/// State of an in-app scannable QR code payment card (Alipay / WeChat Pay).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveQrCheckoutState {
    pub order_id: String,
    pub rail: BillingPaymentRail,
    pub qr_code_url: String,
    pub checkout_url: Option<String>,
    pub currency: String,
    pub total_micros: i64,
    pub credited_usd_micros: Option<i64>,
    pub cny_per_usd_fen: Option<i64>,
    pub expires_at_ms: Option<i64>,
    pub status: QrCheckoutStatus,
    pub status_detail: Option<String>,
    pub poll_generation: u64,
}

/// Sub-tab selector inside the Fabushi Subscription & Billing Center.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BillingCenterTab {
    #[default]
    Plans,
    CreditsAndInvoices,
    KeysAndBudgets,
}

/// Interactive text input field currently focused inside [`SettingsBillingSections`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BillingInputField {
    #[default]
    None,
    CustomTopUp,
    RedeemCode,
    NewKeyName,
    NewBudgetName,
    NewBudgetLimit,
}

/// Outbound UI events emitted by [`SettingsBillingSections`] for parent views / shell toasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillingCenterEvent {
    SummaryUpdated {
        plan_tier: BillingPlanId,
        credit_balance_micros: i64,
        extra_usage_enabled: bool,
    },
    CheckoutCreated {
        order_id: String,
        rail: BillingPaymentRail,
        checkout_url: Option<String>,
        qr_code_url: Option<String>,
    },
    PortalOpened(String),
    CopyToClipboard(String),
    Toast(String),
    OpenUsageDialog,
}

/// Formats USD micro-dollars (`1_000_000 == $1.00`) cleanly as `$X.XX`.
pub fn format_usd_micros(micros: i64) -> String {
    let neg = micros < 0;
    let abs = micros.unsigned_abs();
    let dollars = abs / 1_000_000;
    let cents = (abs % 1_000_000) / 10_000;
    if neg {
        format!("-${dollars}.{cents:02}")
    } else {
        format!("${dollars}.{cents:02}")
    }
}

/// Formats CNY fen (`100 == ¥1.00`) cleanly as `¥X` or `¥X.XX`.
pub fn format_cny_fen(fen: i64) -> String {
    let yuan = fen / 100;
    let rem = (fen % 100).unsigned_abs();
    if rem == 0 {
        format!("¥{yuan}")
    } else {
        format!("¥{yuan}.{rem:02}")
    }
}

/// Formats a currency-tagged micro-unit amount (`CNY`: `10_000 micros == 1 fen`, `USD`: `1_000_000 micros == $1.00`).
pub fn format_currency_micros(micros: i64, currency: &str) -> String {
    if currency.trim().eq_ignore_ascii_case("CNY") {
        let fen = (micros + 5_000) / 10_000;
        format_cny_fen(fen)
    } else {
        format_usd_micros(micros)
    }
}

/// Converts USD micro-dollars to CNY fen using `cny_per_usd_fen` via `fabushi_subscription::fx`.
pub fn usd_micros_to_cny_fen(usd_micros: i64, cny_per_usd_fen: i64) -> i64 {
    if usd_micros <= 0 {
        return 0;
    }
    let clamped_rate = clamp_cny_per_usd_fen(if cny_per_usd_fen > 0 {
        cny_per_usd_fen
    } else {
        DEFAULT_CNY_PER_USD_FEN
    });
    fx_usd_micros_to_cny_fen(usd_micros, clamped_rate).unwrap_or(0)
}

/// Formats remaining QR checkout validity countdown (`MM:SS` or expired label).
pub fn format_qr_countdown(expires_at_ms: Option<i64>, now_ms: i64, is_zh: bool) -> String {
    let Some(exp) = expires_at_ms else {
        return if is_zh {
            "有效期内请尽快扫码".to_string()
        } else {
            "Scan to complete payment".to_string()
        };
    };
    let rem_ms = exp.saturating_sub(now_ms);
    if rem_ms <= 0 {
        return if is_zh {
            "二维码已过期".to_string()
        } else {
            "QR code expired".to_string()
        };
    }
    let total_secs = (rem_ms + 999) / 1_000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if is_zh {
        format!("剩余有效时间 {mins:02}:{secs:02}")
    } else {
        format!("Expires in {mins:02}:{secs:02}")
    }
}

/// Maximum payload byte length encoded into an in-app QR matrix before gracefully falling back
/// to a browser-open + copyable link card (keeps QR module density scannable and prevents long
/// Alipay `trade.page.pay` signed URLs from overflowing the modal card).
pub const BILLING_QR_MAX_PAYLOAD_BYTES: usize = 500;

/// Result of preparing a checkout QR URL for in-app rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillingQrRenderPlan {
    /// Authentic scannable Reed-Solomon QR matrix (`width` modules per side, row-major dark flags).
    Matrix {
        width: usize,
        dark_modules: Vec<bool>,
        /// `true` when encoded at `EcLevel::Q` (25% ECC) so a compact center glyph stays recoverable.
        allow_center_badge: bool,
    },
    /// Payload was empty, exceeded [`BILLING_QR_MAX_PAYLOAD_BYTES`], or failed QR encoding;
    /// callers render an actionable "Open in Browser" + copy-link fallback card instead.
    BrowserFallback { reason: &'static str },
}

/// Pure, panic-free QR matrix planner for billing checkout URLs.
///
/// Short WeChat (`weixin://...`) and Alipay QR URLs encode with `EcLevel::Q` so the centered
/// brand badge remains safely scannable; medium URLs up to [`BILLING_QR_MAX_PAYLOAD_BYTES`] fall
/// back to `EcLevel::M`; oversized URLs (e.g. >500-byte Alipay page-pay URLs) return
/// [`BillingQrRenderPlan::BrowserFallback`].
pub fn prepare_billing_qr_render_plan(payload: &str) -> BillingQrRenderPlan {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return BillingQrRenderPlan::BrowserFallback {
            reason: "empty_payload",
        };
    }
    if trimmed.len() > BILLING_QR_MAX_PAYLOAD_BYTES {
        return BillingQrRenderPlan::BrowserFallback {
            reason: "payload_too_long",
        };
    }
    let (code, allow_center_badge) = match qrcode::QrCode::with_error_correction_level(
        trimmed.as_bytes(),
        qrcode::EcLevel::Q,
    ) {
        Ok(code) if code.width() <= 69 => (code, true),
        _ => match qrcode::QrCode::with_error_correction_level(
            trimmed.as_bytes(),
            qrcode::EcLevel::M,
        ) {
            Ok(code) if code.width() <= 81 => (code, false),
            _ => {
                return BillingQrRenderPlan::BrowserFallback {
                    reason: "qr_encode_failed",
                };
            }
        },
    };
    let width = code.width();
    let dark_modules = code
        .into_colors()
        .into_iter()
        .map(|c| matches!(c, qrcode::Color::Dark))
        .collect();
    BillingQrRenderPlan::Matrix {
        width,
        dark_modules,
        allow_center_badge,
    }
}

/// Validates a custom USD credit top-up input (`> 0`, finite, max `$100,000`).
pub fn validate_topup_amount_usd(raw: &str) -> Result<i64, String> {
    let trimmed = raw.trim().trim_start_matches('$');
    if trimmed.is_empty() {
        return Err("Enter a positive top-up amount in USD".to_string());
    }
    let parsed: f64 = trimmed
        .parse()
        .map_err(|_| "Top-up amount must be a valid number".to_string())?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err("Top-up amount must be greater than $0.00".to_string());
    }
    if parsed > 100_000.0 {
        return Err("Top-up amount exceeds single-order limit ($100,000)".to_string());
    }
    let micros = (parsed * (MICROS_PER_USD as f64)).round() as i64;
    if micros <= 0 {
        return Err("Top-up amount must be at least $0.01".to_string());
    }
    Ok(micros)
}

/// Validates a workspace monthly budget limit input in USD (`> 0`, finite).
pub fn validate_budget_limit_usd(raw: &str) -> Result<i64, String> {
    let trimmed = raw.trim().trim_start_matches('$');
    if trimmed.is_empty() {
        return Err("Enter a positive monthly budget limit in USD".to_string());
    }
    let parsed: f64 = trimmed
        .parse()
        .map_err(|_| "Monthly budget limit must be a valid number".to_string())?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err("Monthly budget limit must be greater than $0.00".to_string());
    }
    let micros = (parsed * (MICROS_PER_USD as f64)).round() as i64;
    if micros <= 0 {
        return Err("Monthly budget limit must be at least $0.01".to_string());
    }
    Ok(micros)
}

/// Validates an [`AutoRechargeRule`] threshold and top-up amount before persisting.
pub fn validate_auto_recharge_rule(rule: &AutoRechargeRule) -> Result<(), String> {
    if rule.enabled {
        if rule.trigger_usd_micros <= 0 {
            return Err("Auto-recharge trigger threshold must be greater than $0.00".to_string());
        }
        if rule.topup_usd_micros <= 0 {
            return Err("Auto-recharge top-up amount must be greater than $0.00".to_string());
        }
    }
    Ok(())
}

/// Live Fabushi Subscription & Billing Center GPUI view (`OC-F29`).
pub struct SettingsBillingSections {
    pub active_tab: BillingCenterTab,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub is_visible: bool,
    pub is_loading: bool,
    pub is_submitting: bool,
    pub status_message: Option<String>,
    pub validation_error: Option<String>,

    // Live server-backed billing state (`/api/v1/billing/summary`, `/api/v1/billing/plans`)
    pub workspace_id: String,
    pub workspace_name: Option<String>,
    pub current_plan: BillingPlanId,
    pub selected_plan: BillingPlanId,
    pub selected_rail: BillingPaymentRail,
    pub selected_duration: BillingDurationChoice,
    pub currency: String,
    pub cny_per_usd_fen: i64,
    pub team_seat_count: u32,
    pub catalog: Vec<PlanCatalogEntry>,
    pub summary: Option<BillingSummary>,
    pub credit_balance_micros: i64,
    pub extra_usage_enabled: bool,
    pub pay_sub_with_credit: bool,
    pub auto_recharge: AutoRechargeRule,
    pub invoices: Vec<BillingInvoice>,
    pub rail_availability: Vec<PaymentRailAvailability>,
    pub hosted_gateway_ready: Option<bool>,
    pub hosted_models_count: u32,
    pub free_daily_requests_used: u32,
    pub free_daily_requests_limit: u32,

    // Credit top-up & in-app QR checkout state (`$10`, `$50`, `$100`, Custom)
    pub selected_topup_micros: i64,
    pub custom_topup_mode: bool,
    pub custom_topup_input: String,
    pub last_checkout: Option<CheckoutResponse>,
    pub active_qr_checkout: Option<ActiveQrCheckoutState>,
    pub pending_external_checkout_order_id: Option<String>,
    pub qr_poll_generation: u64,
    pub last_portal_url: Option<String>,

    // Redeem code state
    pub redeem_code_input: String,
    pub last_redeem_notice: Option<String>,

    // Scoped `fb_sk_*` API keys state (secret shown ONCE on create, never stored in list)
    pub api_keys: Vec<ScopedApiKey>,
    pub new_key_name: String,
    pub new_key_account_kind: ApiKeyAccountKind,
    pub new_key_permission: ApiKeyPermissionLevel,
    pub new_key_scopes: Vec<ApiKeyResourceScope>,
    pub new_key_expires_days: Option<u32>,
    pub created_secret_once: Option<String>,

    // Workspace budgets CRUD state
    pub budgets: Vec<BudgetPolicy>,
    pub new_budget_name: String,
    pub new_budget_audience: BudgetAudienceType,
    pub new_budget_scope: BudgetScope,
    pub new_budget_per: BudgetPer,
    pub new_budget_coverage: BudgetCoverage,
    pub new_budget_limit_input: String,

    // Usage CSV export snapshot
    pub last_exported_csv_rows: Option<usize>,

    // Active inline text input & IME preedit state for Custom Top-Up / Redeem / Keys / Budgets
    pub active_field: BillingInputField,
    pub ime_preedit: Option<String>,

    // Typed live API client + pending event queue for embedded parent observers
    billing_client: Option<BillingClient>,
    pending_events: Vec<BillingCenterEvent>,
}

impl EventEmitter<BillingCenterEvent> for SettingsBillingSections {}

impl Default for SettingsBillingSections {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsBillingSections {
    pub fn new() -> Self {
        Self::new_live(
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            active_tab: BillingCenterTab::Plans,
            palette,
            language_id: language_id.to_string(),
            is_visible: true,
            is_loading: false,
            is_submitting: false,
            status_message: None,
            validation_error: None,
            workspace_id: String::new(),
            workspace_name: None,
            current_plan: BillingPlanId::Free,
            selected_plan: BillingPlanId::Go,
            selected_rail: BillingPaymentRail::Stripe,
            selected_duration: BillingDurationChoice::MonthlyAutoRenew,
            currency: "USD".to_string(),
            cny_per_usd_fen: DEFAULT_CNY_PER_USD_FEN,
            team_seat_count: GO_TEAM_MIN_SEATS,
            catalog: plan_catalog(),
            summary: None,
            credit_balance_micros: 0,
            extra_usage_enabled: false,
            pay_sub_with_credit: false,
            auto_recharge: AutoRechargeRule {
                enabled: false,
                trigger_usd_micros: 5_000_000,
                topup_usd_micros: 25_000_000,
                disabled_reason: None,
            },
            invoices: Vec::new(),
            rail_availability: Vec::new(),
            hosted_gateway_ready: None,
            hosted_models_count: 0,
            free_daily_requests_used: 0,
            free_daily_requests_limit: 0,
            selected_topup_micros: TOPUP_PRESETS_MICROS[1],
            custom_topup_mode: false,
            custom_topup_input: String::new(),
            last_checkout: None,
            active_qr_checkout: None,
            pending_external_checkout_order_id: None,
            qr_poll_generation: 0,
            last_portal_url: None,
            redeem_code_input: String::new(),
            last_redeem_notice: None,
            api_keys: Vec::new(),
            new_key_name: "Desktop CLI Key".to_string(),
            new_key_account_kind: ApiKeyAccountKind::Personal,
            new_key_permission: ApiKeyPermissionLevel::Restricted,
            new_key_scopes: vec![
                ApiKeyResourceScope::ModelsRead,
                ApiKeyResourceScope::ModelsRequest,
                ApiKeyResourceScope::UsageRead,
            ],
            new_key_expires_days: Some(90),
            created_secret_once: None,
            budgets: Vec::new(),
            new_budget_name: "Monthly Spend Cap".to_string(),
            new_budget_audience: BudgetAudienceType::Workspace,
            new_budget_scope: BudgetScope::Combined,
            new_budget_per: BudgetPer::Set,
            new_budget_coverage: BudgetCoverage::All,
            new_budget_limit_input: "50".to_string(),
            last_exported_csv_rows: None,
            active_field: BillingInputField::None,
            ime_preedit: None,
            billing_client: None,
            pending_events: Vec::new(),
        }
    }

    pub fn attach_billing_client(&mut self, client: BillingClient) {
        self.billing_client = Some(client);
    }

    pub fn has_billing_client(&self) -> bool {
        self.billing_client.is_some()
    }

    pub fn billing_client(&self) -> Option<&BillingClient> {
        self.billing_client.as_ref()
    }

    pub fn drain_pending_events(&mut self) -> Vec<BillingCenterEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Requests the host shell to open the live [`crate::views::UsageDialogView`].
    pub fn request_open_usage_dialog(&mut self, cx: &mut Context<Self>) {
        self.pending_events.push(BillingCenterEvent::OpenUsageDialog);
        cx.emit(BillingCenterEvent::OpenUsageDialog);
        cx.notify();
    }

    /// Returns committed text for the currently focused billing inline input field, if any.
    pub fn active_field_text(&self) -> Option<String> {
        match self.active_field {
            BillingInputField::None => None,
            BillingInputField::CustomTopUp => Some(self.custom_topup_input.clone()),
            BillingInputField::RedeemCode => Some(self.redeem_code_input.clone()),
            BillingInputField::NewKeyName => Some(self.new_key_name.clone()),
            BillingInputField::NewBudgetName => Some(self.new_budget_name.clone()),
            BillingInputField::NewBudgetLimit => Some(self.new_budget_limit_input.clone()),
        }
    }

    /// Appends committed characters to the active billing inline input field.
    pub fn push_field_text(&mut self, text: &str) {
        match self.active_field {
            BillingInputField::None => {}
            BillingInputField::CustomTopUp => {
                self.custom_topup_mode = true;
                for ch in text.chars() {
                    if ch.is_ascii_digit() || ch == '.' {
                        self.custom_topup_input.push(ch);
                    }
                }
                self.validation_error = None;
            }
            BillingInputField::RedeemCode => {
                for ch in text.chars() {
                    if !ch.is_control() {
                        self.redeem_code_input.push(ch);
                    }
                }
                self.validation_error = None;
            }
            BillingInputField::NewKeyName => {
                self.new_key_name.push_str(text);
                self.validation_error = None;
            }
            BillingInputField::NewBudgetName => {
                self.new_budget_name.push_str(text);
                self.validation_error = None;
            }
            BillingInputField::NewBudgetLimit => {
                for ch in text.chars() {
                    if ch.is_ascii_digit() || ch == '.' {
                        self.new_budget_limit_input.push(ch);
                    }
                }
                self.validation_error = None;
            }
        }
    }

    /// Deletes the trailing character from the active billing inline input field.
    pub fn backspace_field_text(&mut self) {
        match self.active_field {
            BillingInputField::None => {}
            BillingInputField::CustomTopUp => {
                self.custom_topup_input.pop();
            }
            BillingInputField::RedeemCode => {
                self.redeem_code_input.pop();
            }
            BillingInputField::NewKeyName => {
                self.new_key_name.pop();
            }
            BillingInputField::NewBudgetName => {
                self.new_budget_name.pop();
            }
            BillingInputField::NewBudgetLimit => {
                self.new_budget_limit_input.pop();
            }
        }
    }

    /// Clears the active billing inline input field text.
    pub fn clear_field_text(&mut self) {
        match self.active_field {
            BillingInputField::None => {}
            BillingInputField::CustomTopUp => self.custom_topup_input.clear(),
            BillingInputField::RedeemCode => self.redeem_code_input.clear(),
            BillingInputField::NewKeyName => self.new_key_name.clear(),
            BillingInputField::NewBudgetName => self.new_budget_name.clear(),
            BillingInputField::NewBudgetLimit => self.new_budget_limit_input.clear(),
        }
    }

    /// Handles non-character key navigation (`backspace`, `enter`, `escape`) for focused billing fields.
    pub fn handle_non_char_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.active_field == BillingInputField::None {
            return false;
        }
        match key {
            "backspace" => {
                self.backspace_field_text();
                cx.notify();
                true
            }
            "escape" => {
                self.active_field = BillingInputField::None;
                self.ime_preedit = None;
                cx.notify();
                true
            }
            "enter" => {
                match self.active_field {
                    BillingInputField::CustomTopUp => self.launch_credits_checkout(cx),
                    BillingInputField::RedeemCode => self.submit_redeem_code(cx),
                    BillingInputField::NewKeyName => self.submit_create_api_key(cx),
                    BillingInputField::NewBudgetName | BillingInputField::NewBudgetLimit => {
                        self.submit_create_budget(cx)
                    }
                    BillingInputField::None => {}
                }
                true
            }
            _ => false,
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn set_tab(&mut self, tab: BillingCenterTab) {
        self.active_tab = tab;
        self.active_field = BillingInputField::None;
        self.ime_preedit = None;
        self.validation_error = None;
    }

    pub fn select_plan(&mut self, plan: BillingPlanId) {
        self.selected_plan = plan;
        if plan == BillingPlanId::GoTeam && self.team_seat_count < GO_TEAM_MIN_SEATS {
            self.team_seat_count = GO_TEAM_MIN_SEATS;
        }
        self.validation_error = None;
    }

    pub fn set_team_seat_count(&mut self, seats: u32) {
        self.team_seat_count = seats.max(GO_TEAM_MIN_SEATS);
        self.validation_error = None;
    }

    pub fn select_payment_rail(&mut self, rail: BillingPaymentRail) {
        self.selected_rail = rail;
        self.currency = match rail {
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat => "CNY".to_string(),
            _ => "USD".to_string(),
        };
        // Alipay & WeChat Pay are one-time CNY time passes rather than recurring Stripe subscriptions.
        if matches!(rail, BillingPaymentRail::Alipay | BillingPaymentRail::Wechat)
            && self.selected_duration == BillingDurationChoice::MonthlyAutoRenew
        {
            self.selected_duration = BillingDurationChoice::Pass30Days;
        }
        self.validation_error = None;
    }

    pub fn select_duration(&mut self, duration: BillingDurationChoice) {
        // Prevent selecting recurring Stripe monthly auto-renew when Alipay/WeChat is active.
        if duration == BillingDurationChoice::MonthlyAutoRenew
            && matches!(
                self.selected_rail,
                BillingPaymentRail::Alipay | BillingPaymentRail::Wechat
            )
        {
            self.selected_rail = BillingPaymentRail::Stripe;
            self.currency = "USD".to_string();
        }
        self.selected_duration = duration;
        self.validation_error = None;
    }

    /// Returns `true` if the payment rail is configured (or if server rail telemetry has not yet loaded).
    pub fn is_rail_configured(&self, rail: BillingPaymentRail) -> bool {
        if self.rail_availability.is_empty() {
            return true;
        }
        self.rail_availability
            .iter()
            .find(|r| r.rail == rail)
            .map(|r| r.configured)
            .unwrap_or(true)
    }

    pub fn rail_availability_for(&self, rail: BillingPaymentRail) -> Option<&PaymentRailAvailability> {
        self.rail_availability.iter().find(|r| r.rail == rail)
    }

    /// Returns `true` when an external browser checkout (e.g. Stripe) or pending QR payment is awaiting confirmation.
    pub fn has_pending_external_checkout(&self) -> bool {
        self.pending_external_checkout_order_id.is_some()
            || self
                .active_qr_checkout
                .as_ref()
                .is_some_and(|q| q.status == QrCheckoutStatus::Pending)
    }

    /// Marks the active in-app QR or external browser checkout order as paid and stops polling.
    pub fn mark_active_checkout_paid(&mut self, order_id: &str) {
        let oid = order_id.trim();
        if self
            .pending_external_checkout_order_id
            .as_deref()
            .is_some_and(|cur| cur == oid)
        {
            self.pending_external_checkout_order_id = None;
        }
        if let Some(ref mut qr) = self.active_qr_checkout {
            if qr.order_id == oid {
                qr.status = QrCheckoutStatus::Paid;
                qr.status_detail = Some(
                    tr_str(
                        &self.language_id,
                        "支付成功！订阅方案与额度已实时到账。",
                        "Payment confirmed! Plan and credits are now live.",
                    )
                    .to_string(),
                );
                self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
            }
        }
    }

    /// Dismisses the active in-app QR payment card and invalidates any background polling loop.
    pub fn dismiss_active_qr_checkout(&mut self) {
        self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
        self.active_qr_checkout = None;
    }

    /// Activates the in-app QR checkout card when a [`CheckoutResponse`] includes `qr_code_url`.
    pub fn apply_qr_checkout_from_response(&mut self, resp: &CheckoutResponse) -> Option<u64> {
        let qr_url = resp
            .qr_code_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
        let gen_id = self.qr_poll_generation;
        if let Some(rate) = resp.cny_per_usd_fen.filter(|&r| r > 0) {
            self.cny_per_usd_fen = clamp_cny_per_usd_fen(rate);
        }
        self.active_qr_checkout = Some(ActiveQrCheckoutState {
            order_id: resp.order_id.clone(),
            rail: resp.rail,
            qr_code_url: qr_url.to_string(),
            checkout_url: resp.checkout_url.clone(),
            currency: resp.currency.clone(),
            total_micros: resp.total_micros,
            credited_usd_micros: resp.credited_usd_micros,
            cny_per_usd_fen: resp.cny_per_usd_fen,
            expires_at_ms: resp.expires_at_ms,
            status: QrCheckoutStatus::Pending,
            status_detail: None,
            poll_generation: gen_id,
        });
        Some(gen_id)
    }

    /// Marks the active pending QR checkout as [`QrCheckoutStatus::Expired`] and invalidates
    /// polling if its `expires_at_ms` deadline has passed (`expires_at_ms <= now_ms`).
    ///
    /// Returns `true` when the active QR checkout is expired (or already terminated / absent).
    pub fn expire_active_qr_if_deadline_passed(&mut self, now_ms: i64) -> bool {
        let is_zh = self.language_id.starts_with("zh");
        let Some(ref mut qr) = self.active_qr_checkout else {
            return true;
        };
        if qr.status != QrCheckoutStatus::Pending {
            return true;
        }
        if qr.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
            qr.status = QrCheckoutStatus::Expired;
            qr.status_detail = Some(if is_zh {
                "订单已过期，请重新下单。".to_string()
            } else {
                "Order expired — please create a new checkout order.".to_string()
            });
            self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
            return true;
        }
        false
    }

    /// Evaluates whether the background QR polling loop for `(order_id, poll_gen)` should
    /// continue at `now_ms`. Immediately marks expired orders and returns `false` when
    /// `expires_at_ms <= now_ms` instead of continuing until the tick cap.
    pub fn should_continue_qr_polling(
        &mut self,
        order_id: &str,
        poll_gen: u64,
        now_ms: i64,
    ) -> bool {
        if self.qr_poll_generation != poll_gen {
            return false;
        }
        let matches_pending = self
            .active_qr_checkout
            .as_ref()
            .is_some_and(|q| q.order_id == order_id && q.status == QrCheckoutStatus::Pending);
        if !matches_pending {
            return false;
        }
        !self.expire_active_qr_if_deadline_passed(now_ms)
    }

    /// Applies one polled [`OrderStatusResponse`] into `active_qr_checkout` at `now_ms`;
    /// returns `true` when the order reached a terminal state (`paid` / `expired` / `failed` /
    /// `cancelled` / `void`) or its `expires_at_ms` deadline has passed (`<= now_ms`).
    pub fn apply_order_status_poll_result_at(
        &mut self,
        resp: &OrderStatusResponse,
        now_ms: i64,
    ) -> bool {
        let is_zh = self.language_id.starts_with("zh");
        let status_lower = resp.status.trim().to_ascii_lowercase();
        let Some(ref mut qr) = self.active_qr_checkout else {
            return true;
        };
        if qr.order_id != resp.order_id {
            return true;
        }
        if let Some(credited) = resp.credited_usd_micros {
            qr.credited_usd_micros = Some(credited);
        }
        if let Some(exp) = resp.expires_at_ms {
            qr.expires_at_ms = Some(exp);
        }
        match status_lower.as_str() {
            "paid" | "succeeded" | "completed" => {
                qr.status = QrCheckoutStatus::Paid;
                qr.status_detail = Some(if is_zh {
                    "支付成功！订阅方案与预充额度已实时到账。".to_string()
                } else {
                    "Payment confirmed! Plan and credits are now active.".to_string()
                });
                self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
                true
            }
            "expired" => {
                qr.status = QrCheckoutStatus::Expired;
                qr.status_detail = Some(if is_zh {
                    "订单已过期，请重新下单。".to_string()
                } else {
                    "Order expired — please create a new checkout order.".to_string()
                });
                self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
                true
            }
            "failed" | "cancelled" | "canceled" | "void" => {
                qr.status = QrCheckoutStatus::Failed;
                qr.status_detail = Some(if is_zh {
                    format!("订单状态：{}，请重试或切换其他支付方式。", resp.status)
                } else {
                    format!(
                        "Order status: {} — please retry or pick another rail.",
                        resp.status
                    )
                });
                self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
                true
            }
            _ => {
                if qr.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
                    qr.status = QrCheckoutStatus::Expired;
                    qr.status_detail = Some(if is_zh {
                        "订单已过期，请重新下单。".to_string()
                    } else {
                        "Order expired — please create a new checkout order.".to_string()
                    });
                    self.qr_poll_generation = self.qr_poll_generation.wrapping_add(1);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Applies one polled [`OrderStatusResponse`] into `active_qr_checkout` using the current clock;
    /// returns `true` when the order reached a terminal state or expired.
    pub fn apply_order_status_poll_result(&mut self, resp: &OrderStatusResponse) -> bool {
        self.apply_order_status_poll_result_at(resp, chrono::Utc::now().timestamp_millis())
    }

    pub fn select_topup_preset(&mut self, amount_micros: i64) -> Result<(), String> {
        if amount_micros <= 0 {
            let msg = "Top-up preset must be positive".to_string();
            self.validation_error = Some(msg.clone());
            return Err(msg);
        }
        self.custom_topup_mode = false;
        self.selected_topup_micros = amount_micros;
        self.validation_error = None;
        Ok(())
    }

    pub fn set_custom_topup_input(&mut self, raw: impl Into<String>) {
        self.custom_topup_mode = true;
        self.custom_topup_input = raw.into();
        self.validation_error = None;
    }

    /// Resolves the active credit top-up amount in micro-dollars, enforcing positive validation.
    pub fn resolved_topup_micros(&self) -> Result<i64, String> {
        if self.custom_topup_mode {
            validate_topup_amount_usd(&self.custom_topup_input)
        } else if self.selected_topup_micros <= 0 {
            Err("Top-up amount must be greater than $0.00".to_string())
        } else {
            Ok(self.selected_topup_micros)
        }
    }

    /// Computes transparent `(subtotal_usd_micros, fee_usd_micros, total_usd_micros)` for the
    /// active top-up and selected payment rail.
    ///
    /// Stripe applies the pass-through `4.6% + $0.31` card processing fee; Alipay and WeChat Pay
    /// apply `$0.00` / `¥0.00` Stripe surcharge (matching `CheckoutQuote::for_credits`).
    pub fn topup_fee_preview(&self) -> Result<(i64, i64, i64), String> {
        let amount = self.resolved_topup_micros()?;
        let fee = if self.selected_rail == BillingPaymentRail::Stripe {
            calculate_topup_fee_micros(amount).map_err(|e| e.to_string())?
        } else {
            0
        };
        Ok((amount, fee, amount.saturating_add(fee)))
    }

    /// Computes the authoritative [`CheckoutQuote`] for the active credit top-up and payment rail,
    /// matching server-side [`CheckoutQuote::for_credits`].
    pub fn topup_checkout_quote(&self) -> Result<CheckoutQuote, String> {
        let amount = self.resolved_topup_micros()?;
        let rate = clamp_cny_per_usd_fen(if self.cny_per_usd_fen > 0 {
            self.cny_per_usd_fen
        } else {
            DEFAULT_CNY_PER_USD_FEN
        });
        CheckoutQuote::for_credits(amount, self.selected_rail, None, rate)
            .map_err(|e| e.to_string())
    }

    /// Formats the rail-aware credit top-up fee breakdown caption shown in the Credits card.
    pub fn topup_fee_caption(&self) -> String {
        let lang = &self.language_id;
        let is_cn_rail = matches!(
            self.selected_rail,
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat
        );
        if is_cn_rail {
            return match self.topup_checkout_quote() {
                Ok(quote) => {
                    let sub_usd = quote
                        .credited_usd_micros
                        .unwrap_or_else(|| self.resolved_topup_micros().unwrap_or(0));
                    let locked_rate = quote
                        .cny_per_usd_fen
                        .unwrap_or_else(|| clamp_cny_per_usd_fen(self.cny_per_usd_fen));
                    let cny_total_fen = quote
                        .cny_fen
                        .unwrap_or_else(|| usd_micros_to_cny_fen(sub_usd, locked_rate));
                    if lang.starts_with("zh") {
                        format!(
                            "到账 {} + 手续费 ¥0.00（免国际卡手续费）= {}（锁汇 1 USD = {}）",
                            format_usd_micros(sub_usd),
                            format_cny_fen(cny_total_fen),
                            format_cny_fen(locked_rate),
                        )
                    } else {
                        format!(
                            "Credits {} + fee $0.00 / ¥0.00 = {} (FX 1 USD = {})",
                            format_usd_micros(sub_usd),
                            format_cny_fen(cny_total_fen),
                            format_cny_fen(locked_rate),
                        )
                    }
                }
                Err(err) => err,
            };
        }
        match self.topup_fee_preview() {
            Ok((sub, fee, total)) if self.selected_rail == BillingPaymentRail::Stripe => format!(
                "{}: {} + {} (4.6% + $0.31) = {}",
                tr_str(lang, "透明手续费明细", "Transparent fee breakdown"),
                format_usd_micros(sub),
                format_usd_micros(fee),
                format_usd_micros(total),
            ),
            Ok((sub, fee, total)) => format!(
                "{}: {} + {} = {}",
                tr_str(lang, "实付明细", "Charge breakdown"),
                format_usd_micros(sub),
                format_usd_micros(fee),
                format_usd_micros(total),
            ),
            Err(err) => err,
        }
    }

    /// Applies live `GET /api/v1/billing/summary` state into the Billing Center.
    pub fn apply_summary(&mut self, summary: BillingSummary) {
        self.workspace_id = summary.workspace_id.clone();
        self.workspace_name = summary.workspace_name.clone();
        self.current_plan = summary.plan_tier;
        if summary.cny_per_usd_fen > 0 {
            self.cny_per_usd_fen = clamp_cny_per_usd_fen(summary.cny_per_usd_fen);
        }
        self.hosted_gateway_ready = Some(summary.hosted_gateway_ready);
        self.hosted_models_count = summary.hosted_models_count;
        self.free_daily_requests_used = summary.free_daily_requests_used;
        self.free_daily_requests_limit = summary.free_daily_requests_limit;
        if !summary.available_rails.is_empty() {
            self.rail_availability = summary.available_rails.clone();
            // Auto-select the first configured checkout rail if the active selection is unconfigured.
            if !self.is_rail_configured(self.selected_rail) {
                if let Some(first_ok) = self.rail_availability.iter().find(|r| {
                    r.configured
                        && matches!(
                            r.rail,
                            BillingPaymentRail::Stripe
                                | BillingPaymentRail::Alipay
                                | BillingPaymentRail::Wechat
                        )
                }) {
                    self.select_payment_rail(first_ok.rail);
                }
            }
        }
        self.currency = match self.selected_rail {
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat => "CNY".to_string(),
            _ => "USD".to_string(),
        };
        self.credit_balance_micros = summary.credit_balance_micros;
        self.extra_usage_enabled = summary.extra_usage_enabled;
        self.pay_sub_with_credit = summary.pay_sub_with_credit;
        if let Some(ref rule) = summary.auto_recharge {
            self.auto_recharge = rule.clone();
        }
        self.invoices = summary.invoices.clone();
        // If any pending external/QR checkout invoice has transitioned to `paid`, clear pending state cleanly.
        for inv in &summary.invoices {
            if inv.status.eq_ignore_ascii_case("paid") {
                if let Some(ref oid) = inv.order_id {
                    self.mark_active_checkout_paid(oid);
                }
            }
        }
        if !summary.catalog.is_empty() {
            self.catalog = summary.catalog.clone();
        }
        self.pending_events.push(BillingCenterEvent::SummaryUpdated {
            plan_tier: summary.plan_tier,
            credit_balance_micros: summary.credit_balance_micros,
            extra_usage_enabled: summary.extra_usage_enabled,
        });
        self.summary = Some(summary);
        self.is_loading = false;
    }

    /// Applies live `GET /api/v1/billing/plans` catalog entries.
    pub fn apply_plans(&mut self, plans: BillingPlansCatalogResponse) {
        if !plans.plans.is_empty() {
            self.catalog = plans.plans;
        }
    }

    /// Replaces the API key list, stripping any raw secret so only masked `key_prefix` is retained.
    pub fn apply_api_keys(&mut self, keys: Vec<ScopedApiKey>) {
        self.api_keys = keys
            .into_iter()
            .map(|mut key| {
                key.secret_once = None;
                key
            })
            .collect();
    }

    /// Records a newly created `fb_sk_*` API key: displays `secret_once` ONE time in
    /// `created_secret_once` while storing ONLY the masked `key_prefix` metadata in `api_keys`.
    pub fn record_created_api_key(&mut self, mut created: ScopedApiKey) {
        let one_time_secret = created.secret_once.take();
        if let Some(secret) = one_time_secret {
            self.created_secret_once = Some(secret);
        }
        self.api_keys.retain(|k| k.key_id != created.key_id);
        self.api_keys.insert(0, created);
    }

    /// Explicitly clears the one-time API key secret banner so it can never be re-displayed.
    pub fn clear_created_secret(&mut self) -> Option<String> {
        let cleared = self.created_secret_once.take();
        self.created_secret_once = None;
        cleared
    }

    /// Applies live `GET /api/v1/billing/budgets` policies.
    pub fn apply_budgets(&mut self, budgets: Vec<BudgetPolicy>) {
        self.budgets = budgets;
    }

    /// Builds a validated [`CheckoutRequest`] for the selected plan & payment rail.
    pub fn build_subscription_checkout_request(&self) -> Result<CheckoutRequest, String> {
        if self.selected_plan == BillingPlanId::Free {
            return Err("Free tier does not require payment checkout".to_string());
        }
        if !self.is_rail_configured(self.selected_rail) {
            let note = self
                .rail_availability_for(self.selected_rail)
                .and_then(|r| r.note.as_deref())
                .filter(|s| !s.trim().is_empty());
            let is_zh = self.language_id.starts_with("zh");
            return Err(match note {
                Some(n) => format!("{n}"),
                None if is_zh => format!(
                    "{} 支付通道尚未在服务端配置，请切换其他可用通道或使用兑换码",
                    Self::rail_label(self.selected_rail, true)
                ),
                None => format!(
                    "{} is not configured on this server — select another rail or redeem a code",
                    Self::rail_label(self.selected_rail, false)
                ),
            });
        }
        let seats = if self.selected_plan == BillingPlanId::GoTeam {
            if self.team_seat_count < GO_TEAM_MIN_SEATS {
                return Err(format!(
                    "Fabushi Go Teams requires at least {GO_TEAM_MIN_SEATS} seats"
                ));
            }
            Some(self.team_seat_count)
        } else {
            Some(1)
        };
        let _ = subscription_price_usd_micros(self.selected_plan, seats.unwrap_or(1))
            .map_err(|e| e.to_string())?;
        Ok(CheckoutRequest {
            plan_id: Some(self.selected_plan),
            amount_usd_micros: None,
            seat_count: seats,
            rail: self.selected_rail,
            currency: Some(self.currency.clone()),
            success_url: None,
            cancel_url: None,
            idempotency_key: Some(format!("sub-{}", uuid::Uuid::new_v4())),
            duration_days: self.selected_duration.duration_days(),
        })
    }

    /// Builds a validated [`CheckoutRequest`] for credit top-up (`$10`/`$50`/`$100`/Custom).
    pub fn build_credits_checkout_request(&self) -> Result<CheckoutRequest, String> {
        if !self.is_rail_configured(self.selected_rail) {
            let is_zh = self.language_id.starts_with("zh");
            return Err(if is_zh {
                format!(
                    "{} 支付通道尚未在服务端配置，请切换其他可用通道",
                    Self::rail_label(self.selected_rail, true)
                )
            } else {
                format!(
                    "{} is not configured on this server — select another rail",
                    Self::rail_label(self.selected_rail, false)
                )
            });
        }
        let amount_micros = self.resolved_topup_micros()?;
        let _ = self.topup_checkout_quote()?;
        Ok(CheckoutRequest {
            plan_id: Some(BillingPlanId::Credits),
            amount_usd_micros: Some(amount_micros),
            seat_count: None,
            rail: self.selected_rail,
            currency: Some(self.currency.clone()),
            success_url: None,
            cancel_url: None,
            idempotency_key: Some(format!("cr-{}", uuid::Uuid::new_v4())),
            duration_days: None,
        })
    }

    /// Builds a validated [`CreateBudgetRequest`] from the current form fields.
    pub fn build_create_budget_request(&self) -> Result<CreateBudgetRequest, String> {
        let limit_micros = validate_budget_limit_usd(&self.new_budget_limit_input)?;
        let name = self.new_budget_name.trim();
        Ok(CreateBudgetRequest {
            name: (!name.is_empty()).then(|| name.to_string()),
            audience_type: self.new_budget_audience,
            audience_targets: Vec::new(),
            scope: Some(self.new_budget_scope),
            per: Some(self.new_budget_per),
            coverage: Some(self.new_budget_coverage),
            models: Vec::new(),
            vendors: Vec::new(),
            input_price_floor_micros: None,
            monthly_limit_micros: limit_micros,
            enabled: Some(true),
        })
    }

    /// Builds a validated [`CreateApiKeyRequest`] for a Personal or Service Account `fb_sk_*` key.
    pub fn build_create_api_key_request(&self) -> Result<CreateApiKeyRequest, String> {
        let name = self.new_key_name.trim();
        if name.is_empty() {
            return Err("API key name cannot be empty".to_string());
        }
        let scopes = match self.new_key_permission {
            ApiKeyPermissionLevel::All => Vec::new(),
            ApiKeyPermissionLevel::ReadOnly => vec![
                ApiKeyResourceScope::ModelsRead,
                ApiKeyResourceScope::UsageRead,
            ],
            ApiKeyPermissionLevel::Restricted => {
                if self.new_key_scopes.is_empty() {
                    return Err("Select at least one scope for a Restricted API key".to_string());
                }
                self.new_key_scopes.clone()
            }
        };
        Ok(CreateApiKeyRequest {
            name: name.to_string(),
            account_kind: Some(self.new_key_account_kind),
            permission_level: Some(self.new_key_permission),
            scopes,
            expires_in_days: self.new_key_expires_days,
            expires_at_ms: None,
        })
    }

    /// Fetches `/api/v1/billing/summary`, `/plans`, `/api-keys`, and `/budgets` live.
    pub fn refresh_from_server(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "请先登录以加载实时账单与订阅数据",
                    "Sign in to load live Fabushi billing and subscription data",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        self.is_loading = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let summary_res = client.get_summary().await;
            let plans_res = client.get_plans().await;
            let keys_res = client.list_api_keys().await;
            let budgets_res = client.list_budgets().await;
            let _ = weak.update(app, |this, cx| {
                this.is_loading = false;
                match summary_res {
                    Ok(summary) => {
                        this.apply_summary(summary);
                        this.status_message = None;
                    }
                    Err(err) => {
                        this.status_message = Some(format!("Billing refresh failed: {err}"));
                    }
                }
                if let Ok(plans) = plans_res {
                    this.apply_plans(plans);
                }
                if let Ok(keys) = keys_res {
                    this.apply_api_keys(keys.api_keys);
                }
                if let Ok(budgets) = budgets_res {
                    this.apply_budgets(budgets.budgets);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Launches Stripe / Alipay / WeChat checkout for the selected subscription plan.
    pub fn launch_subscription_checkout(&mut self, cx: &mut Context<Self>) {
        let req = match self.build_subscription_checkout_request() {
            Ok(req) => req,
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Billing client not authenticated".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.checkout_subscription(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                this.handle_checkout_result(res, cx);
            });
        })
        .detach();
    }

    /// Launches Stripe / Alipay / WeChat credit top-up checkout (`$10`/`$50`/`$100`/Custom).
    pub fn launch_credits_checkout(&mut self, cx: &mut Context<Self>) {
        let req = match self.build_credits_checkout_request() {
            Ok(req) => req,
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Billing client not authenticated".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.checkout_credits(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                this.handle_checkout_result(res, cx);
            });
        })
        .detach();
    }

    /// Activates the in-app QR checkout card for `resp` and begins automatic 2-second settlement
    /// polling against `GET /api/v1/billing/orders/{order_id}` until paid, expired, or dismissed.
    pub fn activate_qr_checkout_and_poll(
        &mut self,
        resp: CheckoutResponse,
        cx: &mut Context<Self>,
    ) {
        self.pending_external_checkout_order_id = None;
        let order_id = resp.order_id.clone();
        if let Some(gen_id) = self.apply_qr_checkout_from_response(&resp) {
            self.last_checkout = Some(resp);
            self.start_qr_order_polling(order_id, gen_id, cx);
        }
        cx.notify();
    }

    /// Spawns a generation-fenced 2-second polling task calling `GET /api/v1/billing/orders/{order_id}`.
    pub fn start_qr_order_polling(
        &mut self,
        order_id: String,
        poll_gen: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.billing_client.clone() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            // Poll every 2 seconds up to 15 minutes (450 ticks), terminating immediately on
            // `expires_at_ms <= now_ms`, manual dismiss, or terminal status (`paid`/`expired`/`failed`/`cancelled`/`void`).
            for _ in 0..450u32 {
                let active_before_sleep = weak
                    .update(app, |this, cx| {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let active = this.should_continue_qr_polling(&order_id, poll_gen, now_ms);
                        if !active {
                            cx.notify();
                        }
                        active
                    })
                    .unwrap_or(false);
                if !active_before_sleep {
                    break;
                }
                app.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let still_active = weak
                    .update(app, |this, cx| {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let active = this.should_continue_qr_polling(&order_id, poll_gen, now_ms);
                        // Refresh UI countdown timer (or newly transitioned expired state) on every tick.
                        cx.notify();
                        active
                    })
                    .unwrap_or(false);
                if !still_active {
                    break;
                }
                match client.get_order_status(&order_id).await {
                    Ok(status_resp) => {
                        let done = weak
                            .update(app, |this, cx| {
                                if this.qr_poll_generation != poll_gen {
                                    return true;
                                }
                                let now_ms = chrono::Utc::now().timestamp_millis();
                                let terminal =
                                    this.apply_order_status_poll_result_at(&status_resp, now_ms);
                                if terminal
                                    && matches!(
                                        this.active_qr_checkout.as_ref().map(|q| q.status),
                                        Some(QrCheckoutStatus::Paid)
                                    )
                                {
                                    let msg = tr_str(
                                        &this.language_id,
                                        "支付成功！订阅方案与额度已实时到账",
                                        "Payment confirmed — plan and credits are live!",
                                    )
                                    .to_string();
                                    this.status_message = Some(msg.clone());
                                    this.pending_events
                                        .push(BillingCenterEvent::Toast(msg.clone()));
                                    cx.emit(BillingCenterEvent::Toast(msg));
                                    this.refresh_from_server(cx);
                                }
                                cx.notify();
                                terminal
                            })
                            .unwrap_or(true);
                        if done {
                            break;
                        }
                    }
                    Err(_) => {
                        // Transient network hiccup — next tick checks `expires_at_ms <= now_ms`
                        // before sleeping/polling again so expired orders never loop to 450 ticks.
                    }
                }
            }
        })
        .detach();
    }

    /// Triggers an immediate single status check for the active QR checkout order.
    pub fn poll_active_qr_order_now(&mut self, cx: &mut Context<Self>) {
        let Some((order_id, poll_gen)) = self
            .active_qr_checkout
            .as_ref()
            .map(|q| (q.order_id.clone(), q.poll_generation))
        else {
            return;
        };
        let Some(client) = self.billing_client.clone() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.get_order_status(&order_id).await;
            let _ = weak.update(app, |this, cx| {
                if this.qr_poll_generation != poll_gen {
                    return;
                }
                match res {
                    Ok(status_resp) => {
                        let terminal = this.apply_order_status_poll_result(&status_resp);
                        if terminal
                            && matches!(
                                this.active_qr_checkout.as_ref().map(|q| q.status),
                                Some(QrCheckoutStatus::Paid)
                            )
                        {
                            let msg = tr_str(
                                &this.language_id,
                                "支付成功！订阅方案与额度已实时到账",
                                "Payment confirmed — plan and credits are live!",
                            )
                            .to_string();
                            this.status_message = Some(msg.clone());
                            this.pending_events
                                .push(BillingCenterEvent::Toast(msg.clone()));
                            cx.emit(BillingCenterEvent::Toast(msg));
                            this.refresh_from_server(cx);
                        } else if !terminal {
                            this.status_message = Some(
                                tr_str(
                                    &this.language_id,
                                    "订单尚未完成支付，请扫码后稍候…",
                                    "Payment still pending — complete scan on your phone…",
                                )
                                .to_string(),
                            );
                        }
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Order status check failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_checkout_result(
        &mut self,
        res: Result<CheckoutResponse, gpui_telegram_client::BillingClientError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(resp) => {
                let has_qr = resp
                    .qr_code_url
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                if has_qr {
                    self.pending_external_checkout_order_id = None;
                    if let Some(gen_id) = self.apply_qr_checkout_from_response(&resp) {
                        self.start_qr_order_polling(resp.order_id.clone(), gen_id, cx);
                    }
                } else if let Some(url) = resp.checkout_url.as_deref() {
                    self.active_qr_checkout = None;
                    self.pending_external_checkout_order_id = Some(resp.order_id.clone());
                    Self::maybe_open_browser_url(url);
                }
                let ev = BillingCenterEvent::CheckoutCreated {
                    order_id: resp.order_id.clone(),
                    rail: resp.rail,
                    checkout_url: resp.checkout_url.clone(),
                    qr_code_url: resp.qr_code_url.clone(),
                };
                let is_zh = self.language_id.starts_with("zh");
                let total_display = format_currency_micros(resp.total_micros, &resp.currency);
                self.status_message = Some(if has_qr {
                    if is_zh {
                        format!(
                            "已生成 {} 收款二维码（订单 {}，金额 {}），请使用手机扫码支付",
                            Self::rail_label(resp.rail, true),
                            resp.order_id,
                            total_display
                        )
                    } else {
                        format!(
                            "{} QR code ready (order {}, total {}) — scan in-app to pay",
                            Self::rail_label(resp.rail, false),
                            resp.order_id,
                            total_display
                        )
                    }
                } else if is_zh {
                    format!(
                        "已创建 {} 支付订单 {}（总计 {}），请在浏览器完成支付",
                        Self::rail_label(resp.rail, true),
                        resp.order_id,
                        total_display
                    )
                } else {
                    format!(
                        "Checkout {} created via {} (total {})",
                        resp.order_id, resp.rail, total_display
                    )
                });
                self.last_checkout = Some(resp);
                self.pending_events.push(ev.clone());
                cx.emit(ev);
            }
            Err(err) => {
                self.validation_error = Some(format!("Checkout failed: {err}"));
            }
        }
        cx.notify();
    }

    /// Opens the hosted self-service Billing Portal (`POST /api/v1/billing/portal`).
    pub fn open_billing_portal(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to open the Billing Portal".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.create_billing_portal().await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(portal) => {
                        Self::maybe_open_browser_url(&portal.url);
                        this.last_portal_url = Some(portal.url.clone());
                        this.status_message = Some("Opened self-service Billing Portal".to_string());
                        let ev = BillingCenterEvent::PortalOpened(portal.url);
                        this.pending_events.push(ev.clone());
                        cx.emit(ev);
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Billing portal error: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles Extra Usage credit overflow (`POST /api/v1/billing/extra-usage`).
    pub fn toggle_extra_usage(&mut self, cx: &mut Context<Self>) {
        let target = !self.extra_usage_enabled;
        let Some(client) = self.billing_client.clone() else {
            self.extra_usage_enabled = target;
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.set_extra_usage(target).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        this.extra_usage_enabled = resp.extra_usage_enabled;
                        this.status_message = Some(if resp.extra_usage_enabled {
                            "Extra Usage credit overflow enabled".to_string()
                        } else {
                            "Extra Usage credit overflow disabled".to_string()
                        });
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Extra Usage update failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Activates or renews the selected plan using workspace Credit Balance (`POST /api/v1/billing/subscription/pay-with-credit`).
    pub fn submit_pay_with_credit(&mut self, cx: &mut Context<Self>) {
        let plan_id = if self.selected_plan.is_go_plan() {
            self.selected_plan
        } else {
            BillingPlanId::Go
        };
        let req = PaySubscriptionWithCreditRequest {
            plan_id,
            seat_count: (plan_id == BillingPlanId::GoTeam).then_some(self.team_seat_count),
        };
        let Some(client) = self.billing_client.clone() else {
            self.pay_sub_with_credit = !self.pay_sub_with_credit;
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.pay_subscription_with_credit(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        this.pay_sub_with_credit = true;
                        this.current_plan = resp.subscription.plan_id;
                        this.credit_balance_micros = resp.credit_balance_micros;
                        this.status_message = Some(format!(
                            "Pay-with-Credit active on {} (remaining balance {})",
                            resp.subscription.plan_id,
                            format_usd_micros(resp.credit_balance_micros)
                        ));
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Pay-with-Credit failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves Auto-Recharge rule (`PUT /api/v1/billing/auto-recharge`) after validating positive amounts.
    pub fn toggle_and_save_auto_recharge(&mut self, cx: &mut Context<Self>) {
        let mut next = self.auto_recharge.clone();
        next.enabled = !next.enabled;
        if let Err(err) = validate_auto_recharge_rule(&next) {
            self.validation_error = Some(err);
            cx.notify();
            return;
        }
        let Some(client) = self.billing_client.clone() else {
            self.auto_recharge = next;
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.update_auto_recharge(&next).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        this.auto_recharge = resp.auto_recharge;
                        this.status_message = Some(if this.auto_recharge.enabled {
                            "Auto-Recharge enabled".to_string()
                        } else {
                            "Auto-Recharge disabled".to_string()
                        });
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Auto-Recharge update failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Cancels the active subscription at period end (`POST /api/v1/billing/subscription/cancel`).
    pub fn cancel_subscription_at_period_end(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to manage subscription cancellation".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.cancel_subscription(Some(false)).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        this.status_message = Some(format!(
                            "Subscription {} scheduled to cancel at period end",
                            resp.subscription.plan_id
                        ));
                        this.refresh_from_server(cx);
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Cancel subscription failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Submits a promotional or gift redeem code (`POST /api/v1/billing/redeem`).
    pub fn submit_redeem_code(&mut self, cx: &mut Context<Self>) {
        let code = self.redeem_code_input.trim().to_string();
        if code.is_empty() {
            self.validation_error = Some("Enter a redeem code before submitting".to_string());
            cx.notify();
            return;
        }
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to redeem promotional codes".to_string());
            cx.notify();
            return;
        };
        let req = RedeemCodeRequest { code };
        self.is_submitting = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.redeem_code(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        this.redeem_code_input.clear();
                        this.credit_balance_micros = resp.new_credit_balance_micros;
                        if let Some(plan) = resp.granted_plan {
                            this.current_plan = plan;
                        }
                        this.last_redeem_notice = Some(format!(
                            "Redeemed {} (+{} days, +{} credits)",
                            resp.code,
                            resp.granted_days,
                            format_usd_micros(resp.granted_credit_micros)
                        ));
                        this.refresh_from_server(cx);
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Redeem failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Creates a new scoped `fb_sk_*` API key (`POST /api/v1/billing/api-keys`).
    pub fn submit_create_api_key(&mut self, cx: &mut Context<Self>) {
        let req = match self.build_create_api_key_request() {
            Ok(req) => req,
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to create workspace API keys".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.create_api_key(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(created) => {
                        this.record_created_api_key(created);
                        this.status_message = Some(
                            "API key created — copy secret now; it will not be shown again."
                                .to_string(),
                        );
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Create API key failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Revokes an existing `fb_sk_*` API key (`DELETE /api/v1/billing/api-keys/{key_id}`).
    pub fn submit_revoke_api_key(&mut self, key_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to revoke API keys".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.revoke_api_key(&key_id).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(resp) => {
                        if let Some(k) = this.api_keys.iter_mut().find(|k| k.key_id == resp.key_id) {
                            k.revoked_at_ms = Some(resp.revoked_at_ms);
                        }
                        this.status_message = Some(format!("API key {} revoked", resp.key_id));
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Revoke API key failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Creates a new workspace monthly USD budget (`POST /api/v1/billing/budgets`).
    pub fn submit_create_budget(&mut self, cx: &mut Context<Self>) {
        let req = match self.build_create_budget_request() {
            Ok(req) => req,
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.billing_client.clone() else {
            self.validation_error = Some("Sign in to create workspace budgets".to_string());
            cx.notify();
            return;
        };
        self.is_submitting = true;
        self.validation_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.create_budget(&req).await;
            let _ = weak.update(app, |this, cx| {
                this.is_submitting = false;
                match res {
                    Ok(policy) => {
                        this.budgets.insert(0, policy);
                        this.status_message = Some("Workspace monthly budget created".to_string());
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Create budget failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles `enabled` on an existing budget policy (`PATCH /api/v1/billing/budgets/{id}`).
    pub fn submit_toggle_budget(
        &mut self,
        policy_id: String,
        next_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.billing_client.clone() else {
            return;
        };
        let patch = PatchBudgetRequest {
            enabled: Some(next_enabled),
            ..Default::default()
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.patch_budget(&policy_id, &patch).await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(updated) => {
                        if let Some(slot) = this
                            .budgets
                            .iter_mut()
                            .find(|b| b.policy_id == updated.policy_id)
                        {
                            *slot = updated;
                        }
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Update budget failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Deletes a workspace budget policy (`DELETE /api/v1/billing/budgets/{id}`).
    pub fn submit_delete_budget(&mut self, policy_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.delete_budget(&policy_id).await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(resp) => {
                        this.budgets.retain(|b| b.policy_id != resp.policy_id);
                        this.status_message = Some(format!("Budget {} removed", resp.policy_id));
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Delete budget failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Exports 30-day workspace usage CSV (`GET /api/v1/billing/usage/export?days=30&format=csv`).
    pub fn export_usage_csv_30d(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.export_usage_csv(30).await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(csv) => {
                        let rows = csv.lines().count().saturating_sub(1);
                        this.last_exported_csv_rows = Some(rows);
                        this.status_message = Some(format!("Exported {rows} usage rows (CSV)"));
                        let ev = BillingCenterEvent::CopyToClipboard(csv);
                        this.pending_events.push(ev.clone());
                        cx.emit(ev);
                    }
                    Err(err) => {
                        this.validation_error = Some(format!("Usage CSV export failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn maybe_open_browser_url(raw_url: &str) {
        if cfg!(test) {
            return;
        }
        if let Ok(valid) = validate_external_browser_url(raw_url) {
            let _ = open_external_url_in_system_browser(&valid);
        }
    }

    fn plan_display_name(plan_id: BillingPlanId) -> &'static str {
        match plan_id {
            BillingPlanId::Free => "Free",
            BillingPlanId::Go => "Go",
            BillingPlanId::GoPlus => "Go Plus",
            BillingPlanId::GoTeam => "Go Teams",
            BillingPlanId::Credits => "Credits",
        }
    }

    fn rail_label(rail: BillingPaymentRail, is_zh: bool) -> &'static str {
        match (rail, is_zh) {
            (BillingPaymentRail::Stripe, true) => "Stripe 国际卡",
            (BillingPaymentRail::Stripe, false) => "Stripe",
            (BillingPaymentRail::Alipay, true) => "支付宝 Alipay",
            (BillingPaymentRail::Alipay, false) => "Alipay",
            (BillingPaymentRail::Wechat, true) => "微信支付 WeChat",
            (BillingPaymentRail::Wechat, false) => "WeChat Pay",
            (BillingPaymentRail::Credit, true) => "余额抵扣",
            (BillingPaymentRail::Credit, false) => "Credit Balance",
            _ => "Other",
        }
    }

    /// Reusable Fabushi plan cards renderer shared by `SettingsBillingSections` and `SettingsPremiumSections`.
    pub fn render_plan_cards_with<V: 'static>(
        &self,
        cx: &mut Context<V>,
        on_select_plan: impl Fn(&mut V, BillingPlanId, &mut Context<V>) + Clone + 'static,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let use_cny = matches!(
            self.selected_rail,
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat
        );
        let plans: Vec<PlanCatalogEntry> = self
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
            .collect();

        div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(10.0))
            .children(plans.into_iter().map(|entry| {
                let plan_id = entry.plan_id;
                let is_current = plan_id == self.current_plan;
                let is_selected = plan_id == self.selected_plan;
                let title = Self::plan_display_name(plan_id);
                let on_select = on_select_plan.clone();
                let price_label = if entry.monthly_usd_micros == 0 {
                    if is_zh { "免费".to_string() } else { "$0/mo".to_string() }
                } else {
                    let (usd_micros, cny_fen) =
                        self.selected_duration.price_for_plan(&entry, self.team_seat_count);
                    let suffix = match (self.selected_duration, is_zh) {
                        (BillingDurationChoice::MonthlyAutoRenew, true) => {
                            if entry.per_seat { "/月 (合计)" } else { "/月" }
                        }
                        (BillingDurationChoice::MonthlyAutoRenew, false) => {
                            if entry.per_seat { "/mo (total)" } else { "/mo" }
                        }
                        (BillingDurationChoice::Pass30Days, true) => " / 30天",
                        (BillingDurationChoice::Pass30Days, false) => " / 30d",
                        (BillingDurationChoice::Pass90Days, true) => " / 90天",
                        (BillingDurationChoice::Pass90Days, false) => " / 90d",
                        (BillingDurationChoice::Pass365Days, true) => " / 365天",
                        (BillingDurationChoice::Pass365Days, false) => " / 365d",
                    };
                    if use_cny {
                        format!("{}{suffix}", format_cny_fen(cny_fen))
                    } else {
                        format!("{}{suffix}", format_usd_micros(usd_micros))
                    }
                };
                let summary_line = entry
                    .features
                    .first()
                    .cloned()
                    .unwrap_or_else(|| format!("{} models", entry.included_models.len()));
                div()
                    .flex_1()
                    .p(px(14.0))
                    .rounded(px(12.0))
                    .bg(if is_selected { ob.bg_control_hover() } else { settings_card_bg(pal) })
                    .border_1()
                    .border_color(if is_selected {
                        ob.text_primary()
                    } else {
                        ob.frame_card_border()
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_select(this, plan_id, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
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
                                            .child(title),
                                    )
                                    .when(is_current, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(6.0))
                                                .bg(ob.bg_control())
                                                .text_size(px(pal.scaled_px(10.5)))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ob.success())
                                                .child(tr_str(&self.language_id, "当前", "Active")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(15.0)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(price_label),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(11.5)))
                                    .text_color(ob.text_muted())
                                    .child(summary_line),
                            ),
                    )
            }))
            .into_any_element()
    }

    fn render_plan_cards(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_plan_cards_with(cx, |this, plan_id, cx| {
            this.select_plan(plan_id);
            cx.notify();
        })
    }

    /// Reusable payment rail selector (Stripe / Alipay / WeChat Pay) with honest availability badges.
    pub fn render_rail_selector_with<V: 'static>(
        &self,
        cx: &mut Context<V>,
        on_select_rail: impl Fn(&mut V, BillingPaymentRail, &mut Context<V>) + Clone + 'static,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let rails = [
            BillingPaymentRail::Stripe,
            BillingPaymentRail::Alipay,
            BillingPaymentRail::Wechat,
        ];
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .children(rails.into_iter().map(|rail| {
                let active = self.selected_rail == rail;
                let configured = self.is_rail_configured(rail);
                let on_rail = on_select_rail.clone();
                div()
                    .px(px(11.0))
                    .py(px(6.5))
                    .rounded(px(8.0))
                    .bg(if active && configured {
                        ob.surface_light()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if active {
                        ob.text_primary()
                    } else {
                        ob.border_hairline()
                    })
                    .opacity(if configured { 1.0 } else { 0.58 })
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_rail(this, rail, cx);
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.0)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if active && configured {
                                ob.text_on_light()
                            } else {
                                ob.text_primary()
                            })
                            .child(Self::rail_label(rail, is_zh)),
                    )
                    .when(!configured, |el| {
                        el.child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16))
                                .text_size(px(pal.scaled_px(9.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xF59E0B))
                                .child(if is_zh { "未配置" } else { "Unconfigured" }),
                        )
                    })
            }))
            .into_any_element()
    }

    fn render_rail_selector(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_rail_selector_with(cx, |this, rail, cx| {
            this.select_payment_rail(rail);
            cx.notify();
        })
    }

    /// Renders the billing duration selector (`包月订阅` vs `30 天卡` / `90 天季卡 (-5%)` / `365 天年卡 (-15%)`).
    fn render_duration_selector(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let is_cn_rail = matches!(
            self.selected_rail,
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat
        );
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(11.5)))
                            .text_color(ob.text_muted())
                            .child(if is_zh { "计费周期：" } else { "Duration:" }),
                    )
                    .children(BillingDurationChoice::ALL.into_iter().map(|choice| {
                        let active = self.selected_duration == choice;
                        let muted = is_cn_rail && choice == BillingDurationChoice::MonthlyAutoRenew;
                        div()
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(7.0))
                            .bg(if active {
                                ob.surface_light()
                            } else {
                                ob.bg_control()
                            })
                            .border_1()
                            .border_color(if active {
                                ob.text_primary()
                            } else {
                                ob.border_hairline()
                            })
                            .opacity(if muted { 0.55 } else { 1.0 })
                            .text_size(px(pal.scaled_px(11.5)))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active {
                                ob.text_on_light()
                            } else {
                                ob.text_primary()
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.select_duration(choice);
                                    cx.notify();
                                }),
                            )
                            .child(choice.label(is_zh))
                    })),
            )
            .child(
                div()
                    .text_size(px(pal.scaled_px(11.0)))
                    .text_color(ob.text_muted())
                    .child(if is_cn_rail {
                        if is_zh {
                            format!(
                                "支付宝/微信支持一次性时长卡 · 锁汇 1 USD = {}",
                                format_cny_fen(self.cny_per_usd_fen)
                            )
                        } else {
                            format!(
                                "One-time CNY passes · FX 1 USD = {}",
                                format_cny_fen(self.cny_per_usd_fen)
                            )
                        }
                    } else if is_zh {
                        "Stripe 支持自动续费包月或一次性时长卡".to_string()
                    } else {
                        "Stripe supports monthly auto-renew or one-time passes".to_string()
                    }),
            )
            .into_any_element()
    }

    /// Renders honest hosted-gateway readiness warning and Free-tier daily fair-use progress strip.
    fn render_hosted_gateway_status_strip(&self) -> Option<AnyElement> {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        if self.hosted_gateway_ready == Some(false) {
            return Some(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(0xD97706, 0.14))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.40))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF59E0B))
                            .child(if is_zh {
                                "托管推理网关尚未配置上游 API Key"
                            } else {
                                "Hosted Inference Gateway Not Configured"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(11.5)))
                            .text_color(ob.text_secondary())
                            .child(if is_zh {
                                "当前服务器尚未配置任何托管推理上游密钥，云端模型暂不可调用；请联系管理员配置或使用自有服务商。"
                            } else {
                                "This server has no hosted upstream inference keys configured yet. Contact your admin or use a personal provider."
                            }),
                    )
                    .into_any_element(),
            );
        }
        if self.current_plan == BillingPlanId::Free && self.free_daily_requests_limit > 0 {
            let pct = ((self.free_daily_requests_used as f32)
                / (self.free_daily_requests_limit as f32))
                .clamp(0.0, 1.0);
            let bar_col = if pct >= 0.9 {
                ob.danger()
            } else if pct >= 0.7 {
                ob.warning()
            } else {
                ob.success()
            };
            return Some(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.frame_card_border())
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh {
                                        "今日 Free 免费体验额度"
                                    } else {
                                        "Daily Free Fair-Use Allowance"
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(bar_col)
                                    .child(format!(
                                        "{} / {}",
                                        self.free_daily_requests_used,
                                        self.free_daily_requests_limit
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(5.0))
                            .rounded(px(99.0))
                            .bg(ob.bg_control())
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(pct))
                                    .rounded(px(99.0))
                                    .bg(bar_col),
                            ),
                    )
                    .into_any_element(),
            );
        }
        None
    }

    /// Renders the left-hand QR matrix card (or browser-open fallback card for oversized URLs
    /// such as >500-char Alipay `trade.page.pay` redirect links) without panicking or overflowing.
    fn render_billing_qr_visual(
        &self,
        qr: &ActiveQrCheckoutState,
        brand_hex: u32,
        badge_glyph: &str,
        browser_fallback_url: Option<String>,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match prepare_billing_qr_render_plan(&qr.qr_code_url) {
            BillingQrRenderPlan::Matrix {
                width,
                allow_center_badge: true,
                ..
            } if width <= 57 => crate::views::auth::AuthWizardView::render_qr_matrix_card(
                Some(&qr.qr_code_url),
                false,
                brand_hex,
                badge_glyph,
                if is_zh {
                    "正在生成收款码..."
                } else {
                    "Generating QR..."
                },
                if is_zh {
                    "请重新发起支付"
                } else {
                    "Create a new order"
                },
            ),
            BillingQrRenderPlan::Matrix {
                width,
                dark_modules,
                allow_center_badge,
            } => {
                // Bounded module sizing keeps medium URLs (up to 500 bytes) compact and scannable
                // without overflowing the modal card.
                let module_px = (156.0_f32 / (width.max(1) as f32)).clamp(2.0, 3.0);
                let grid_px = (width as f32) * module_px;
                let quiet_px = 10.0_f32;
                let card_px = grid_px + quiet_px * 2.0;

                let mut matrix_layer = div()
                    .relative()
                    .w(px(grid_px))
                    .h(px(grid_px))
                    .bg(rgb(0xFFFFFF));

                for y in 0..width {
                    let mut x = 0;
                    while x < width {
                        if dark_modules[y * width + x] {
                            let start_x = x;
                            while x < width && dark_modules[y * width + x] {
                                x += 1;
                            }
                            let span_w = ((x - start_x) as f32) * module_px;
                            matrix_layer = matrix_layer.child(
                                div()
                                    .absolute()
                                    .left(px((start_x as f32) * module_px))
                                    .top(px((y as f32) * module_px))
                                    .w(px(span_w))
                                    .h(px(module_px))
                                    .bg(rgb(0x000000)),
                            );
                        } else {
                            x += 1;
                        }
                    }
                }

                if allow_center_badge {
                    let badge_outer = 26.0_f32;
                    let badge_offset = (grid_px - badge_outer) * 0.5;
                    matrix_layer = matrix_layer.child(
                        div()
                            .absolute()
                            .left(px(badge_offset))
                            .top(px(badge_offset))
                            .w(px(badge_outer))
                            .h(px(badge_outer))
                            .rounded(px(6.0))
                            .bg(rgb(0xFFFFFF))
                            .p(px(2.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w_full()
                                    .h_full()
                                    .rounded(px(4.0))
                                    .bg(rgb(brand_hex))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(badge_glyph.to_string()),
                            ),
                    );
                }

                div()
                    .w(px(card_px))
                    .h(px(card_px))
                    .rounded(px(14.0))
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(hsla(0.0, 0.0, 0.0, 0.08))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(matrix_layer)
                    .into_any_element()
            }
            BillingQrRenderPlan::BrowserFallback { .. } => {
                let open_title = match qr.rail {
                    BillingPaymentRail::Alipay => {
                        if is_zh {
                            "在浏览器打开支付宝"
                        } else {
                            "Open Alipay in Browser"
                        }
                    }
                    BillingPaymentRail::Wechat => {
                        if is_zh {
                            "在浏览器打开微信支付"
                        } else {
                            "Open WeChat Pay"
                        }
                    }
                    _ => {
                        if is_zh {
                            "在浏览器打开支付页"
                        } else {
                            "Open Checkout in Browser"
                        }
                    }
                };
                let subtitle = if is_zh {
                    "点击打开或右侧复制链接"
                } else {
                    "Click to open or copy link"
                };
                let payload_for_copy = qr.qr_code_url.clone();
                let open_url = browser_fallback_url;

                div()
                    .id("settings-billing-qr-browser-fallback-card")
                    .w(px(176.0))
                    .h(px(176.0))
                    .p(px(14.0))
                    .rounded(px(14.0))
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(brand_hex, 0.35))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(ref url) = open_url {
                                Self::maybe_open_browser_url(url);
                            } else {
                                let ev = BillingCenterEvent::CopyToClipboard(
                                    payload_for_copy.clone(),
                                );
                                this.pending_events.push(ev.clone());
                                cx.emit(ev);
                                let toast = BillingCenterEvent::Toast(
                                    tr_str(
                                        &this.language_id,
                                        "已复制支付链接",
                                        "Copied payment link",
                                    )
                                    .to_string(),
                                );
                                this.pending_events.push(toast.clone());
                                cx.emit(toast);
                            }
                        }),
                    )
                    .child(
                        div()
                            .size(px(44.0))
                            .rounded(px(10.0))
                            .bg(rgb(brand_hex))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(badge_glyph.to_string()),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x0F172A))
                            .child(open_title),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0x64748B))
                            .child(subtitle),
                    )
                    .into_any_element()
            }
        }
    }

    /// Renders the in-app scannable Alipay / WeChat Pay QR payment modal card with real vector
    /// QR matrix (`AuthWizardView::render_qr_matrix_card` / bounded fallback), live countdown,
    /// and 2s poll status.
    fn render_active_qr_checkout_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let qr = self.active_qr_checkout.as_ref()?;
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let now_ms = chrono::Utc::now().timestamp_millis();

        let (brand_hex, badge_glyph, brand_title) = match qr.rail {
            BillingPaymentRail::Alipay => (
                0x1677FFu32,
                "支",
                if is_zh { "支付宝扫码支付" } else { "Scan with Alipay" },
            ),
            BillingPaymentRail::Wechat => (
                0x07C160u32,
                "微",
                if is_zh { "微信扫码支付" } else { "Scan with WeChat Pay" },
            ),
            _ => (
                pal.accent,
                "F",
                if is_zh { "扫码完成支付" } else { "Scan QR to Pay" },
            ),
        };

        let amount_display = format_currency_micros(qr.total_micros, &qr.currency);
        let credited_line = qr.credited_usd_micros.filter(|&c| c > 0).map(|usd| {
            let fx = qr.cny_per_usd_fen.unwrap_or(self.cny_per_usd_fen);
            if is_zh {
                format!(
                    "到账额度：{}（锁汇 1 USD = {}）",
                    format_usd_micros(usd),
                    format_cny_fen(fx)
                )
            } else {
                format!(
                    "Credits granted: {} (FX 1 USD = {})",
                    format_usd_micros(usd),
                    format_cny_fen(fx)
                )
            }
        });
        let countdown_text = format_qr_countdown(qr.expires_at_ms, now_ms, is_zh);
        let qr_link_for_copy = qr.qr_code_url.clone();
        let is_http_url = |u: &String| {
            let l = u.trim().to_ascii_lowercase();
            l.starts_with("https://") || l.starts_with("http://")
        };
        let browser_fallback_url = qr
            .checkout_url
            .clone()
            .filter(is_http_url)
            .or_else(|| Some(qr.qr_code_url.clone()).filter(is_http_url));

        let effective_status = if qr.status == QrCheckoutStatus::Pending
            && qr.expires_at_ms.is_some_and(|exp| exp <= now_ms)
        {
            QrCheckoutStatus::Expired
        } else {
            qr.status
        };

        let (status_text, status_color) = match effective_status {
            QrCheckoutStatus::Pending => (
                if is_zh {
                    "等待手机扫码支付…（每 2 秒自动检测）".to_string()
                } else {
                    "Waiting for phone scan… (auto-checking every 2s)".to_string()
                },
                rgb(brand_hex),
            ),
            QrCheckoutStatus::Paid => (
                qr.status_detail.clone().unwrap_or_else(|| {
                    if is_zh {
                        "支付成功！订阅与额度已实时到账 ✓".to_string()
                    } else {
                        "Payment confirmed! Plan & credits are live ✓".to_string()
                    }
                }),
                ob.success(),
            ),
            QrCheckoutStatus::Expired => (
                qr.status_detail.clone().unwrap_or_else(|| {
                    if is_zh {
                        "订单已过期，请重新下单。".to_string()
                    } else {
                        "Order expired — please create a new checkout order.".to_string()
                    }
                }),
                ob.warning(),
            ),
            QrCheckoutStatus::Failed => (
                qr.status_detail.clone().unwrap_or_else(|| {
                    if is_zh {
                        "支付未完成，请重试".to_string()
                    } else {
                        "Payment did not complete — please retry".to_string()
                    }
                }),
                ob.danger(),
            ),
        };

        let is_paid = effective_status == QrCheckoutStatus::Paid;
        let is_pending = effective_status == QrCheckoutStatus::Pending;

        let card_border = match effective_status {
            QrCheckoutStatus::Paid => ob.success(),
            QrCheckoutStatus::Expired => ob.warning(),
            QrCheckoutStatus::Failed => ob.danger(),
            QrCheckoutStatus::Pending => TdesktopThemePalette::rgba_with_alpha(brand_hex, 0.55),
        };

        let left_visual = match effective_status {
            QrCheckoutStatus::Paid => div()
                .w(px(176.0))
                .h(px(176.0))
                .rounded(px(12.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.14))
                .border_1()
                .border_color(ob.success())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(34.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.success())
                        .child("✓"),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.success())
                        .child(if is_zh { "支付成功" } else { "Paid" }),
                )
                .into_any_element(),
            QrCheckoutStatus::Expired => div()
                .w(px(176.0))
                .h(px(176.0))
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.14))
                .border_1()
                .border_color(ob.warning())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(30.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.warning())
                        .child("!"),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.warning())
                        .child(if is_zh { "订单已过期" } else { "Order Expired" }),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(if is_zh { "请重新下单" } else { "Please reorder" }),
                )
                .into_any_element(),
            QrCheckoutStatus::Failed => div()
                .w(px(176.0))
                .h(px(176.0))
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                .border_1()
                .border_color(ob.danger())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(30.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.danger())
                        .child("×"),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.danger())
                        .child(if is_zh { "支付未完成" } else { "Payment Failed" }),
                )
                .into_any_element(),
            QrCheckoutStatus::Pending => self.render_billing_qr_visual(
                qr,
                brand_hex,
                badge_glyph,
                browser_fallback_url.clone(),
                is_zh,
                cx,
            ),
        };

        Some(
            div()
                .id("settings-billing-qr-checkout-card")
                .w_full()
                .p(px(16.0))
                .rounded(px(12.0))
                .bg(ob.bg_surface_raised())
                .border_1()
                .border_color(card_border)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(18.0))
                .child(left_visual)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(15.0)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(brand_title),
                                )
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(18.0)))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(brand_hex))
                                        .child(amount_display),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(pal.scaled_px(11.5)))
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "{}: {} · {countdown_text}",
                                    if is_zh { "订单号" } else { "Order" },
                                    qr.order_id
                                )),
                        )
                        .when_some(credited_line, |el, line| {
                            el.child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(line),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(pal.scaled_px(12.0)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(status_color)
                                .child(status_text),
                        )
                        .child(
                            div()
                                .pt(px(4.0))
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .when(is_pending, |el| {
                                    el.child(
                                        div()
                                            .id("settings-billing-qr-check-btn")
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .bg(ob.surface_light())
                                            .text_size(px(pal.scaled_px(12.0)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_on_light())
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.poll_active_qr_order_now(cx);
                                                }),
                                            )
                                            .child(if is_zh { "检查支付状态" } else { "Check Status" }),
                                    )
                                    .child(
                                        div()
                                            .id("settings-billing-qr-copy-btn")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .text_size(px(pal.scaled_px(12.0)))
                                            .text_color(ob.text_primary())
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    let ev = BillingCenterEvent::CopyToClipboard(
                                                        qr_link_for_copy.clone(),
                                                    );
                                                    this.pending_events.push(ev.clone());
                                                    cx.emit(ev);
                                                    let toast = BillingCenterEvent::Toast(
                                                        tr_str(
                                                            &this.language_id,
                                                            "已复制支付二维码链接",
                                                            "Copied payment QR link",
                                                        )
                                                        .to_string(),
                                                    );
                                                    this.pending_events.push(toast.clone());
                                                    cx.emit(toast);
                                                }),
                                            )
                                            .child(if is_zh { "复制链接" } else { "Copy Link" }),
                                    )
                                })
                                .when_some(
                                    is_pending.then_some(browser_fallback_url).flatten(),
                                    |el, url| {
                                        el.child(
                                            div()
                                                .id("settings-billing-qr-open-browser-btn")
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(7.0))
                                                .bg(ob.bg_control())
                                                .text_size(px(pal.scaled_px(12.0)))
                                                .text_color(ob.text_primary())
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_, _, _, _| {
                                                        Self::maybe_open_browser_url(&url);
                                                    }),
                                                )
                                                .child(if is_zh { "浏览器打开" } else { "Open in Browser" }),
                                        )
                                    },
                                )
                                .child(
                                    div()
                                        .id("settings-billing-qr-close-btn")
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .bg(ob.bg_control())
                                        .text_size(px(pal.scaled_px(12.0)))
                                        .text_color(ob.text_secondary())
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.dismiss_active_qr_checkout();
                                                cx.notify();
                                            }),
                                        )
                                        .child(if is_paid {
                                            if is_zh { "完成" } else { "Done" }
                                        } else if is_zh {
                                            "关闭"
                                        } else {
                                            "Close"
                                        }),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Reusable top-up preset buttons (`$10` / `$50` / `$100` + optional Custom button).
    pub fn render_topup_presets_with<V: 'static>(
        &self,
        cx: &mut Context<V>,
        include_custom: bool,
        on_select_preset: impl Fn(&mut V, i64, &mut Context<V>) + Clone + 'static,
        on_select_custom: Option<impl Fn(&mut V, &mut Context<V>) + Clone + 'static>,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let mut row = div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .children(TOPUP_PRESETS_MICROS.into_iter().map(|amt| {
                let selected = !self.custom_topup_mode && self.selected_topup_micros == amt;
                let cb = on_select_preset.clone();
                div()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if selected { ob.surface_light() } else { ob.bg_control() })
                    .text_size(px(pal.scaled_px(12.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if selected { ob.text_on_light() } else { ob.text_primary() })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cb(this, amt, cx);
                        }),
                    )
                    .child(format_usd_micros(amt))
            }));
        if include_custom {
            let custom_selected = self.custom_topup_mode;
            let mut custom_btn = div()
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(if custom_selected {
                    ob.surface_light()
                } else {
                    ob.bg_control()
                })
                .text_size(px(pal.scaled_px(12.5)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if custom_selected {
                    ob.text_on_light()
                } else {
                    ob.text_primary()
                })
                .cursor_pointer();
            if let Some(cb) = on_select_custom {
                custom_btn = custom_btn.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cb(this, cx);
                    }),
                );
            }
            row = row.child(custom_btn.child(tr_str(lang, "自定义", "Custom")));
        }
        row.into_any_element()
    }

    /// Reusable live billing status rows shared by `SettingsPremiumSections` and `SettingsBillingSections`.
    pub fn render_overview_status_rows(&self, rail_control: AnyElement) -> Vec<AnyElement> {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let balance_display = format_usd_micros(self.credit_balance_micros);
        vec![
            settings_static_row(
                tr_str(lang, "工作区额度余额", "Workspace Credit Balance"),
                Some(tr_str(
                    lang,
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
                tr_str(lang, "超额用量 (Extra Usage)", "Extra Usage Overflow"),
                Some(tr_str(
                    lang,
                    "Go 窗口满载时自动使用预充额度续跑",
                    "Overflow seamlessly to prepaid credits when Go windows reach 100%",
                )),
                div()
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if self.extra_usage_enabled {
                        ob.success()
                    } else {
                        ob.text_muted()
                    })
                    .child(if self.extra_usage_enabled {
                        tr_str(lang, "已开启", "Enabled")
                    } else {
                        tr_str(lang, "已关闭", "Disabled")
                    }),
                pal,
            ),
            settings_static_row(
                tr_str(lang, "支付方式", "Payment Rail"),
                None,
                rail_control,
                pal,
            ),
        ]
    }

    fn render_inline_input(
        &self,
        field: BillingInputField,
        value: &str,
        placeholder: &str,
        width_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_focused = self.active_field == field;
        let preedit = if is_focused {
            self.ime_preedit.as_deref()
        } else {
            None
        };
        div()
            .w(px(width_px))
            .h(px(30.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(if is_focused {
                ob.text_primary()
            } else {
                ob.border_hairline()
            })
            .cursor_text()
            .flex()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.active_field = field;
                    if field == BillingInputField::CustomTopUp {
                        this.custom_topup_mode = true;
                    }
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                }),
            )
            .child(crate::components::ui::render_unified_single_line_input(
                value,
                preedit,
                placeholder,
                is_focused,
                false,
                false,
                12.0,
                crate::components::ui::ImeAnchorKey::SettingsField,
                &pal,
            ))
            .into_any_element()
    }

    fn render_credits_and_topup(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let balance_text = format_usd_micros(self.credit_balance_micros);

        let preset_buttons = self.render_topup_presets_with(
            cx,
            true,
            |this, amt, cx| {
                let _ = this.select_topup_preset(amt);
                this.active_field = BillingInputField::None;
                cx.notify();
            },
            Some(|this: &mut Self, cx: &mut Context<Self>| {
                this.custom_topup_mode = true;
                if this.custom_topup_input.is_empty() {
                    this.custom_topup_input = "25".to_string();
                }
                this.active_field = BillingInputField::CustomTopUp;
                cx.notify();
            }),
        );

        let fee_caption = self.topup_fee_caption();

        let mut rows = vec![
            settings_static_row(
                tr_str(lang, "工作区额度余额", "Workspace Credit Balance"),
                Some(&fee_caption),
                div()
                    .text_size(px(pal.scaled_px(18.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(balance_text),
                pal,
            ),
            div()
                .w_full()
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(12.0)))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(preset_buttons)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when(self.custom_topup_mode, |el| {
                            el.child(self.render_inline_input(
                                BillingInputField::CustomTopUp,
                                &self.custom_topup_input,
                                "USD (e.g. 25)",
                                110.0,
                                cx,
                            ))
                        })
                        .child(
                            div()
                                .px(px(14.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(ob.surface_light())
                                .text_size(px(pal.scaled_px(12.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_on_light())
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.launch_credits_checkout(cx);
                                    }),
                                )
                                .child(tr_str(lang, "充值额度", "Top Up Credits")),
                        ),
                )
                .into_any_element(),
        ];
        rows.push(settings_static_row(
            tr_str(lang, "支付通道", "Payment Rail"),
            None,
            self.render_rail_selector(cx),
            pal,
        ));
        settings_group_card(pal, rows)
    }

    fn render_toggles_and_redeem(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let auto_desc = format!(
            "{}: {} -> +{}",
            tr_str(lang, "阈值触发", "Trigger threshold"),
            format_usd_micros(self.auto_recharge.trigger_usd_micros),
            format_usd_micros(self.auto_recharge.topup_usd_micros),
        );

        let toggle_pill = |active: bool| {
            div()
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(if active { ob.success() } else { ob.bg_control() })
                .text_size(px(pal.scaled_px(12.0)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active { ob.text_on_light() } else { ob.text_primary() })
                .cursor_pointer()
                .child(if active {
                    tr_str(lang, "已开启", "Enabled")
                } else {
                    tr_str(lang, "已关闭", "Disabled")
                })
        };

        let redeem_controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(self.render_inline_input(
                BillingInputField::RedeemCode,
                &self.redeem_code_input,
                tr_str(lang, "输入兑换码", "Enter redeem code"),
                156.0,
                cx,
            ))
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_redeem_code(cx);
                        }),
                    )
                    .child(tr_str(lang, "提交兑换", "Redeem")),
            );

        settings_group_card(
            pal,
            vec![
                settings_static_row(
                    tr_str(lang, "超额用量 (Extra Usage)", "Extra Usage Overflow"),
                    Some(tr_str(
                        lang,
                        "当 Go 5h/每周/每月配额用尽时自动从额度余额无缝扣费",
                        "Automatically bill workspace Credit Balance when Go windows reach 100%",
                    )),
                    toggle_pill(self.extra_usage_enabled).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_extra_usage(cx);
                        }),
                    ),
                    pal,
                ),
                settings_static_row(
                    tr_str(lang, "余额续费 (Pay with Credit)", "Pay Subscription with Credit"),
                    Some(tr_str(
                        lang,
                        "优先使用预充余额续订方案，支持 +1d/+3d/+7d 宽限重试",
                        "Renew active plan from Credit Balance with +1d/+3d/+7d grace retries",
                    )),
                    toggle_pill(self.pay_sub_with_credit).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_pay_with_credit(cx);
                        }),
                    ),
                    pal,
                ),
                settings_static_row(
                    tr_str(lang, "自动充值 (Auto-Recharge)", "Auto-Recharge"),
                    Some(&auto_desc),
                    toggle_pill(self.auto_recharge.enabled).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_and_save_auto_recharge(cx);
                        }),
                    ),
                    pal,
                ),
                settings_static_row(
                    tr_str(lang, "兑换码 (Redeem Code)", "Redeem Code"),
                    Some(
                        self.last_redeem_notice
                            .as_deref()
                            .unwrap_or(tr_str(lang, "兑换方案天数或预充额度", "Apply promo or gift code for plan days or credits")),
                    ),
                    redeem_controls,
                    pal,
                ),
            ],
        )
    }

    fn render_invoices(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        if self.invoices.is_empty() {
            return settings_card(pal)
                .child(settings_empty_state(
                    IconName::FileDoc,
                    tr_str(lang, "暂无账单与收据记录", "No invoices or receipts yet."),
                    pal,
                ))
                .into_any_element();
        }
        let rows: Vec<AnyElement> = self
            .invoices
            .iter()
            .map(|inv| {
                let dur_suffix = inv
                    .duration_days
                    .map(|d| format!(" · {d}d"))
                    .unwrap_or_default();
                let title = format!(
                    "{}{} · {} ({})",
                    inv.entry_kind, dur_suffix, inv.rail, inv.status
                );
                let credited_suffix = inv
                    .credited_usd_micros
                    .filter(|&c| c > 0 && inv.currency.eq_ignore_ascii_case("CNY"))
                    .map(|usd| format!(" → {}", format_usd_micros(usd)))
                    .unwrap_or_default();
                let subtitle = format!(
                    "Subtotal {} + Fee {} = {}{}",
                    format_currency_micros(inv.subtotal_micros, &inv.currency),
                    format_currency_micros(inv.fee_micros, &inv.currency),
                    format_currency_micros(inv.total_micros, &inv.currency),
                    credited_suffix,
                );
                let link_url = inv.receipt_url.clone().or_else(|| inv.pdf_url.clone());
                let action_btn = if let Some(url) = link_url {
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.text_primary())
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, _, _| {
                                Self::maybe_open_browser_url(&url);
                            }),
                        )
                        .child(tr_str(lang, "收据 / PDF", "Receipt / PDF"))
                        .into_any_element()
                } else {
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(format_usd_micros(inv.total_micros))
                        .into_any_element()
                };
                settings_static_row(&title, Some(&subtitle), action_btn, pal)
            })
            .collect();
        settings_group_card(pal, rows)
    }

    fn render_api_keys_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let mut rows: Vec<AnyElement> = Vec::new();

        if let Some(ref secret) = self.created_secret_once {
            let secret_copy = secret.clone();
            rows.push(
                div()
                    .w_full()
                    .px(px(pal.scaled_px(16.0)))
                    .py(px(pal.scaled_px(12.0)))
                    .bg(ob.bg_control_hover())
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.warning())
                                    .child(tr_str(
                                        lang,
                                        "新密钥仅显示一次，请立即保存：",
                                        "One-time API key secret (shown once):",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .text_color(ob.text_primary())
                                    .child(secret.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(ob.surface_light())
                                    .text_size(px(pal.scaled_px(11.5)))
                                    .text_color(ob.text_on_light())
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let ev = BillingCenterEvent::CopyToClipboard(
                                                secret_copy.clone(),
                                            );
                                            this.pending_events.push(ev.clone());
                                            cx.emit(ev);
                                        }),
                                    )
                                    .child(tr_str(lang, "复制", "Copy")),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(pal.scaled_px(11.5)))
                                    .text_color(ob.text_muted())
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.clear_created_secret();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "隐藏", "Dismiss")),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let key_create_controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(self.render_inline_input(
                BillingInputField::NewKeyName,
                &self.new_key_name,
                tr_str(lang, "密钥名称", "Key name"),
                130.0,
                cx,
            ))
            .child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.text_primary())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.new_key_account_kind = match this.new_key_account_kind {
                                ApiKeyAccountKind::Personal => ApiKeyAccountKind::ServiceAccount,
                                ApiKeyAccountKind::ServiceAccount => ApiKeyAccountKind::Personal,
                            };
                            cx.notify();
                        }),
                    )
                    .child(match self.new_key_account_kind {
                        ApiKeyAccountKind::Personal => tr_str(lang, "个人", "Personal"),
                        ApiKeyAccountKind::ServiceAccount => tr_str(lang, "服务账号", "Service"),
                    }),
            )
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.surface_light())
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_on_light())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_create_api_key(cx);
                        }),
                    )
                    .child(tr_str(lang, "+ 创建密钥", "+ Create Key")),
            );

        rows.push(settings_static_row(
            tr_str(lang, "创建工作区 API Key (fb_sk_*)", "Create Scoped API Key (fb_sk_*)"),
            Some(match (self.new_key_account_kind, self.new_key_permission) {
                (ApiKeyAccountKind::Personal, ApiKeyPermissionLevel::All) => {
                    "Personal · All permissions"
                }
                (ApiKeyAccountKind::Personal, ApiKeyPermissionLevel::Restricted) => {
                    "Personal · Restricted scopes"
                }
                (ApiKeyAccountKind::Personal, ApiKeyPermissionLevel::ReadOnly) => {
                    "Personal · ReadOnly"
                }
                (ApiKeyAccountKind::ServiceAccount, ApiKeyPermissionLevel::All) => {
                    "Service Account · All permissions"
                }
                (ApiKeyAccountKind::ServiceAccount, ApiKeyPermissionLevel::Restricted) => {
                    "Service Account · Restricted scopes"
                }
                (ApiKeyAccountKind::ServiceAccount, ApiKeyPermissionLevel::ReadOnly) => {
                    "Service Account · ReadOnly"
                }
            }),
            key_create_controls,
            pal,
        ));

        for key in &self.api_keys {
            let key_id = key.key_id.clone();
            let is_revoked = key.revoked_at_ms.is_some();
            let kind_label = match key.account_kind {
                ApiKeyAccountKind::Personal => "personal",
                ApiKeyAccountKind::ServiceAccount => "service_account",
            };
            let perm_label = match key.permission_level {
                ApiKeyPermissionLevel::All => "all",
                ApiKeyPermissionLevel::Restricted => "restricted",
                ApiKeyPermissionLevel::ReadOnly => "read_only",
            };
            let masked_desc = format!(
                "{}… · {} · {}{}",
                key.key_prefix,
                kind_label,
                perm_label,
                if key.expires_at_ms.is_some() {
                    " · expires"
                } else {
                    ""
                }
            );
            let trailing = if is_revoked {
                div()
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.danger())
                    .child(tr_str(lang, "已吊销", "Revoked"))
                    .into_any_element()
            } else {
                div()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(11.5)))
                    .text_color(ob.danger())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.submit_revoke_api_key(key_id.clone(), cx);
                        }),
                    )
                    .child(tr_str(lang, "吊销", "Revoke"))
                    .into_any_element()
            };
            rows.push(settings_static_row(&key.name, Some(&masked_desc), trailing, pal));
        }

        settings_group_card(pal, rows)
    }

    fn render_budgets_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let mut rows: Vec<AnyElement> = Vec::new();

        let budget_create_controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(self.render_inline_input(
                BillingInputField::NewBudgetLimit,
                &self.new_budget_limit_input,
                "USD (50)",
                84.0,
                cx,
            ))
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.surface_light())
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_on_light())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_create_budget(cx);
                        }),
                    )
                    .child(tr_str(lang, "+ 添加预算", "+ Add Budget")),
            );

        rows.push(settings_static_row(
            tr_str(lang, "工作区月度预算策略", "Workspace Monthly Budgets"),
            Some(tr_str(
                lang,
                "按成员/服务账号/模型集合配置月度 USD 限额（最严格规则生效）",
                "Enforce monthly USD caps across workspace, members, or service accounts (strictest wins)",
            )),
            budget_create_controls,
            pal,
        ));

        for budget in &self.budgets {
            let pid_toggle = budget.policy_id.clone();
            let pid_del = budget.policy_id.clone();
            let next_enabled = !budget.enabled;
            let title = format!(
                "{:?} · {}",
                budget.audience_type,
                format_usd_micros(budget.monthly_limit_micros)
            );
            let sub = format!(
                "scope={:?} · per={:?} · coverage={:?}",
                budget.scope, budget.per, budget.coverage
            );
            let actions = div()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(if budget.enabled { ob.success() } else { ob.bg_control() })
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(if budget.enabled {
                            ob.text_on_light()
                        } else {
                            ob.text_primary()
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.submit_toggle_budget(pid_toggle.clone(), next_enabled, cx);
                            }),
                        )
                        .child(if budget.enabled { "On" } else { "Off" }),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .text_size(px(pal.scaled_px(11.5)))
                        .text_color(ob.danger())
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.submit_delete_budget(pid_del.clone(), cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::DeleteTrash, 13.0, ob.danger())),
                );
            rows.push(settings_static_row(&title, Some(&sub), actions, pal));
        }

        settings_group_card(pal, rows)
    }

    fn render_tab_switcher_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        let hover_ctrl = ob.bg_control_hover();
        let tabs = [
            (BillingCenterTab::Plans, tr_str(lang, "订阅方案", "Plans")),
            (
                BillingCenterTab::CreditsAndInvoices,
                tr_str(lang, "额度与账单", "Credits & Invoices"),
            ),
            (
                BillingCenterTab::KeysAndBudgets,
                tr_str(lang, "API 密钥与预算", "API Keys & Budgets"),
            ),
        ];

        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .p(px(3.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(3.0))
                    .children(tabs.into_iter().map(|(tab, label)| {
                        let active = self.active_tab == tab;
                        div()
                            .id(SharedString::from(format!("billing-center-tab-{tab:?}")))
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .when(active, |el| el.bg(ob.surface_light()))
                            .when(!active, |el| el.hover(move |s| s.bg(hover_ctrl)))
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active {
                                ob.text_on_light()
                            } else {
                                ob.text_secondary()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.set_tab(tab);
                                    cx.notify();
                                }),
                            )
                            .child(label)
                    })),
            )
            .child(
                div()
                    .id("billing-center-open-usage-btn")
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(6.5))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .hover(move |s| s.bg(hover_ctrl))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.request_open_usage_dialog(cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Poll, 13.0, ob.text_muted()))
                    .child(tr_str(lang, "实时用量与配额", "Usage & Quotas")),
            )
            .into_any_element()
    }
}

impl Render for SettingsBillingSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();

        let header_actions = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(self.render_rail_selector(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .when(self.selected_plan == BillingPlanId::GoTeam, |el| {
                        let seats = self.team_seat_count;
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(5.0))
                                        .text_size(px(pal.scaled_px(12.0)))
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let next = this.team_seat_count.saturating_sub(1);
                                                this.set_team_seat_count(next);
                                                cx.notify();
                                            }),
                                        )
                                        .child("-"),
                                )
                                .child(
                                    div()
                                        .text_size(px(pal.scaled_px(11.5)))
                                        .text_color(ob.text_secondary())
                                        .child(format!("{seats} {}", tr_str(&lang, "席位", "seats"))),
                                )
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(5.0))
                                        .text_size(px(pal.scaled_px(12.0)))
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let next = this.team_seat_count.saturating_add(1);
                                                this.set_team_seat_count(next);
                                                cx.notify();
                                            }),
                                        )
                                        .child("+"),
                                ),
                        )
                    })
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_primary())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.open_billing_portal(cx);
                                }),
                            )
                            .child(tr_str(&lang, "账单门户", "Billing Portal")),
                    )
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_primary())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.export_usage_csv_30d(cx);
                                }),
                            )
                            .child(tr_str(&lang, "导出 CSV", "Export CSV")),
                    )
                    .when(self.current_plan.is_go_plan(), |el| {
                        el.child(
                            div()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .text_size(px(pal.scaled_px(12.0)))
                                .text_color(ob.danger())
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel_subscription_at_period_end(cx);
                                    }),
                                )
                                .child(tr_str(&lang, "到期取消", "Cancel")),
                        )
                    })
                    .child(
                        div()
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.surface_light())
                            .text_size(px(pal.scaled_px(12.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.launch_subscription_checkout(cx);
                                }),
                            )
                            .child(tr_str(&lang, "升级 / 订阅", "Subscribe")),
                    ),
            );

        let mut root = settings_container(pal).child(self.render_tab_switcher_bar(cx));

        if let Some(gateway_strip) = self.render_hosted_gateway_status_strip() {
            root = root.child(gateway_strip);
        }

        if let Some(qr_card) = self.render_active_qr_checkout_card(cx) {
            root = root.child(qr_card);
        }

        if let Some(ref err) = self.validation_error {
            root = root.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control_hover())
                    .border_1()
                    .border_color(ob.danger())
                    .text_size(px(pal.scaled_px(12.5)))
                    .text_color(ob.danger())
                    .child(err.clone()),
            );
        } else if let Some(ref msg) = self.status_message {
            root = root.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(12.5)))
                    .text_color(ob.text_secondary())
                    .child(msg.clone()),
            );
        }

        root = match self.active_tab {
            BillingCenterTab::Plans => root
                .child(settings_section_block(
                    tr_str(&lang, "Fabushi AI 订阅方案", "Fabushi Subscription Plans"),
                    Some(tr_str(
                        &lang,
                        "Free / Go / Go Plus / Go Teams，支持 Stripe、支付宝与微信支付",
                        "Free / Go / Go Plus / Go Teams via Stripe, Alipay, or WeChat Pay",
                    )),
                    pal,
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(self.render_plan_cards(cx))
                        .child(self.render_duration_selector(cx))
                        .child(header_actions),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "自动化与兑换设置", "Billing Controls & Redeem"),
                    None,
                    pal,
                    self.render_toggles_and_redeem(cx),
                )),
            BillingCenterTab::CreditsAndInvoices => root
                .child(settings_section_block(
                    tr_str(&lang, "预充额度与充值", "Credit Balance & Top-Up"),
                    Some(tr_str(
                        &lang,
                        "支持 $10 / $50 / $100 或自定义金额充值，零负余额保护",
                        "Top up $10 / $50 / $100 or a custom amount with zero-negative-balance protection",
                    )),
                    pal,
                    self.render_credits_and_topup(cx),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "自动化与兑换设置", "Billing Controls & Redeem"),
                    None,
                    pal,
                    self.render_toggles_and_redeem(cx),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "账单与收据", "Invoices & Receipts"),
                    None,
                    pal,
                    self.render_invoices(cx),
                )),
            BillingCenterTab::KeysAndBudgets => root
                .child(settings_section_block(
                    tr_str(&lang, "API 密钥管理 (fb_sk_*)", "Scoped API Keys (fb_sk_*)"),
                    None,
                    pal,
                    self.render_api_keys_section(cx),
                ))
                .child(settings_section_block(
                    tr_str(&lang, "工作区月度预算", "Workspace Budgets"),
                    None,
                    pal,
                    self.render_budgets_section(cx),
                )),
        };

        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn topup_and_budget_validation_rejects_nonpositive_inputs() {
        assert!(validate_topup_amount_usd("0").is_err());
        assert!(validate_topup_amount_usd("-25").is_err());
        assert!(validate_topup_amount_usd("NaN").is_err());
        assert!(validate_topup_amount_usd("inf").is_err());
        assert_eq!(validate_topup_amount_usd("$50").unwrap(), 50_000_000);

        assert!(validate_budget_limit_usd("0").is_err());
        assert!(validate_budget_limit_usd("-10").is_err());
        assert_eq!(validate_budget_limit_usd("120.50").unwrap(), 120_500_000);
    }

    #[std::prelude::v1::test]
    fn fee_preview_matches_transparent_formula_and_presets() {
        let mut s = SettingsBillingSections::new();
        s.select_topup_preset(10_000_000).unwrap();
        assert_eq!(s.topup_fee_preview().unwrap(), (10_000_000, 770_000, 10_770_000));
        s.select_topup_preset(50_000_000).unwrap();
        assert_eq!(s.topup_fee_preview().unwrap(), (50_000_000, 2_610_000, 52_610_000));
        s.select_topup_preset(100_000_000).unwrap();
        assert_eq!(s.topup_fee_preview().unwrap(), (100_000_000, 4_910_000, 104_910_000));
    }

    #[std::prelude::v1::test]
    fn api_key_secret_is_shown_once_and_never_stored_in_list() {
        let mut s = SettingsBillingSections::new();
        let created = ScopedApiKey {
            key_id: "key_1".to_string(),
            workspace_id: "ws_1".to_string(),
            owner_user_id: 42,
            account_kind: ApiKeyAccountKind::ServiceAccount,
            name: "CI Key".to_string(),
            key_prefix: "fb_sk_abc123".to_string(),
            permission_level: ApiKeyPermissionLevel::Restricted,
            scopes: vec![ApiKeyResourceScope::UsageRead],
            expires_at_ms: None,
            revoked_at_ms: None,
            last_used_at_ms: None,
            created_at_ms: 1_700_000_000_000,
            secret_once: Some("fb_sk_abc123_super_secret_token".to_string()),
        };
        s.record_created_api_key(created);
        assert_eq!(
            s.created_secret_once.as_deref(),
            Some("fb_sk_abc123_super_secret_token")
        );
        assert_eq!(s.api_keys.len(), 1);
        assert!(s.api_keys[0].secret_once.is_none());
        assert_eq!(s.api_keys[0].key_prefix, "fb_sk_abc123");

        assert!(s.clear_created_secret().is_some());
        assert!(s.created_secret_once.is_none());
    }

    #[std::prelude::v1::test]
    fn go_team_checkout_enforces_two_seat_minimum() {
        let mut s = SettingsBillingSections::new();
        s.select_plan(BillingPlanId::GoTeam);
        assert_eq!(s.team_seat_count, 2);
        s.team_seat_count = 1;
        assert!(s.build_subscription_checkout_request().is_err());
        s.set_team_seat_count(3);
        let req = s.build_subscription_checkout_request().unwrap();
        assert_eq!(req.seat_count, Some(3));
    }

    #[std::prelude::v1::test]
    fn billing_tabs_and_inline_field_inputs_work_cleanly() {
        let mut s = SettingsBillingSections::new();
        assert_eq!(s.active_tab, BillingCenterTab::Plans);
        s.set_tab(BillingCenterTab::CreditsAndInvoices);
        assert_eq!(s.active_tab, BillingCenterTab::CreditsAndInvoices);

        s.active_field = BillingInputField::CustomTopUp;
        s.push_field_text("35.50");
        assert!(s.custom_topup_mode);
        assert_eq!(s.active_field_text().as_deref(), Some("35.50"));
        assert_eq!(s.resolved_topup_micros().unwrap(), 35_500_000);

        s.active_field = BillingInputField::RedeemCode;
        s.push_field_text("FABUSHI-GO-30");
        assert_eq!(s.redeem_code_input, "FABUSHI-GO-30");
        s.backspace_field_text();
        assert_eq!(s.redeem_code_input, "FABUSHI-GO-3");

        s.set_tab(BillingCenterTab::KeysAndBudgets);
        assert_eq!(s.active_field, BillingInputField::None);
    }

    #[std::prelude::v1::test]
    fn qr_checkout_lifecycle_and_poll_settlement_transitions() {
        let mut s = SettingsBillingSections::new();
        let future_exp_ms = chrono::Utc::now().timestamp_millis() + 900_000;
        let resp = CheckoutResponse {
            checkout_id: "chk_alipay_1".to_string(),
            order_id: "ord_alipay_1".to_string(),
            rail: BillingPaymentRail::Alipay,
            status: "pending".to_string(),
            currency: "CNY".to_string(),
            subtotal_micros: 68_000_000,
            fee_micros: 0,
            total_micros: 68_000_000,
            checkout_url: None,
            client_secret: None,
            qr_code_url: Some("https://qr.alipay.com/bax00001".to_string()),
            order_string: None,
            expires_at_ms: Some(future_exp_ms),
            invoice_id: Some("inv_alipay_1".to_string()),
            credited_usd_micros: Some(10_000_000),
            cny_per_usd_fen: Some(725),
            poll_url: Some("/api/v1/billing/orders/ord_alipay_1".to_string()),
        };

        let gen1 = s.apply_qr_checkout_from_response(&resp).expect("qr active");
        assert_eq!(s.cny_per_usd_fen, 725);
        assert!(s.has_pending_external_checkout());
        assert_eq!(
            s.active_qr_checkout.as_ref().map(|q| q.status),
            Some(QrCheckoutStatus::Pending)
        );
        assert_eq!(
            s.active_qr_checkout.as_ref().and_then(|q| q.credited_usd_micros),
            Some(10_000_000)
        );

        let pending_status = OrderStatusResponse {
            order_id: "ord_alipay_1".to_string(),
            invoice_id: "inv_alipay_1".to_string(),
            status: "pending".to_string(),
            rail: BillingPaymentRail::Alipay,
            currency: "CNY".to_string(),
            total_micros: 68_000_000,
            credited_usd_micros: Some(10_000_000),
            plan_id: Some(BillingPlanId::Go),
            paid_at_ms: None,
            expires_at_ms: Some(future_exp_ms),
        };
        assert!(!s.apply_order_status_poll_result(&pending_status));
        assert!(s.has_pending_external_checkout());

        let paid_status = OrderStatusResponse {
            status: "paid".to_string(),
            paid_at_ms: Some(future_exp_ms - 60_000),
            ..pending_status
        };
        assert!(s.apply_order_status_poll_result(&paid_status));
        assert_eq!(
            s.active_qr_checkout.as_ref().map(|q| q.status),
            Some(QrCheckoutStatus::Paid)
        );
        assert!(!s.has_pending_external_checkout());
        assert_ne!(s.qr_poll_generation, gen1);

        let before_dismiss_gen = s.qr_poll_generation;
        s.dismiss_active_qr_checkout();
        assert!(s.active_qr_checkout.is_none());
        assert_ne!(s.qr_poll_generation, before_dismiss_gen);
    }

    #[std::prelude::v1::test]
    fn duration_pass_selection_and_rail_availability_enforcement() {
        let mut s = SettingsBillingSections::new();
        assert_eq!(s.selected_rail, BillingPaymentRail::Stripe);
        assert_eq!(s.selected_duration, BillingDurationChoice::MonthlyAutoRenew);

        // Selecting Alipay switches to CNY and defaults MonthlyAutoRenew -> Pass30Days.
        s.select_payment_rail(BillingPaymentRail::Alipay);
        assert_eq!(s.currency, "CNY");
        assert_eq!(s.selected_duration, BillingDurationChoice::Pass30Days);

        s.select_duration(BillingDurationChoice::Pass90Days);
        let req = s.build_subscription_checkout_request().unwrap();
        assert_eq!(req.rail, BillingPaymentRail::Alipay);
        assert_eq!(req.currency.as_deref(), Some("CNY"));
        assert_eq!(req.duration_days, Some(90));

        // Applying BillingSummary with unconfigured Alipay auto-switches to configured Stripe + USD.
        let summary = BillingSummary {
            workspace_id: "ws_1".to_string(),
            workspace_name: None,
            plan_tier: BillingPlanId::Free,
            currency: "CNY".to_string(),
            credit_balance_micros: 0,
            credit_limit_micros: 0,
            invoiced_billing: false,
            extra_usage_enabled: false,
            pay_sub_with_credit: false,
            auto_recharge: None,
            subscription: None,
            go_usage: None,
            invoices: Vec::new(),
            catalog: Vec::new(),
            available_rails: vec![
                PaymentRailAvailability {
                    rail: BillingPaymentRail::Stripe,
                    configured: true,
                    supports_subscription: true,
                    supports_credits: true,
                    supports_time_pass: true,
                    default_currency: "USD".to_string(),
                    note: None,
                },
                PaymentRailAvailability {
                    rail: BillingPaymentRail::Alipay,
                    configured: false,
                    supports_subscription: false,
                    supports_credits: true,
                    supports_time_pass: true,
                    default_currency: "CNY".to_string(),
                    note: Some("Alipay not configured".to_string()),
                },
            ],
            cny_per_usd_fen: 730,
            hosted_gateway_ready: false,
            hosted_models_count: 0,
            free_daily_requests_used: 3,
            free_daily_requests_limit: 20,
        };
        s.apply_summary(summary);
        assert_eq!(s.selected_rail, BillingPaymentRail::Stripe);
        assert_eq!(s.currency, "USD", "Stripe must never inherit CNY currency");
        assert_eq!(s.cny_per_usd_fen, 730);
        assert_eq!(s.hosted_gateway_ready, Some(false));
        assert_eq!(s.free_daily_requests_used, 3);
        assert_eq!(s.free_daily_requests_limit, 20);

        // Manually picking unconfigured Alipay fails fast with actionable error on checkout build.
        s.select_payment_rail(BillingPaymentRail::Alipay);
        let err = s.build_subscription_checkout_request().unwrap_err();
        assert!(err.contains("Alipay not configured"));
        assert_eq!(format_currency_micros(68_000_000, "CNY"), "¥68");
        assert_eq!(format_currency_micros(10_000_000, "USD"), "$10.00");
        assert_eq!(usd_micros_to_cny_fen(10_000_000, 720), 7_200);
    }

    #[std::prelude::v1::test]
    fn checkout_requests_omit_custom_scheme_redirect_urls() {
        let mut s = SettingsBillingSections::new();
        s.select_plan(BillingPlanId::Go);
        s.select_topup_preset(10_000_000).unwrap();

        for rail in [
            BillingPaymentRail::Stripe,
            BillingPaymentRail::Alipay,
            BillingPaymentRail::Wechat,
        ] {
            s.select_payment_rail(rail);
            let sub_req = s.build_subscription_checkout_request().unwrap();
            assert_eq!(
                sub_req.success_url, None,
                "subscription checkout for {rail} must delegate HTTPS success_url to server"
            );
            assert_eq!(
                sub_req.cancel_url, None,
                "subscription checkout for {rail} must delegate HTTPS cancel_url to server"
            );

            let credits_req = s.build_credits_checkout_request().unwrap();
            assert_eq!(
                credits_req.success_url, None,
                "credits checkout for {rail} must delegate HTTPS success_url to server"
            );
            assert_eq!(
                credits_req.cancel_url, None,
                "credits checkout for {rail} must delegate HTTPS cancel_url to server"
            );
        }
    }

    #[std::prelude::v1::test]
    fn topup_fee_preview_and_caption_match_rail_quotes() {
        let mut s = SettingsBillingSections::new();
        s.cny_per_usd_fen = 720;
        s.select_topup_preset(10_000_000).unwrap();

        // Stripe charges transparent 4.6% + $0.31 processing fee.
        s.select_payment_rail(BillingPaymentRail::Stripe);
        assert_eq!(s.topup_fee_preview().unwrap(), (10_000_000, 770_000, 10_770_000));
        let stripe_quote = s.topup_checkout_quote().unwrap();
        assert_eq!(stripe_quote.currency, "USD");
        assert_eq!(stripe_quote.fee_micros, 770_000);
        assert_eq!(stripe_quote.total_micros, 10_770_000);
        let stripe_caption = s.topup_fee_caption();
        assert!(stripe_caption.contains("4.6% + $0.31"));
        assert!(stripe_caption.contains("$0.77"));
        assert!(stripe_caption.contains("$10.77"));

        // Alipay and WeChat Pay charge zero Stripe surcharge and match CheckoutQuote::for_credits exactly.
        for cn_rail in [BillingPaymentRail::Alipay, BillingPaymentRail::Wechat] {
            s.select_payment_rail(cn_rail);
            assert_eq!(
                s.topup_fee_preview().unwrap(),
                (10_000_000, 0, 10_000_000),
                "{cn_rail} must not add Stripe's 4.6% + $0.31 fee"
            );
            let quote = s.topup_checkout_quote().unwrap();
            let expected =
                CheckoutQuote::for_credits(10_000_000, cn_rail, Some("CNY"), 720).unwrap();
            assert_eq!(quote, expected);
            assert_eq!(quote.fee_micros, 0);
            assert_eq!(quote.cny_fen, Some(7_200));
            assert_eq!(quote.total_micros, 72_000_000);

            s.set_language("en");
            let en_caption = s.topup_fee_caption();
            assert!(en_caption.contains("$0.00 / ¥0.00"), "got: {en_caption}");
            assert!(en_caption.contains("¥72"), "got: {en_caption}");
            assert!(!en_caption.contains("4.6%"), "got: {en_caption}");
            assert!(!en_caption.contains("¥77.54"), "got: {en_caption}");

            s.set_language("zh-CN");
            let zh_caption = s.topup_fee_caption();
            assert!(zh_caption.contains("¥0.00"), "got: {zh_caption}");
            assert!(zh_caption.contains("¥72"), "got: {zh_caption}");
            assert!(!zh_caption.contains("4.6%"), "got: {zh_caption}");
            assert!(!zh_caption.contains("¥77.54"), "got: {zh_caption}");
        }
    }

    #[std::prelude::v1::test]
    fn billing_qr_render_plan_handles_short_medium_and_oversized_urls() {
        // Short WeChat Native Pay QR URL -> real EcLevel::Q matrix with center badge safe.
        match prepare_billing_qr_render_plan("weixin://wxpay/bizpayurl?pr=fabushi2026pay01") {
            BillingQrRenderPlan::Matrix {
                width,
                dark_modules,
                allow_center_badge,
            } => {
                assert!(width >= 21 && width <= 57, "unexpected QR width {width}");
                assert_eq!(dark_modules.len(), width * width);
                assert!(dark_modules.iter().any(|&d| d));
                assert!(allow_center_badge);
            }
            other => panic!("expected Matrix for WeChat QR URL, got {other:?}"),
        }

        // Short Alipay Precreate QR URL -> real EcLevel::Q matrix.
        match prepare_billing_qr_render_plan("https://qr.alipay.com/bax01234567890abcdef") {
            BillingQrRenderPlan::Matrix {
                width,
                dark_modules,
                allow_center_badge,
            } => {
                assert!(width >= 21 && width <= 57);
                assert_eq!(dark_modules.len(), width * width);
                assert!(allow_center_badge);
            }
            other => panic!("expected Matrix for short Alipay QR URL, got {other:?}"),
        }

        // Medium (~350-byte) URL -> real bounded matrix (width <= 81).
        let medium_url = format!("https://qr.alipay.com/p?token={}", "a".repeat(320));
        match prepare_billing_qr_render_plan(&medium_url) {
            BillingQrRenderPlan::Matrix {
                width,
                dark_modules,
                ..
            } => {
                assert!(width <= 81, "medium QR width {width} must remain bounded");
                assert_eq!(dark_modules.len(), width * width);
            }
            other => panic!("expected Matrix for medium URL, got {other:?}"),
        }

        // Oversized Alipay `trade.page.pay` signed URL (> 500 chars, e.g. 1.2KB & 4KB) -> graceful
        // browser-open fallback without panicking or overflowing.
        let long_alipay_url = format!(
            "https://openapi.alipay.com/gateway.do?method=alipay.trade.page.pay&sign={}",
            "X".repeat(1200)
        );
        assert_eq!(
            prepare_billing_qr_render_plan(&long_alipay_url),
            BillingQrRenderPlan::BrowserFallback {
                reason: "payload_too_long"
            }
        );
        let huge_url = format!("https://openapi.alipay.com/gateway.do?p={}", "Z".repeat(4500));
        assert_eq!(
            prepare_billing_qr_render_plan(&huge_url),
            BillingQrRenderPlan::BrowserFallback {
                reason: "payload_too_long"
            }
        );

        // Empty/whitespace payload -> graceful fallback without panicking.
        assert_eq!(
            prepare_billing_qr_render_plan("   "),
            BillingQrRenderPlan::BrowserFallback {
                reason: "empty_payload"
            }
        );
    }

    #[std::prelude::v1::test]
    fn qr_polling_terminates_immediately_on_expired_deadline_and_terminal_statuses() {
        let base_ms: i64 = 1_800_000_000_000;
        let deadline_ms = base_ms + 300_000;
        let make_checkout = |order_id: &str, expires_at_ms: Option<i64>| CheckoutResponse {
            checkout_id: format!("chk_{order_id}"),
            order_id: order_id.to_string(),
            rail: BillingPaymentRail::Wechat,
            status: "open".to_string(),
            currency: "CNY".to_string(),
            subtotal_micros: 72_000_000,
            fee_micros: 0,
            total_micros: 72_000_000,
            checkout_url: None,
            client_secret: None,
            qr_code_url: Some("weixin://wxpay/bizpayurl?pr=expcheck01".to_string()),
            order_string: None,
            expires_at_ms,
            invoice_id: Some(format!("inv_{order_id}")),
            credited_usd_micros: Some(10_000_000),
            cny_per_usd_fen: Some(720),
            poll_url: Some(format!("/api/v1/billing/orders/{order_id}")),
        };

        // 1. `should_continue_qr_polling` stops immediately at `expires_at_ms <= now_ms` and
        // marks modal Expired (both zh and en messages).
        let mut s = SettingsBillingSections::new();
        s.set_language("zh-CN");
        let gen1 = s
            .apply_qr_checkout_from_response(&make_checkout("ord_exp_1", Some(deadline_ms)))
            .unwrap();
        assert!(s.should_continue_qr_polling("ord_exp_1", gen1, deadline_ms - 1));
        assert_eq!(
            s.active_qr_checkout.as_ref().map(|q| q.status),
            Some(QrCheckoutStatus::Pending)
        );
        assert!(!s.should_continue_qr_polling("ord_exp_1", gen1, deadline_ms));
        assert_eq!(
            s.active_qr_checkout.as_ref().map(|q| q.status),
            Some(QrCheckoutStatus::Expired)
        );
        assert!(
            s.active_qr_checkout
                .as_ref()
                .and_then(|q| q.status_detail.as_deref())
                .is_some_and(|d| d.contains("订单已过期"))
        );
        assert!(!s.has_pending_external_checkout());
        assert_ne!(s.qr_poll_generation, gen1);

        // 2. Even if server still returns `"open"` after deadline passes,
        // `apply_order_status_poll_result_at` marks Expired and terminates polling.
        s.set_language("en");
        let gen2 = s
            .apply_qr_checkout_from_response(&make_checkout("ord_exp_2", Some(deadline_ms)))
            .unwrap();
        let open_after_deadline = OrderStatusResponse {
            order_id: "ord_exp_2".to_string(),
            invoice_id: "inv_ord_exp_2".to_string(),
            status: "open".to_string(),
            rail: BillingPaymentRail::Wechat,
            currency: "CNY".to_string(),
            total_micros: 72_000_000,
            credited_usd_micros: Some(10_000_000),
            plan_id: Some(BillingPlanId::Credits),
            paid_at_ms: None,
            expires_at_ms: Some(deadline_ms),
        };
        assert!(!s.apply_order_status_poll_result_at(&open_after_deadline, deadline_ms - 1_000));
        assert!(s.apply_order_status_poll_result_at(&open_after_deadline, deadline_ms + 500));
        assert_eq!(
            s.active_qr_checkout.as_ref().map(|q| q.status),
            Some(QrCheckoutStatus::Expired)
        );
        assert!(
            s.active_qr_checkout
                .as_ref()
                .and_then(|q| q.status_detail.as_deref())
                .is_some_and(|d| d.contains("Order expired"))
        );
        assert_ne!(s.qr_poll_generation, gen2);

        // 3. Explicit terminal server statuses (`expired`, `failed`, `cancelled`, `void`, `paid`)
        // all terminate polling immediately.
        for (raw_status, expected_state) in [
            ("expired", QrCheckoutStatus::Expired),
            ("failed", QrCheckoutStatus::Failed),
            ("cancelled", QrCheckoutStatus::Failed),
            ("void", QrCheckoutStatus::Failed),
            ("paid", QrCheckoutStatus::Paid),
        ] {
            let oid = format!("ord_term_{raw_status}");
            let gen_id = s
                .apply_qr_checkout_from_response(&make_checkout(&oid, Some(deadline_ms)))
                .unwrap();
            let resp = OrderStatusResponse {
                order_id: oid.clone(),
                invoice_id: format!("inv_{oid}"),
                status: raw_status.to_string(),
                rail: BillingPaymentRail::Wechat,
                currency: "CNY".to_string(),
                total_micros: 72_000_000,
                credited_usd_micros: Some(10_000_000),
                plan_id: Some(BillingPlanId::Credits),
                paid_at_ms: (expected_state == QrCheckoutStatus::Paid).then_some(base_ms + 1_000),
                expires_at_ms: Some(deadline_ms),
            };
            assert!(
                s.apply_order_status_poll_result_at(&resp, base_ms + 5_000),
                "status `{raw_status}` must terminate polling"
            );
            assert_eq!(
                s.active_qr_checkout.as_ref().map(|q| q.status),
                Some(expected_state)
            );
            assert!(!s.should_continue_qr_polling(&oid, gen_id, base_ms + 5_000));
        }
    }
}
