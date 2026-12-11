//! Canonical Wire Contracts for Fabushi MiniApp Login (OpenID / UnionID / OAuth2 + PKCE / OIDC
//! ES256 ID Tokens) and Dual-Rail Payments (Fabushi Stars + Alipay / WeChat Pay / Stripe,
//! Pre-Checkout Callbacks, Merchant Settlement Ledger, Refunds, and Signed Webhooks).
//!
//! All DTOs serialize in canonical `snake_case` (matching OAuth2/OIDC and `/api/v1/fabushi/*`
//! HTTP APIs) and accept `camelCase` aliases on deserialization for JS/TS/host bridge parity.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::miniapp_package_contracts::AppPlatform;

fn default_settlement_currency() -> String { "XTR".to_string() }
fn default_bearer() -> String { "Bearer".to_string() }
fn default_one() -> u32 { 1 }

// ---------------------------------------------------------------------------
// Core Payment & Compliance Enums (Single Source of Truth across Proto & Crypto)
// ---------------------------------------------------------------------------

/// Classification of goods/services sold inside a MiniApp (governs mobile IAP compliance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppGoodsType {
    /// Virtual items, AI credits, unlocks, or digital subscriptions.
    #[default]
    Digital,
    /// Tangible shipped goods.
    Physical,
    /// Real-world offline/human services.
    Service,
}

impl MiniAppGoodsType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Digital => "digital",
            Self::Physical => "physical",
            Self::Service => "service",
        }
    }
}

impl fmt::Display for MiniAppGoodsType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for MiniAppGoodsType {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "digital" => Ok(Self::Digital),
            "physical" => Ok(Self::Physical),
            "service" => Ok(Self::Service),
            other => Err(format!("unknown miniapp goods type: {other}")),
        }
    }
}

/// Host platform executing the MiniApp checkout flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppPlatform {
    #[default]
    Desktop,
    Ios,
    Android,
    Web,
}

impl MiniAppPlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Web => "web",
        }
    }
}

impl fmt::Display for MiniAppPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for MiniAppPlatform {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "desktop" => Ok(Self::Desktop),
            "ios" => Ok(Self::Ios),
            "android" => Ok(Self::Android),
            "web" | "extension" => Ok(Self::Web),
            other => Err(format!("unknown miniapp platform: {other}")),
        }
    }
}

impl From<AppPlatform> for MiniAppPlatform {
    fn from(platform: AppPlatform) -> Self {
        match platform {
            AppPlatform::Desktop => Self::Desktop,
            AppPlatform::Ios => Self::Ios,
            AppPlatform::Android => Self::Android,
            AppPlatform::Web | AppPlatform::Extension => Self::Web,
        }
    }
}

/// Supported payment rails for MiniApp checkout settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppPaymentRail {
    Stars,
    Alipay,
    #[serde(alias = "wechat_pay", alias = "wechatPay")]
    Wechat,
    Stripe,
}

impl MiniAppPaymentRail {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stars => "stars",
            Self::Alipay => "alipay",
            Self::Wechat => "wechat",
            Self::Stripe => "stripe",
        }
    }
}

impl fmt::Display for MiniAppPaymentRail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for MiniAppPaymentRail {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stars" | "xtr" => Ok(Self::Stars),
            "alipay" => Ok(Self::Alipay),
            "wechat" | "wechat_pay" | "wechatpay" => Ok(Self::Wechat),
            "stripe" => Ok(Self::Stripe),
            other => Err(format!("unknown miniapp payment rail: {other}")),
        }
    }
}

/// Authoritative server-side lifecycle status of a MiniApp payment order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppOrderStatus {
    #[default]
    Created,
    #[serde(alias = "pendingPay")]
    PendingPay,
    #[serde(alias = "preCheckout")]
    PreCheckout,
    Paid,
    Refunding,
    Refunded,
    #[serde(alias = "partiallyRefunded")]
    PartiallyRefunded,
    Closed,
    Expired,
}

impl MiniAppOrderStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::PendingPay => "pending_pay",
            Self::PreCheckout => "pre_checkout",
            Self::Paid => "paid",
            Self::Refunding => "refunding",
            Self::Refunded => "refunded",
            Self::PartiallyRefunded => "partially_refunded",
            Self::Closed => "closed",
            Self::Expired => "expired",
        }
    }

    /// Returns `true` when no further payment or refund transitions can occur.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Refunded | Self::Closed | Self::Expired)
    }
}

