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
    PlanCatalogEntry, RedeemCodeRequest, ScopedApiKey,
};

/// Preset prepaid credit top-up tiers (`$10`, `$50`, `$100` in micro-dollars).
pub const TOPUP_PRESETS_MICROS: [i64; 3] = [10_000_000, 50_000_000, 100_000_000];
/// Minimum team seat count for `BillingPlanId::GoTeam`.
pub const GO_TEAM_MIN_SEATS: u32 = 2;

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
    pub currency: String,
    pub team_seat_count: u32,
    pub catalog: Vec<PlanCatalogEntry>,
    pub summary: Option<BillingSummary>,
    pub credit_balance_micros: i64,
    pub extra_usage_enabled: bool,
    pub pay_sub_with_credit: bool,
    pub auto_recharge: AutoRechargeRule,
    pub invoices: Vec<BillingInvoice>,

    // Credit top-up state (`$10`, `$50`, `$100`, Custom)
    pub selected_topup_micros: i64,
    pub custom_topup_mode: bool,
    pub custom_topup_input: String,
    pub last_checkout: Option<CheckoutResponse>,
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
            currency: "USD".to_string(),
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
            selected_topup_micros: TOPUP_PRESETS_MICROS[1],
            custom_topup_mode: false,
            custom_topup_input: String::new(),
            last_checkout: None,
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

    /// Computes transparent `(subtotal_micros, fee_micros, total_micros)` for the active top-up.
    pub fn topup_fee_preview(&self) -> Result<(i64, i64, i64), String> {
        let amount = self.resolved_topup_micros()?;
        let fee = calculate_topup_fee_micros(amount).map_err(|e| e.to_string())?;
        Ok((amount, fee, amount.saturating_add(fee)))
    }

    /// Applies live `GET /api/v1/billing/summary` state into the Billing Center.
    pub fn apply_summary(&mut self, summary: BillingSummary) {
        self.workspace_id = summary.workspace_id.clone();
        self.workspace_name = summary.workspace_name.clone();
        self.current_plan = summary.plan_tier;
        if !summary.currency.trim().is_empty() {
            self.currency = summary.currency.clone();
        }
        self.credit_balance_micros = summary.credit_balance_micros;
        self.extra_usage_enabled = summary.extra_usage_enabled;
        self.pay_sub_with_credit = summary.pay_sub_with_credit;
        if let Some(ref rule) = summary.auto_recharge {
            self.auto_recharge = rule.clone();
        }
        self.invoices = summary.invoices.clone();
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
        })
    }

    /// Builds a validated [`CheckoutRequest`] for credit top-up (`$10`/`$50`/`$100`/Custom).
    pub fn build_credits_checkout_request(&self) -> Result<CheckoutRequest, String> {
        let amount_micros = self.resolved_topup_micros()?;
        let _ = calculate_topup_fee_micros(amount_micros).map_err(|e| e.to_string())?;
        Ok(CheckoutRequest {
            plan_id: Some(BillingPlanId::Credits),
            amount_usd_micros: Some(amount_micros),
            seat_count: None,
            rail: self.selected_rail,
            currency: Some(self.currency.clone()),
            success_url: None,
            cancel_url: None,
            idempotency_key: Some(format!("cr-{}", uuid::Uuid::new_v4())),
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

    fn handle_checkout_result(
        &mut self,
        res: Result<CheckoutResponse, gpui_telegram_client::BillingClientError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(resp) => {
                if let Some(url) = resp.checkout_url.as_deref() {
                    Self::maybe_open_browser_url(url);
                }
                let ev = BillingCenterEvent::CheckoutCreated {
                    order_id: resp.order_id.clone(),
                    rail: resp.rail,
                    checkout_url: resp.checkout_url.clone(),
                    qr_code_url: resp.qr_code_url.clone(),
                };
                self.status_message = Some(format!(
                    "Checkout {} created via {} (total {})",
                    resp.order_id,
                    resp.rail,
                    format_usd_micros(resp.total_micros)
                ));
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
                } else if use_cny {
                    let suffix = if entry.per_seat { "/席位/月" } else { "/月" };
                    format!("{}{suffix}", format_cny_fen(entry.monthly_cny_fen))
                } else {
                    let suffix = if entry.per_seat { "/seat/mo" } else { "/mo" };
                    format!("{}{suffix}", format_usd_micros(entry.monthly_usd_micros))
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

    /// Reusable payment rail selector (Stripe / Alipay / WeChat Pay).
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
            .gap(px(8.0))
            .children(rails.into_iter().map(|rail| {
                let active = self.selected_rail == rail;
                let on_rail = on_select_rail.clone();
                div()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(if active { ob.surface_light() } else { ob.bg_control() })
                    .border_1()
                    .border_color(if active { ob.text_primary() } else { ob.border_hairline() })
                    .text_size(px(pal.scaled_px(12.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active { ob.text_on_light() } else { ob.text_primary() })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_rail(this, rail, cx);
                        }),
                    )
                    .child(Self::rail_label(rail, is_zh))
            }))
            .into_any_element()
    }

    fn render_rail_selector(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_rail_selector_with(cx, |this, rail, cx| {
            this.select_payment_rail(rail);
            cx.notify();
        })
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

}

impl Render for SettingsBillingSections {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = &self.language_id;
        div()
            .id("settings-billing-root")
            .flex_1()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "Fabushi 订阅与账单中心", "Fabushi Billing & Subscriptions")),
            )
    }
}
