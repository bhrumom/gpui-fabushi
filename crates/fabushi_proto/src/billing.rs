use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Supported Fabushi AI subscription and credit billing plans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingPlanId {
    Free,
    Go,
    #[serde(alias = "go-plus")]
    GoPlus,
    #[serde(alias = "go-team")]
    GoTeam,
    Credits,
}

impl BillingPlanId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Go => "go",
            Self::GoPlus => "go_plus",
            Self::GoTeam => "go_team",
            Self::Credits => "credits",
        }
    }

    pub const fn is_go_plan(self) -> bool {
        matches!(self, Self::Go | Self::GoPlus | Self::GoTeam)
    }
}

impl fmt::Display for BillingPlanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BillingPlanId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "free" => Ok(Self::Free),
            "go" => Ok(Self::Go),
            "go_plus" | "go-plus" => Ok(Self::GoPlus),
            "go_team" | "go-team" => Ok(Self::GoTeam),
            "credits" => Ok(Self::Credits),
            other => Err(format!("unknown billing plan id: {other}")),
        }
    }
}

/// Billing source recorded on every metered inference response and ledger event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BillingSource {
    #[serde(rename = "free")]
    Free,
    #[serde(rename = "go")]
    Go,
    #[serde(rename = "go-plus", alias = "go_plus")]
    GoPlus,
    #[serde(rename = "go-team", alias = "go_team")]
    GoTeam,
    #[serde(rename = "balance")]
    Balance,
    #[serde(rename = "byok")]
    Byok,
}

impl BillingSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Go => "go",
            Self::GoPlus => "go-plus",
            Self::GoTeam => "go-team",
            Self::Balance => "balance",
            Self::Byok => "byok",
        }
    }
}

impl fmt::Display for BillingSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BillingSource {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "free" => Ok(Self::Free),
            "go" => Ok(Self::Go),
            "go-plus" | "go_plus" => Ok(Self::GoPlus),
            "go-team" | "go_team" => Ok(Self::GoTeam),
            "balance" => Ok(Self::Balance),
            "byok" => Ok(Self::Byok),
            other => Err(format!("unknown billing source: {other}")),
        }
    }
}

/// Catalog entry describing a Fabushi subscription or credit plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCatalogEntry {
    pub plan_id: BillingPlanId,
    pub name: String,
    pub monthly_usd_micros: i64,
    pub monthly_cny_fen: i64,
    pub min_seats: u32,
    pub per_seat: bool,
    pub extra_usage_default: bool,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub included_models: Vec<String>,
    #[serde(default)]
    pub processing_fee_bps: u32,
    #[serde(default)]
    pub processing_fee_fixed_micros: i64,
}

/// Single OpenCode-compatible Go allowance meter window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoAllowanceWindow {
    pub status: String,
    pub percent: f64,
    #[serde(default)]
    pub used_ppm: i64,
    #[serde(default)]
    pub limit_ppm: i64,
    #[serde(rename = "resetsAt", alias = "resets_at")]
    pub resets_at: String,
    #[serde(default)]
    pub resets_at_ms: i64,
}

/// Concurrent 5-hour rolling, weekly, and monthly Go allowance windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoAllowanceWindows {
    pub rolling: GoAllowanceWindow,
    pub weekly: GoAllowanceWindow,
    pub monthly: GoAllowanceWindow,
}

/// Workspace reference embedded in OpenCode-compatible usage-limits responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWorkspaceInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "usageURL", alias = "usage_url")]
    pub usage_url: String,
}

/// Audience selector for a workspace monthly USD budget policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetAudienceType {
    Workspace,
    AllMembers,
    Tagged,
    Members,
    AllServiceAccounts,
    ServiceAccounts,
}

/// Whether a budget limit applies individually to each matched actor or combined across them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScope {
    Each,
    Combined,
}

/// Whether a budget limit applies across the matched model set or per individual model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPer {
    Set,
    Model,
}

/// Whether a budget policy applies to all billable spend or selected models/vendors/price-floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetCoverage {
    All,
    Models,
}

/// Current monthly spend summary for a single matched budget policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetUsageSummary {
    pub policy_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub audience_type: BudgetAudienceType,
    pub monthly_limit_micros: i64,
    pub spent_micros: i64,
    pub percent: f64,
    #[serde(alias = "resetsAt")]
    pub resets_at: String,
}

/// OpenCode-compatible `/api/experimental/usage/limits` & `/api/v1/billing/usage/limits` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsInfo {
    pub workspace: UsageWorkspaceInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<GoAllowanceWindows>,
    #[serde(default)]
    pub budgets: Vec<BudgetUsageSummary>,
    #[serde(default)]
    pub credit_balance_micros: i64,
    #[serde(default)]
    pub extra_usage_enabled: bool,
}