impl fmt::Display for MiniAppOrderStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for MiniAppOrderStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "created" => Ok(Self::Created),
            "pending_pay" | "pendingpay" => Ok(Self::PendingPay),
            "pre_checkout" | "precheckout" => Ok(Self::PreCheckout),
            "paid" => Ok(Self::Paid),
            "refunding" => Ok(Self::Refunding),
            "refunded" => Ok(Self::Refunded),
            "partially_refunded" | "partiallyrefunded" => Ok(Self::PartiallyRefunded),
            "closed" => Ok(Self::Closed),
            "expired" => Ok(Self::Expired),
            other => Err(format!("unknown miniapp order status: {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// App Credentials & Merchant Onboarding / Settlement DTOs
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppCredentialsCreateRequest {
    #[serde(default, alias = "developerOrgId", skip_serializing_if = "Option::is_none")]
    pub developer_org_id: Option<String>,
    #[serde(default, alias = "allowedRedirectUris")]
    pub allowed_redirect_uris: Vec<String>,
    #[serde(default, alias = "webhookUrl", skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default, alias = "preCheckoutUrl", skip_serializing_if = "Option::is_none")]
    pub pre_checkout_url: Option<String>,
    #[serde(default, alias = "rotateSecret")]
    pub rotate_secret: bool,
    #[serde(default, alias = "rotateWebhookSecret")]
    pub rotate_webhook_secret: bool,
}

/// Response body for `/api/v1/fabushi/apps/{app_id}/credentials`.
/// Secrets are hashed at rest; `app_secret` and `webhook_secret` appear strictly once on mint/rotate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppCredentialsResponse {
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "developerOrgId")] pub developer_org_id: String,
    #[serde(default, alias = "appSecretPrefix")] pub app_secret_prefix: String,
    #[serde(default, alias = "appSecret", skip_serializing_if = "Option::is_none")]
    pub app_secret: Option<String>,
    #[serde(default, alias = "webhookSecret", skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    #[serde(default, alias = "allowedRedirectUris")] pub allowed_redirect_uris: Vec<String>,
    #[serde(default, alias = "webhookUrl", skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default, alias = "preCheckoutUrl", skip_serializing_if = "Option::is_none")]
    pub pre_checkout_url: Option<String>,
    #[serde(default, alias = "createdAtMs")] pub created_at_ms: i64,
    #[serde(default, alias = "updatedAtMs")] pub updated_at_ms: i64,
}

/// Request body for `POST /api/v1/fabushi/merchants/register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerchantRegisterRequest {
    #[serde(alias = "merchantName")] pub merchant_name: String,
    #[serde(default, alias = "developerOrgId", skip_serializing_if = "Option::is_none")]
    pub developer_org_id: Option<String>,
    #[serde(default, alias = "contactEmail", skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default = "default_settlement_currency", alias = "settlementCurrency")]
    pub settlement_currency: String,
    #[serde(default, alias = "payoutDestination", skip_serializing_if = "Option::is_none")]
    pub payout_destination: Option<String>,
    #[serde(default, alias = "webhookUrl", skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

/// Merchant profile & settlement balance summary returned by `/api/v1/fabushi/merchants/me`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MerchantProfileDto {
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "ownerUserId")] pub owner_user_id: i64,
    #[serde(alias = "developerOrgId")] pub developer_org_id: String,
    #[serde(alias = "merchantName")] pub merchant_name: String,
    #[serde(default)] pub status: String,
    #[serde(default, alias = "feeBps")] pub fee_bps: u32,
    #[serde(default = "default_settlement_currency", alias = "settlementCurrency")]
    pub settlement_currency: String,
    #[serde(default, alias = "availableBalanceMinor")] pub available_balance_minor: i64,
    #[serde(default, alias = "pendingBalanceMinor")] pub pending_balance_minor: i64,
    #[serde(default, alias = "totalSettledMinor")] pub total_settled_minor: i64,
    #[serde(default, alias = "contactEmail", skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, alias = "webhookUrl", skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default, alias = "createdAtMs")] pub created_at_ms: i64,
    #[serde(default, alias = "updatedAtMs")] pub updated_at_ms: i64,
}

/// Immutable double-entry ledger line for a merchant settlement account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MerchantLedgerEntryDto {
    #[serde(alias = "entryId")] pub entry_id: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(default, alias = "orderId", skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(alias = "entryType")] pub entry_type: String,
    pub currency: String,
    #[serde(default, alias = "grossMinor")] pub gross_minor: i64,
    #[serde(default, alias = "feeMinor")] pub fee_minor: i64,
    #[serde(default, alias = "netMinor")] pub net_minor: i64,
    #[serde(default, alias = "balanceAfterMinor")] pub balance_after_minor: i64,
    #[serde(default)] pub description: String,
    #[serde(default, alias = "createdAtMs")] pub created_at_ms: i64,
}

/// Response body for `GET /api/v1/fabushi/merchants/ledger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MerchantLedgerResponse {
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(default, alias = "availableBalanceMinor")] pub available_balance_minor: i64,
    #[serde(default, alias = "pendingBalanceMinor")] pub pending_balance_minor: i64,
    #[serde(default)] pub entries: Vec<MerchantLedgerEntryDto>,
}

/// Request body for `POST /api/v1/fabushi/merchants/payouts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerchantPayoutRequest {
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub destination: Option<String>,
    #[serde(default, alias = "idempotencyKey", skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/merchants/payouts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MerchantPayoutResponse {
    #[serde(alias = "payoutId")] pub payout_id: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    pub status: String,
    #[serde(default)] pub destination: String,
    #[serde(default, alias = "balanceAfterMinor")] pub balance_after_minor: i64,
    #[serde(default, alias = "createdAtMs")] pub created_at_ms: i64,
}

// ---------------------------------------------------------------------------
// MiniApp Auth (`initData`, `auth.login`, `code2session`, `userinfo`, `scopes`)
// ---------------------------------------------------------------------------

/// Discovery document published at `GET /.well-known/fabushi-miniapp-openid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppOpenIdConfigurationResponse {
    pub issuer: String,
    #[serde(alias = "jwksUri")] pub jwks_uri: String,
    #[serde(alias = "code2sessionEndpoint")] pub code2session_endpoint: String,
    #[serde(alias = "userinfoEndpoint")] pub userinfo_endpoint: String,
    #[serde(default, alias = "idTokenSigningAlgValuesSupported")]
    pub id_token_signing_alg_values_supported: Vec<String>,
    #[serde(default, alias = "scopesSupported")] pub scopes_supported: Vec<String>,
    #[serde(default, alias = "codeChallengeMethodsSupported")]
    pub code_challenge_methods_supported: Vec<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/auth/init-data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppInitDataMintRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub nonce: Option<String>,
    #[serde(default, alias = "startParam", skip_serializing_if = "Option::is_none")]
    pub start_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<MiniAppPlatform>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/auth/init-data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppInitDataMintResponse {
    #[serde(alias = "initData")] pub init_data: String,
    #[serde(alias = "idToken")] pub id_token: String,
    #[serde(alias = "openId", alias = "openid")] pub open_id: String,
    #[serde(default, alias = "unionId", alias = "unionid", skip_serializing_if = "Option::is_none")]
    pub union_id: Option<String>,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "authDate")] pub auth_date: i64,
    #[serde(alias = "expiresAt")] pub expires_at: i64,
    #[serde(default)] pub scopes: Vec<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/auth/code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppAuthCodeRequest {
    #[serde(default)] pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub nonce: Option<String>,
    #[serde(default, alias = "codeChallenge", skip_serializing_if = "Option::is_none")]
    pub code_challenge: Option<String>,
    #[serde(default, alias = "codeChallengeMethod", skip_serializing_if = "Option::is_none")]
    pub code_challenge_method: Option<String>,
    #[serde(default, alias = "redirectUri", skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/auth/code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppAuthCodeResponse {
    pub code: String,
    #[serde(alias = "expiresIn")] pub expires_in: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub state: Option<String>,
    #[serde(alias = "appId")] pub app_id: String,
}