/// Detailed token breakdown attached to `usage.opencode.tokens`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeTokenBreakdown {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write_5m: u64,
    #[serde(default)]
    pub cache_write_1h: u64,
}

/// OpenCode billing detail attached under `usage.opencode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeUsageDetail {
    pub billing_source: String,
    pub list_cost: f64,
    #[serde(default)]
    pub estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
    pub tokens: OpenCodeTokenBreakdown,
}

/// Per-response cost telemetry envelope merged into gateway `usage` payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCostEnvelope {
    pub cost: f64,
    pub opencode: OpenCodeUsageDetail,
}

/// Workspace automatic credit top-up configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRechargeRule {
    pub enabled: bool,
    pub trigger_usd_micros: i64,
    pub topup_usd_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

/// Workspace monthly USD budget policy matching V51 `billing_budget_policies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetPolicy {
    pub policy_id: String,
    pub workspace_id: String,
    pub audience_type: BudgetAudienceType,
    #[serde(default)]
    pub audience_targets: Vec<String>,
    pub scope: BudgetScope,
    pub per: BudgetPer,
    pub coverage: BudgetCoverage,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub vendors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price_floor_micros: Option<i64>,
    pub monthly_limit_micros: i64,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Ownership category of a workspace API key (`fb_sk_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyAccountKind {
    Personal,
    ServiceAccount,
}

/// Permission tier assigned to a scoped workspace API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyPermissionLevel {
    All,
    Restricted,
    ReadOnly,
}

/// Granular resource scopes evaluated for restricted API keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApiKeyResourceScope {
    #[serde(rename = "models:read")]
    ModelsRead,
    #[serde(rename = "models:request")]
    ModelsRequest,
    #[serde(rename = "usage:read")]
    UsageRead,
    #[serde(rename = "budgets")]
    Budgets,
    #[serde(rename = "billing")]
    Billing,
    #[serde(rename = "providers")]
    Providers,
    #[serde(rename = "members")]
    Members,
    #[serde(rename = "self_keys")]
    SelfKeys,
}

impl ApiKeyResourceScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelsRead => "models:read",
            Self::ModelsRequest => "models:request",
            Self::UsageRead => "usage:read",
            Self::Budgets => "budgets",
            Self::Billing => "billing",
            Self::Providers => "providers",
            Self::Members => "members",
            Self::SelfKeys => "self_keys",
        }
    }

    pub const fn is_read_only_allowed(self) -> bool {
        matches!(self, Self::ModelsRead | Self::UsageRead)
    }
}

impl fmt::Display for ApiKeyResourceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApiKeyResourceScope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "models:read" => Ok(Self::ModelsRead),
            "models:request" => Ok(Self::ModelsRequest),
            "usage:read" => Ok(Self::UsageRead),
            "budgets" => Ok(Self::Budgets),
            "billing" => Ok(Self::Billing),
            "providers" => Ok(Self::Providers),
            "members" => Ok(Self::Members),
            "self_keys" => Ok(Self::SelfKeys),
            other => Err(format!("unknown api key resource scope: {other}")),
        }
    }
}

/// Workspace scoped API key record (`secret_once` is only populated on creation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedApiKey {
    pub key_id: String,
    pub workspace_id: String,
    pub owner_user_id: u64,
    pub account_kind: ApiKeyAccountKind,
    pub name: String,
    pub key_prefix: String,
    pub permission_level: ApiKeyPermissionLevel,
    #[serde(default)]
    pub scopes: Vec<ApiKeyResourceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at_ms: Option<i64>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_once: Option<String>,
}

/// Supported payment rails for Fabushi subscriptions and credit top-ups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingPaymentRail {
    Stripe,
    Alipay,
    Wechat,
    Credit,
    AppleIap,
    GooglePlay,
    Redeem,
}

impl BillingPaymentRail {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stripe => "stripe",
            Self::Alipay => "alipay",
            Self::Wechat => "wechat",
            Self::Credit => "credit",
            Self::AppleIap => "apple_iap",
            Self::GooglePlay => "google_play",
            Self::Redeem => "redeem",
        }
    }
}

impl fmt::Display for BillingPaymentRail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BillingPaymentRail {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stripe" => Ok(Self::Stripe),
            "alipay" => Ok(Self::Alipay),
            "wechat" => Ok(Self::Wechat),
            "credit" => Ok(Self::Credit),
            "apple_iap" | "apple-iap" => Ok(Self::AppleIap),
            "google_play" | "google-play" => Ok(Self::GooglePlay),
            "redeem" => Ok(Self::Redeem),
            other => Err(format!("unknown billing payment rail: {other}")),
        }
    }
}

/// Billing invoice / receipt record matching V51 `billing_invoices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingInvoice {
    pub invoice_id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    pub entry_kind: String,
    pub rail: BillingPaymentRail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_invoice_id: Option<String>,
    pub currency: String,
    pub subtotal_micros: i64,
    pub fee_micros: i64,
    pub total_micros: i64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_at_ms: Option<i64>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credited_usd_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_days: Option<u32>,
}

/// Active or historical subscription state matching V51 `billing_subscriptions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingSubscriptionInfo {
    pub sub_id: String,
    pub workspace_id: String,
    pub subscriber_user_id: u64,
    pub plan_id: BillingPlanId,
    pub status: String,
    pub seat_count: u32,
    pub payment_rail: BillingPaymentRail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_sub_id: Option<String>,
    pub current_period_start_ms: i64,
    pub current_period_end_ms: i64,
    #[serde(default)]
    pub cancel_at_period_end: bool,
    #[serde(default)]
    pub retry_attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Request payload to initiate a subscription, time-pass, or prepaid credit checkout session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<BillingPlanId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_usd_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_count: Option<u32>,
    pub rail: BillingPaymentRail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_days: Option<u32>,
}