/// Request body for `POST /api/v1/fabushi/apps/auth/code2session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppCode2SessionRequest {
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "appSecret")] pub app_secret: String,
    pub code: String,
    #[serde(default, alias = "codeVerifier", skip_serializing_if = "Option::is_none")]
    pub code_verifier: Option<String>,
    #[serde(default, alias = "redirectUri", skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/auth/code2session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppCode2SessionResponse {
    #[serde(alias = "open_id", alias = "openId")] pub openid: String,
    #[serde(default, alias = "union_id", alias = "unionId", skip_serializing_if = "Option::is_none")]
    pub unionid: Option<String>,
    #[serde(alias = "idToken")] pub id_token: String,
    #[serde(alias = "accessToken")] pub access_token: String,
    #[serde(default = "default_bearer", alias = "tokenType")] pub token_type: String,
    #[serde(alias = "expiresIn")] pub expires_in: i64,
    #[serde(default)] pub scope: String,
}

/// Response body for `GET /api/v1/fabushi/apps/auth/userinfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppUserInfoResponse {
    #[serde(alias = "open_id", alias = "openId")] pub openid: String,
    #[serde(default, alias = "union_id", alias = "unionId", skip_serializing_if = "Option::is_none")]
    pub unionid: Option<String>,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(default, alias = "displayName", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub username: Option<String>,
    #[serde(default, alias = "avatarUrl", skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub email: Option<String>,
    #[serde(default, alias = "emailVerified", skip_serializing_if = "Option::is_none")]
    pub email_verified: Option<bool>,
    #[serde(default, alias = "phoneNumber", skip_serializing_if = "Option::is_none")]
    pub phone_number: Option<String>,
    #[serde(default, alias = "phoneVerified", skip_serializing_if = "Option::is_none")]
    pub phone_verified: Option<bool>,
    #[serde(default)] pub scopes: Vec<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/auth/scopes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppScopeGrantRequest {
    #[serde(default)] pub scopes: Vec<String>,
    #[serde(default)] pub revoke: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
}

/// Response body for `GET / POST /api/v1/fabushi/apps/{app_id}/auth/scopes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppScopesResponse {
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(default, alias = "grantedScopes", alias = "scopes")] pub granted_scopes: Vec<String>,
    #[serde(default, alias = "updatedAtMs")] pub updated_at_ms: i64,
}

// ---------------------------------------------------------------------------
// MiniApp Payment Orders, Checkout, Pre-Checkout, Refunds & Webhooks DTOs
// ---------------------------------------------------------------------------

/// Itemized line entry displayed in the Host Native Payment Sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppOrderLineItem {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub sku: Option<String>,
    pub label: String,
    #[serde(default = "default_one")] pub quantity: u32,
    #[serde(alias = "unitAmountMinor")] pub unit_amount_minor: i64,
    #[serde(alias = "totalAmountMinor")] pub total_amount_minor: i64,
}

/// Request body for `POST /api/v1/fabushi/apps/payments/orders` (merchant server-to-server).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateMiniAppOrderRequest {
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(default, alias = "appSecret", skip_serializing_if = "Option::is_none")]
    pub app_secret: Option<String>,
    #[serde(alias = "outTradeNo")] pub out_trade_no: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    #[serde(default, alias = "goodsType")] pub goods_type: MiniAppGoodsType,
    #[serde(default, alias = "buyerOpenId", alias = "buyer_openid", skip_serializing_if = "Option::is_none")]
    pub buyer_open_id: Option<String>,
    #[serde(default, alias = "lineItems")] pub line_items: Vec<MiniAppOrderLineItem>,
    #[serde(default, alias = "notifyUrl", skip_serializing_if = "Option::is_none")]
    pub notify_url: Option<String>,
    #[serde(default, alias = "preCheckoutUrl", skip_serializing_if = "Option::is_none")]
    pub pre_checkout_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub metadata: Option<Value>,
    #[serde(default, alias = "ttlSecs", skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<i64>,
    #[serde(default, alias = "isSubscription")] pub is_subscription: bool,
    #[serde(default, alias = "subscriptionPeriodSecs", skip_serializing_if = "Option::is_none")]
    pub subscription_period_secs: Option<i64>,
}

/// Response body for `POST /api/v1/fabushi/apps/payments/orders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateMiniAppOrderResponse {
    #[serde(alias = "orderId")] pub order_id: String,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "outTradeNo")] pub out_trade_no: String,
    pub status: MiniAppOrderStatus,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    #[serde(alias = "goodsType")] pub goods_type: MiniAppGoodsType,
    #[serde(alias = "payToken")] pub pay_token: String,
    #[serde(alias = "expiresAtMs")] pub expires_at_ms: i64,
    #[serde(alias = "createdAtMs")] pub created_at_ms: i64,
}

/// Authoritative server order view rendered by the Host Native Payment Sheet
/// (`GET /api/v1/fabushi/apps/payments/orders/{order_id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppOrderDetailResponse {
    #[serde(alias = "orderId")] pub order_id: String,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "appName")] pub app_name: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "merchantName")] pub merchant_name: String,
    #[serde(alias = "outTradeNo")] pub out_trade_no: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    pub status: MiniAppOrderStatus,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    #[serde(alias = "goodsType")] pub goods_type: MiniAppGoodsType,
    #[serde(default, alias = "lineItems")] pub line_items: Vec<MiniAppOrderLineItem>,
    #[serde(default, alias = "allowedRails")] pub allowed_rails: Vec<MiniAppPaymentRail>,
    #[serde(default, alias = "selectedRail", skip_serializing_if = "Option::is_none")]
    pub selected_rail: Option<MiniAppPaymentRail>,
    #[serde(default, alias = "buyerStarsBalance", skip_serializing_if = "Option::is_none")]
    pub buyer_stars_balance: Option<i64>,
    #[serde(default, alias = "refundedMinor")] pub refunded_minor: i64,
    #[serde(default, alias = "receiptId", skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(default, alias = "isSubscription")] pub is_subscription: bool,
    #[serde(alias = "expiresAtMs")] pub expires_at_ms: i64,
    #[serde(default, alias = "paidAtMs", skip_serializing_if = "Option::is_none")]
    pub paid_at_ms: Option<i64>,
    #[serde(alias = "createdAtMs")] pub created_at_ms: i64,
}

/// Request body for `POST /api/v1/fabushi/apps/payments/orders/{order_id}/pay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayMiniAppOrderRequest {
    #[serde(alias = "payToken")] pub pay_token: String,
    #[serde(alias = "preferredRail", alias = "preferred_rail")] pub rail: MiniAppPaymentRail,
    #[serde(default)] pub platform: MiniAppPlatform,
    #[serde(default, alias = "idempotencyKey", skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, alias = "returnUrl", skip_serializing_if = "Option::is_none")]
    pub return_url: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/payments/orders/{order_id}/pay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayMiniAppOrderResponse {
    #[serde(alias = "orderId")] pub order_id: String,
    pub status: MiniAppOrderStatus,
    pub rail: MiniAppPaymentRail,
    pub currency: String,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    #[serde(default, alias = "paidAtMs", skip_serializing_if = "Option::is_none")]
    pub paid_at_ms: Option<i64>,
    #[serde(default, alias = "receiptId", skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(default, alias = "checkoutUrl", skip_serializing_if = "Option::is_none")]
    pub checkout_url: Option<String>,
    #[serde(default, alias = "qrCodeUrl", skip_serializing_if = "Option::is_none")]
    pub qr_code_url: Option<String>,
    #[serde(default, alias = "clientSecret", skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, alias = "orderString", skip_serializing_if = "Option::is_none")]
    pub order_string: Option<String>,
    #[serde(default, alias = "buyerStarsBalanceAfter", skip_serializing_if = "Option::is_none")]
    pub buyer_stars_balance_after: Option<i64>,
}

/// Request body for `POST /api/v1/fabushi/apps/payments/orders/{order_id}/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CancelMiniAppOrderRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
}

/// Request body for `POST /api/v1/fabushi/apps/payments/refunds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefundMiniAppOrderRequest {
    #[serde(alias = "orderId")] pub order_id: String,
    #[serde(default, alias = "amountMinor", skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
    #[serde(default, alias = "idempotencyKey", skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/payments/refunds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefundMiniAppOrderResponse {
    #[serde(alias = "refundId")] pub refund_id: String,
    #[serde(alias = "orderId")] pub order_id: String,
    pub status: MiniAppOrderStatus,
    #[serde(alias = "refundedAmountMinor")] pub refunded_amount_minor: i64,
    #[serde(alias = "totalRefundedMinor")] pub total_refunded_minor: i64,
    pub currency: String,
    pub rail: MiniAppPaymentRail,
    #[serde(alias = "createdAtMs")] pub created_at_ms: i64,
}