/// Response returned after creating a multi-rail checkout session or payment order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutResponse {
    pub checkout_id: String,
    pub order_id: String,
    pub rail: BillingPaymentRail,
    pub status: String,
    pub currency: String,
    pub subtotal_micros: i64,
    pub fee_micros: i64,
    pub total_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_code_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_string: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credited_usd_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cny_per_usd_fen: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_url: Option<String>,
}

/// Runtime availability and capability flags for a server-configured payment rail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentRailAvailability {
    pub rail: BillingPaymentRail,
    pub configured: bool,
    pub supports_subscription: bool,
    pub supports_credits: bool,
    pub supports_time_pass: bool,
    pub default_currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Dynamic hosted model catalog entry shared between server inference gateway and clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedModelDescriptor {
    pub model_id: String,
    pub vendor: String,
    pub display_name: String,
    pub tier: String,
    #[serde(default)]
    pub is_free: bool,
    #[serde(default)]
    pub included_in_go: bool,
    #[serde(default)]
    pub available: bool,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_monthly_cap_micros: Option<i64>,
    #[serde(default)]
    pub context_window: u64,
}

/// Pollable order & invoice settlement status returned by `GET /api/v1/billing/orders/{order_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderStatusResponse {
    pub order_id: String,
    pub invoice_id: String,
    pub status: String,
    pub rail: BillingPaymentRail,
    pub currency: String,
    pub total_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credited_usd_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<BillingPlanId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Customer self-service billing portal redirect URL response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingPortalResponse {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Comprehensive workspace billing summary returned by `GET /api/v1/billing/summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BillingSummary {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_name: Option<String>,
    pub plan_tier: BillingPlanId,
    pub currency: String,
    pub credit_balance_micros: i64,
    #[serde(default)]
    pub credit_limit_micros: i64,
    #[serde(default)]
    pub invoiced_billing: bool,
    #[serde(default)]
    pub extra_usage_enabled: bool,
    #[serde(default)]
    pub pay_sub_with_credit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_recharge: Option<AutoRechargeRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<BillingSubscriptionInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_usage: Option<GoAllowanceWindows>,
    #[serde(default)]
    pub invoices: Vec<BillingInvoice>,
    #[serde(default)]
    pub catalog: Vec<PlanCatalogEntry>,
    #[serde(default)]
    pub available_rails: Vec<PaymentRailAvailability>,
    #[serde(default)]
    pub cny_per_usd_fen: i64,
    #[serde(default)]
    pub hosted_gateway_ready: bool,
    #[serde(default)]
    pub hosted_models_count: u32,
    #[serde(default)]
    pub free_daily_requests_used: u32,
    #[serde(default)]
    pub free_daily_requests_limit: u32,
}

/// Request payload to redeem a promotional plan-days or credit grant code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedeemCodeRequest {
    pub code: String,
}

/// Result returned after atomically redeeming a promo/gift code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedeemCodeResponse {
    pub ok: bool,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_plan: Option<BillingPlanId>,
    #[serde(default)]
    pub granted_days: u32,
    #[serde(default)]
    pub granted_credit_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub new_credit_balance_micros: i64,
}

/// Single metered inference usage row emitted by CSV/JSON usage exports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingUsageExportRow {
    pub event_id: String,
    pub timestamp_rfc3339: String,
    pub workspace_id: String,
    pub user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub billing_source: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub list_cost_micros: i64,
    pub charged_micros: i64,
    pub allowance_ppm: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// Workspace-shared BYOK provider metadata (`console-<slug>`) without raw upstream credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceByokProvider {
    pub slug: String,
    pub workspace_id: String,
    pub provider_kind: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub send_identity: bool,
    pub enabled: bool,
    #[serde(default)]
    pub models: Vec<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}