/// Signed outbound callback posted to a merchant's `pre_checkout_url` before debiting funds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreCheckoutCallbackPayload {
    #[serde(alias = "eventId")] pub event_id: String,
    #[serde(alias = "orderId")] pub order_id: String,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "outTradeNo")] pub out_trade_no: String,
    #[serde(alias = "buyerOpenId", alias = "buyer_openid")] pub buyer_open_id: String,
    #[serde(alias = "amountMinor")] pub amount_minor: i64,
    pub currency: String,
    pub rail: MiniAppPaymentRail,
    #[serde(alias = "goodsType")] pub goods_type: MiniAppGoodsType,
    #[serde(alias = "timestampSecs")] pub timestamp_secs: i64,
}

/// Expected merchant response to [`PreCheckoutCallbackPayload`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PreCheckoutCallbackResponse {
    pub ok: bool,
    #[serde(default, alias = "errorMessage", skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Signed webhook event delivered to a merchant's `notify_url` / `webhook_url` on settlement,
/// refund, or closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerchantPaymentWebhookEvent {
    #[serde(alias = "eventId")] pub event_id: String,
    #[serde(alias = "eventType")] pub event_type: String,
    #[serde(alias = "orderId")] pub order_id: String,
    #[serde(alias = "appId")] pub app_id: String,
    #[serde(alias = "merchantId")] pub merchant_id: String,
    #[serde(alias = "outTradeNo")] pub out_trade_no: String,
    #[serde(default, alias = "buyerOpenId", alias = "buyer_openid", skip_serializing_if = "Option::is_none")]
    pub buyer_open_id: Option<String>,
    pub status: MiniAppOrderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub rail: Option<MiniAppPaymentRail>,
    pub currency: String,
    #[serde(alias = "grossMinor")] pub gross_minor: i64,
    #[serde(default, alias = "platformFeeMinor")] pub platform_fee_minor: i64,
    #[serde(default, alias = "merchantNetMinor")] pub merchant_net_minor: i64,
    #[serde(default, alias = "refundId", skip_serializing_if = "Option::is_none")]
    pub refund_id: Option<String>,
    #[serde(default, alias = "receiptId", skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(alias = "occurredAtMs")] pub occurred_at_ms: i64,
}

// ---------------------------------------------------------------------------
// Signed Offline Entitlement Lease Contracts (`fabushi-entitlement+jwt`)
// ---------------------------------------------------------------------------

/// Authoritative entitlement grant classification for a Fabushi MiniApp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppEntitlementKind {
    #[default]
    Free,
    Owner,
    Purchased,
    Subscription,
    Trial,
}

impl MiniAppEntitlementKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Owner => "owner",
            Self::Purchased => "purchased",
            Self::Subscription => "subscription",
            Self::Trial => "trial",
        }
    }
}

impl fmt::Display for MiniAppEntitlementKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MiniAppEntitlementKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "free" => Ok(Self::Free),
            "owner" => Ok(Self::Owner),
            "purchased" | "one_time" | "onetime" => Ok(Self::Purchased),
            "subscription" => Ok(Self::Subscription),
            "trial" => Ok(Self::Trial),
            other => Err(format!("unknown miniapp entitlement kind: {other}")),
        }
    }
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/entitlement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppEntitlementIssueRequest {
    #[serde(default, alias = "deviceId", skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, alias = "appVersion", skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/entitlement` and `payments.getEntitlement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppEntitlementResponse {
    #[serde(alias = "appId")]
    pub app_id: String,
    pub entitled: bool,
    #[serde(alias = "entitlementKind")]
    pub entitlement_kind: MiniAppEntitlementKind,
    #[serde(default, alias = "openId", alias = "openid", skip_serializing_if = "Option::is_none")]
    pub open_id: Option<String>,
    #[serde(default, alias = "planId", skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(default, alias = "orderId", skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, alias = "deviceId", skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, alias = "entitlementToken", skip_serializing_if = "Option::is_none")]
    pub entitlement_token: Option<String>,
    #[serde(alias = "issuedAt")]
    pub issued_at: i64,
    #[serde(alias = "expiresAt")]
    pub expires_at: i64,
    #[serde(default, alias = "subscriptionExpiresAt", skip_serializing_if = "Option::is_none")]
    pub subscription_expires_at: Option<i64>,
    #[serde(default, alias = "pricingModel", skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
}

