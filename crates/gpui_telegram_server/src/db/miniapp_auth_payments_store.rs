//! SQLite persistence and atomic settlement transactions for Fabushi MiniApp Login
//! (`openid` / `unionid`, one-time auth codes, scoped tokens, user scopes) and Dual-Rail
//! Payments (merchants, orders, Stars wallet atomic debit/refund, fiat webhook settlement,
//! double-entry merchant ledger, and signed webhook deliveries).

use std::str::FromStr;

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
use fabushi_subscription::miniapp_auth::{
    CanonicalMiniAppScope, generate_miniapp_secret, hash_one_time_secret, verify_pkce_s256,
};
use fabushi_subscription::miniapp_payments::{
    MiniAppGoodsType, MiniAppOrderStatus, MiniAppPaymentRail, MiniAppPlatform,
    compute_payment_split, is_rail_allowed,
};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    AppCredentialsResponse, MerchantLedgerEntryDto, MerchantLedgerResponse, MerchantPayoutResponse,
    MerchantProfileDto, MiniAppOrderLineItem, RefundMiniAppOrderResponse,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::db::ServerDatabase;

const WHSEC_ENC_PREFIX: &str = "enc:v1:";
pub const DEFAULT_MERCHANT_FEE_BPS: u32 = 500;
/// Canonical first-party merchant identifier for official Fabushi flagship MiniApps.
pub const OFFICIAL_FABUSHI_MERCHANT_ID: &str = "mch_fabushi_official";
/// Canonical developer organization identifier for official Fabushi flagship MiniApps.
pub const OFFICIAL_FABUSHI_ORG_ID: &str = "org_fabushi_official";
/// Canonical display name for the official Fabushi flagship merchant.
pub const OFFICIAL_FABUSHI_MERCHANT_NAME: &str = "Fabushi Official";
/// System owner user ID reserved for first-party seeded flagship merchant & credentials.
pub const OFFICIAL_FABUSHI_OWNER_USER_ID: i64 = 0;

/// Additive SQLite migration v60 creating STRICT tables for MiniApp Auth & Dual-Rail Payments.
pub const MIGRATION_V60_MINIAPP_AUTH_PAYMENTS: &str = r#"
CREATE TABLE IF NOT EXISTS miniapp_merchants (
    merchant_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL UNIQUE,
    developer_org_id TEXT NOT NULL,
    merchant_name TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    fee_bps INTEGER NOT NULL DEFAULT 500,
    settlement_currency TEXT NOT NULL DEFAULT 'XTR',
    available_balance_minor INTEGER NOT NULL DEFAULT 0,
    pending_balance_minor INTEGER NOT NULL DEFAULT 0,
    total_settled_minor INTEGER NOT NULL DEFAULT 0,
    contact_email TEXT,
    payout_destination TEXT,
    webhook_url TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_merchants_org
    ON miniapp_merchants(developer_org_id);

CREATE TABLE IF NOT EXISTS miniapp_app_credentials (
    app_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    merchant_id TEXT,
    developer_org_id TEXT NOT NULL,
    app_secret_prefix TEXT NOT NULL,
    app_secret_hash TEXT NOT NULL,
    webhook_secret_enc TEXT NOT NULL,
    allowed_redirect_uris_json TEXT NOT NULL DEFAULT '[]',
    webhook_url TEXT,
    pre_checkout_url TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_app_creds_owner
    ON miniapp_app_credentials(owner_user_id);
CREATE INDEX IF NOT EXISTS idx_miniapp_app_creds_org
    ON miniapp_app_credentials(developer_org_id);

CREATE TABLE IF NOT EXISTS miniapp_auth_codes (
    code_hash TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    scopes_json TEXT NOT NULL DEFAULT '["openid"]',
    code_challenge TEXT,
    code_challenge_method TEXT,
    state TEXT,
    nonce TEXT,
    redirect_uri TEXT,
    expires_at_ms INTEGER NOT NULL,
    consumed_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_auth_codes_app_user
    ON miniapp_auth_codes(app_id, user_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS miniapp_auth_tokens (
    token_hash TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    scopes_json TEXT NOT NULL DEFAULT '["openid"]',
    expires_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_auth_tokens_app_user
    ON miniapp_auth_tokens(app_id, user_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS miniapp_user_scopes (
    user_id INTEGER NOT NULL,
    app_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    granted INTEGER NOT NULL DEFAULT 1,
    reason TEXT,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, app_id, scope)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_user_scopes_lookup
    ON miniapp_user_scopes(user_id, app_id);

CREATE TABLE IF NOT EXISTS miniapp_payment_orders (
    order_id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    merchant_id TEXT NOT NULL,
    out_trade_no TEXT NOT NULL,
    idempotency_key TEXT,
    title TEXT NOT NULL,
    description TEXT,
    goods_type TEXT NOT NULL DEFAULT 'digital',
    currency TEXT NOT NULL,
    amount_minor INTEGER NOT NULL,
    fee_bps INTEGER NOT NULL DEFAULT 500,
    platform_fee_minor INTEGER NOT NULL DEFAULT 0,
    merchant_net_minor INTEGER NOT NULL DEFAULT 0,
    refunded_minor INTEGER NOT NULL DEFAULT 0,
    buyer_user_id INTEGER,
    buyer_open_id TEXT,
    selected_rail TEXT,
    status TEXT NOT NULL DEFAULT 'created',
    line_items_json TEXT NOT NULL DEFAULT '[]',
    pre_checkout_url TEXT,
    notify_url TEXT,
    metadata_json TEXT,
    is_subscription INTEGER NOT NULL DEFAULT 0,
    subscription_period_secs INTEGER,
    receipt_id TEXT,
    external_trade_no TEXT,
    expires_at_ms INTEGER NOT NULL,
    paid_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (app_id, out_trade_no)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_orders_merchant
    ON miniapp_payment_orders(merchant_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_orders_app_idem
    ON miniapp_payment_orders(app_id, idempotency_key);

CREATE TABLE IF NOT EXISTS miniapp_merchant_ledger (
    entry_id TEXT PRIMARY KEY,
    merchant_id TEXT NOT NULL,
    order_id TEXT,
    entry_type TEXT NOT NULL,
    currency TEXT NOT NULL,
    gross_minor INTEGER NOT NULL DEFAULT 0,
    fee_minor INTEGER NOT NULL DEFAULT 0,
    net_minor INTEGER NOT NULL DEFAULT 0,
    balance_after_minor INTEGER NOT NULL,
    idempotency_key TEXT UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_ledger_merchant
    ON miniapp_merchant_ledger(merchant_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_ledger_order
    ON miniapp_merchant_ledger(order_id);

CREATE TABLE IF NOT EXISTS miniapp_refunds (
    refund_id TEXT PRIMARY KEY,
    order_id TEXT NOT NULL,
    merchant_id TEXT NOT NULL,
    amount_minor INTEGER NOT NULL,
    fee_refund_minor INTEGER NOT NULL DEFAULT 0,
    net_debit_minor INTEGER NOT NULL DEFAULT 0,
    currency TEXT NOT NULL,
    rail TEXT NOT NULL,
    reason TEXT,
    idempotency_key TEXT UNIQUE,
    status TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_refunds_order
    ON miniapp_refunds(order_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS miniapp_webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    order_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    target_url TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    last_http_status INTEGER,
    last_error TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    next_retry_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_wh_order
    ON miniapp_webhook_deliveries(order_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_wh_status
    ON miniapp_webhook_deliveries(status, next_retry_at_ms);
"#;

/// Additive SQLite migration v68 creating STRICT `miniapp_entitlements` table for
/// paid `.fapp` download gating and ES256 signed offline entitlement leases.
pub const MIGRATION_V68_MINIAPP_ENTITLEMENTS: &str = r#"
CREATE TABLE IF NOT EXISTS miniapp_entitlements (
    entitlement_id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    entitlement_kind TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    plan_id TEXT,
    order_id TEXT,
    granted_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_entitlements_app_user
    ON miniapp_entitlements(app_id, user_id, status, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_entitlements_order
    ON miniapp_entitlements(order_id);
"#;

/// Persisted authoritative entitlement grant for a user on a Fabushi MiniApp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppEntitlementRecord {
    pub entitlement_id: String,
    pub app_id: String,
    pub user_id: UserId,
    pub entitlement_kind:
        gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind,
    pub status: String,
    pub plan_id: Option<String>,
    pub order_id: Option<String>,
    pub granted_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Structured storage error for MiniApp Auth & Payment operations.
#[derive(Debug, Error)]
pub enum MiniAppStoreError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("insufficient funds: {0}")]
    InsufficientFunds(String),
    #[error("expired: {0}")]
    Expired(String),
    #[error("already used: {0}")]
    AlreadyUsed(String),
    #[error("database error: {0}")]
    Database(String),
}

impl From<rusqlite::Error> for MiniAppStoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

impl From<TelegramError> for MiniAppStoreError {
    fn from(err: TelegramError) -> Self {
        Self::Database(err.to_string())
    }
}

fn derive_webhook_aead_key(master_key: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi:miniapp:webhook_secret_aead:v1:");
    hasher.update(master_key);
    hasher.finalize().into()
}

/// Encrypts a merchant `webhook_secret` at rest with ChaCha20-Poly1305 bound to `app_id`.
pub fn encrypt_webhook_secret(
    master_key: &[u8; 32],
    app_id: &str,
    plaintext: &str,
) -> Result<String, MiniAppStoreError> {
    let key = derive_webhook_aead_key(master_key);
    let cipher = ChaCha20Poly1305::new_from_slice(&key)
        .map_err(|e| MiniAppStoreError::Database(format!("webhook cipher init failed: {e}")))?;
    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| MiniAppStoreError::Database(format!("CSPRNG failed: {e}")))?;
    let aad = format!("fabushi:miniapp:whsec:v1:{app_id}");
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| MiniAppStoreError::Database(format!("webhook secret encrypt failed: {e}")))?;
    let mut blob = Vec::with_capacity(12 + ct.len());
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ct);
    Ok(format!(
        "{WHSEC_ENC_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    ))
}

/// Decrypts a merchant `webhook_secret` encrypted via [`encrypt_webhook_secret`].
pub fn decrypt_webhook_secret(
    master_key: &[u8; 32],
    app_id: &str,
    stored: &str,
) -> Result<String, MiniAppStoreError> {
    let Some(b64) = stored.strip_prefix(WHSEC_ENC_PREFIX) else {
        return Err(MiniAppStoreError::Database(
            "webhook secret ciphertext missing required enc:v1 prefix".into(),
        ));
    };
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| MiniAppStoreError::Database(format!("webhook secret decode failed: {e}")))?;
    if blob.len() < 13 {
        return Err(MiniAppStoreError::Database(
            "webhook secret ciphertext truncated".into(),
        ));
    }
    let key = derive_webhook_aead_key(master_key);
    let cipher = ChaCha20Poly1305::new_from_slice(&key)
        .map_err(|e| MiniAppStoreError::Database(format!("webhook cipher init failed: {e}")))?;
    let aad = format!("fabushi:miniapp:whsec:v1:{app_id}");
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&blob[..12]),
            Payload {
                msg: &blob[12..],
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| MiniAppStoreError::Database(format!("webhook secret decrypt failed: {e}")))?;
    String::from_utf8(plain)
        .map_err(|e| MiniAppStoreError::Database(format!("webhook secret invalid UTF-8: {e}")))
}

/// Stored MiniApp developer credentials row (hashes & AEAD-encrypted webhook secret only).
#[derive(Debug, Clone)]
pub struct MiniAppCredentialRecord {
    pub app_id: String,
    pub owner_user_id: i64,
    pub merchant_id: Option<String>,
    pub developer_org_id: String,
    pub app_secret_prefix: String,
    pub app_secret_hash: String,
    pub webhook_secret_enc: String,
    pub allowed_redirect_uris: Vec<String>,
    pub webhook_url: Option<String>,
    pub pre_checkout_url: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl MiniAppCredentialRecord {
    pub fn to_response(
        &self,
        one_time_app_secret: Option<String>,
        one_time_webhook_secret: Option<String>,
    ) -> AppCredentialsResponse {
        AppCredentialsResponse {
            app_id: self.app_id.clone(),
            developer_org_id: self.developer_org_id.clone(),
            app_secret_prefix: self.app_secret_prefix.clone(),
            app_secret: one_time_app_secret,
            webhook_secret: one_time_webhook_secret,
            allowed_redirect_uris: self.allowed_redirect_uris.clone(),
            webhook_url: self.webhook_url.clone(),
            pre_checkout_url: self.pre_checkout_url.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }
}

/// Input parameters for creating or updating MiniApp credentials.
pub struct UpsertAppCredentialsInput<'a> {
    pub app_id: &'a str,
    pub owner_user_id: UserId,
    pub merchant_id: Option<&'a str>,
    pub developer_org_id: &'a str,
    pub app_secret_prefix: Option<&'a str>,
    pub app_secret_hash: Option<&'a str>,
    pub webhook_secret_enc: Option<&'a str>,
    pub allowed_redirect_uris: &'a [String],
    pub webhook_url: Option<&'a str>,
    pub pre_checkout_url: Option<&'a str>,
    pub now_ms: i64,
}

/// Stored one-time authorization code row (hashed at rest).
#[derive(Debug, Clone)]
pub struct MiniAppAuthCodeRecord {
    pub code_hash: String,
    pub app_id: String,
    pub user_id: UserId,
    pub scopes: Vec<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub redirect_uri: Option<String>,
    pub expires_at_ms: i64,
    pub created_at_ms: i64,
}

/// Stored scoped MiniApp access token row (hashed at rest).
#[derive(Debug, Clone)]
pub struct MiniAppAuthTokenRecord {
    pub token_hash: String,
    pub app_id: String,
    pub user_id: UserId,
    pub scopes: Vec<String>,
    pub expires_at_ms: i64,
    pub created_at_ms: i64,
}

/// User profile & contact fields loaded for `/api/v1/fabushi/apps/auth/userinfo`.
#[derive(Debug, Clone)]
pub struct MiniAppUserContactRow {
    pub username: Option<String>,
    pub first_name: String,
    pub last_name: Option<String>,
    pub profile_photo_file_id: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    pub phone: Option<String>,
}

/// Authoritative MiniApp payment order record stored in `miniapp_payment_orders`.
#[derive(Debug, Clone)]
pub struct MiniAppPaymentOrderRecord {
    pub order_id: String,
    pub app_id: String,
    pub merchant_id: String,
    pub out_trade_no: String,
    pub title: String,
    pub description: Option<String>,
    pub goods_type: MiniAppGoodsType,
    pub currency: String,
    pub amount_minor: i64,
    pub fee_bps: u32,
    pub platform_fee_minor: i64,
    pub merchant_net_minor: i64,
    pub refunded_minor: i64,
    pub buyer_user_id: Option<UserId>,
    pub buyer_open_id: Option<String>,
    pub selected_rail: Option<MiniAppPaymentRail>,
    pub status: MiniAppOrderStatus,
    pub line_items: Vec<MiniAppOrderLineItem>,
    pub pre_checkout_url: Option<String>,
    pub notify_url: Option<String>,
    pub is_subscription: bool,
    pub receipt_id: Option<String>,
    pub expires_at_ms: i64,
    pub paid_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// Input parameters for creating a new MiniApp payment order.
pub struct CreatePaymentOrderInput<'a> {
    pub app_id: &'a str,
    pub merchant_id: &'a str,
    pub out_trade_no: &'a str,
    pub idempotency_key: Option<&'a str>,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub goods_type: MiniAppGoodsType,
    pub currency: &'a str,
    pub amount_minor: i64,
    pub fee_bps: u32,
    pub buyer_open_id: Option<&'a str>,
    pub line_items: &'a [MiniAppOrderLineItem],
    pub pre_checkout_url: Option<&'a str>,
    pub notify_url: Option<&'a str>,
    pub metadata_json: Option<&'a str>,
    pub is_subscription: bool,
    pub subscription_period_secs: Option<i64>,
    pub expires_at_ms: i64,
    pub now_ms: i64,
}

/// Result of an atomic Stars checkout settlement transaction.
#[derive(Debug, Clone)]
pub struct StarsSettlementOutcome {
    pub order: MiniAppPaymentOrderRecord,
    pub buyer_stars_balance_after: i64,
    pub is_fresh_settlement: bool,
}

/// Input parameters for an atomic order refund transaction.
pub struct RefundOrderInput<'a> {
    pub order_id: &'a str,
    pub merchant_id: &'a str,
    pub amount_minor: Option<i64>,
    pub reason: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub now_ms: i64,
}

/// Persistent merchant webhook delivery attempt record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MiniAppWebhookDeliveryRecord {
    pub delivery_id: String,
    pub order_id: String,
    pub event_id: String,
    pub event_type: String,
    pub target_url: String,
    pub payload_json: String,
    pub attempt_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_http_status: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

const MERCHANT_COLS: &str = "merchant_id, owner_user_id, developer_org_id, merchant_name, status, \
    fee_bps, settlement_currency, available_balance_minor, pending_balance_minor, \
    total_settled_minor, contact_email, webhook_url, created_at_ms, updated_at_ms";

const CRED_COLS: &str = "app_id, owner_user_id, merchant_id, developer_org_id, app_secret_prefix, \
    app_secret_hash, webhook_secret_enc, allowed_redirect_uris_json, webhook_url, \
    pre_checkout_url, created_at_ms, updated_at_ms";

const ORDER_COLS: &str = "order_id, app_id, merchant_id, out_trade_no, title, description, \
    goods_type, currency, amount_minor, fee_bps, platform_fee_minor, merchant_net_minor, \
    refunded_minor, buyer_user_id, buyer_open_id, selected_rail, status, line_items_json, \
    pre_checkout_url, notify_url, is_subscription, receipt_id, expires_at_ms, paid_at_ms, \
    created_at_ms";

fn row_to_merchant(row: &rusqlite::Row<'_>) -> rusqlite::Result<MerchantProfileDto> {
    Ok(MerchantProfileDto {
        merchant_id: row.get(0)?,
        owner_user_id: row.get(1)?,
        developer_org_id: row.get(2)?,
        merchant_name: row.get(3)?,
        status: row.get(4)?,
        fee_bps: row.get::<_, i64>(5)?.clamp(0, 10_000) as u32,
        settlement_currency: row.get(6)?,
        available_balance_minor: row.get(7)?,
        pending_balance_minor: row.get(8)?,
        total_settled_minor: row.get(9)?,
        contact_email: row.get(10)?,
        webhook_url: row.get(11)?,
        created_at_ms: row.get(12)?,
        updated_at_ms: row.get(13)?,
    })
}

fn row_to_cred(row: &rusqlite::Row<'_>) -> rusqlite::Result<MiniAppCredentialRecord> {
    let uris_json: String = row.get(7)?;
    let allowed_redirect_uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
    Ok(MiniAppCredentialRecord {
        app_id: row.get(0)?,
        owner_user_id: row.get(1)?,
        merchant_id: row.get(2)?,
        developer_org_id: row.get(3)?,
        app_secret_prefix: row.get(4)?,
        app_secret_hash: row.get(5)?,
        webhook_secret_enc: row.get(6)?,
        allowed_redirect_uris,
        webhook_url: row.get(8)?,
        pre_checkout_url: row.get(9)?,
        created_at_ms: row.get(10)?,
        updated_at_ms: row.get(11)?,
    })
}

fn row_to_order(row: &rusqlite::Row<'_>) -> rusqlite::Result<MiniAppPaymentOrderRecord> {
    let goods_str: String = row.get(6)?;
    let rail_opt: Option<String> = row.get(15)?;
    let status_str: String = row.get(16)?;
    let items_json: String = row.get(17)?;
    let buyer_uid_opt: Option<i64> = row.get(13)?;
    Ok(MiniAppPaymentOrderRecord {
        order_id: row.get(0)?,
        app_id: row.get(1)?,
        merchant_id: row.get(2)?,
        out_trade_no: row.get(3)?,
        title: row.get(4)?,
        description: row.get(5)?,
        goods_type: MiniAppGoodsType::from_str(&goods_str).unwrap_or(MiniAppGoodsType::Digital),
        currency: row.get(7)?,
        amount_minor: row.get(8)?,
        fee_bps: row.get::<_, i64>(9)?.clamp(0, 10_000) as u32,
        platform_fee_minor: row.get(10)?,
        merchant_net_minor: row.get(11)?,
        refunded_minor: row.get(12)?,
        buyer_user_id: buyer_uid_opt.map(|v| UserId(v.max(0) as u64)),
        buyer_open_id: row.get(14)?,
        selected_rail: rail_opt.and_then(|s| MiniAppPaymentRail::from_str(&s).ok()),
        status: MiniAppOrderStatus::from_str(&status_str).unwrap_or(MiniAppOrderStatus::Created),
        line_items: serde_json::from_str(&items_json).unwrap_or_default(),
        pre_checkout_url: row.get(18)?,
        notify_url: row.get(19)?,
        is_subscription: row.get::<_, i64>(20)? != 0,
        receipt_id: row.get(21)?,
        expires_at_ms: row.get(22)?,
        paid_at_ms: row.get(23)?,
        created_at_ms: row.get(24)?,
    })
}

fn query_order_by_id(
    conn: &Connection,
    order_id: &str,
) -> Result<Option<MiniAppPaymentOrderRecord>, MiniAppStoreError> {
    let sql = format!("SELECT {ORDER_COLS} FROM miniapp_payment_orders WHERE order_id = ?1");
    Ok(conn.query_row(&sql, params![order_id], row_to_order).optional()?)
}

fn canonical_sorted_scopes(mut raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for s in CanonicalMiniAppScope::ALL {
        let name = s.as_str();
        if name == "openid" || raw.iter().any(|r| r == name) {
            out.push(name.to_string());
        }
    }
    raw.clear();
    out
}

fn run_immediate_tx<T, F>(db: &ServerDatabase, f: F) -> Result<T, MiniAppStoreError>
where
    F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, MiniAppStoreError>,
{
    let mut outcome: Result<T, MiniAppStoreError> =
        Err(MiniAppStoreError::Database("transaction did not execute".into()));
    let pool_res = db.pool.with_writer(|conn| {
        let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            Ok(tx) => tx,
            Err(e) => {
                outcome = Err(MiniAppStoreError::from(e));
                return Ok(());
            }
        };
        match f(&tx) {
            Ok(val) => match tx.commit() {
                Ok(()) => outcome = Ok(val),
                Err(e) => outcome = Err(MiniAppStoreError::from(e)),
            },
            Err(err) => {
                let _ = tx.rollback();
                outcome = Err(err);
            }
        }
        Ok(())
    });
    if let Err(e) = pool_res {
        return Err(MiniAppStoreError::from(e));
    }
    outcome
}

impl ServerDatabase {
    // -----------------------------------------------------------------------
    // Official Flagship Merchant & App Credentials Seeding
    // -----------------------------------------------------------------------

    /// Idempotently seeds the official first-party merchant (`mch_fabushi_official`) and
    /// MiniApp credentials for `com.fabushi.global-dharma` so `code2session` and Dual-Rail
    /// Payment order creation work out-of-the-box in production.
    ///
    /// Honors `FABUSHI_GLOBAL_DHARMA_APP_SECRET` when configured (and updates the seeded
    /// `owner_user_id = 0` row if the configured env secret changes); otherwise generates
    /// and persists CSPRNG credentials once.
    pub fn seed_flagship_official_merchant_and_credentials(
        &self,
        miniapp_identity_secret: &[u8; 32],
    ) -> Result<bool, MiniAppStoreError> {
        let env_app_secret = std::env::var("FABUSHI_GLOBAL_DHARMA_APP_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let now_ms = chrono::Utc::now().timestamp_millis();

        run_immediate_tx(self, |tx| {
            let mut changed = false;

            let merchant_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM miniapp_merchants WHERE merchant_id = ?1",
                    params![OFFICIAL_FABUSHI_MERCHANT_ID],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);

            if !merchant_exists {
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO miniapp_merchants (
                        merchant_id, owner_user_id, developer_org_id, merchant_name, status,
                        fee_bps, settlement_currency, available_balance_minor,
                        pending_balance_minor, total_settled_minor, contact_email,
                        payout_destination, webhook_url, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, 'active', 0, 'XTR', 0, 0, 0, 'official@fabushi.app', NULL, NULL, ?5, ?5)",
                    params![
                        OFFICIAL_FABUSHI_MERCHANT_ID,
                        OFFICIAL_FABUSHI_OWNER_USER_ID,
                        OFFICIAL_FABUSHI_ORG_ID,
                        OFFICIAL_FABUSHI_MERCHANT_NAME,
                        now_ms,
                    ],
                )?;
                if inserted > 0 {
                    changed = true;
                }
            }

            let existing_cred: Option<MiniAppCredentialRecord> = {
                let sql =
                    format!("SELECT {CRED_COLS} FROM miniapp_app_credentials WHERE app_id = ?1");
                tx.query_row(&sql, params![FLAGSHIP_APP_ID], row_to_cred)
                    .optional()?
            };

            match existing_cred {
                None => {
                    let raw_app_secret = match env_app_secret.as_deref() {
                        Some(sec) => sec.to_string(),
                        None => generate_miniapp_secret("fb_app_", 32).map_err(|e| {
                            MiniAppStoreError::Database(format!(
                                "failed generating flagship app_secret: {e}"
                            ))
                        })?,
                    };
                    let app_secret_prefix: String = raw_app_secret.chars().take(14).collect();
                    let app_secret_hash = hash_one_time_secret(&raw_app_secret);

                    let raw_webhook_secret =
                        generate_miniapp_secret("fb_whsec_", 32).map_err(|e| {
                            MiniAppStoreError::Database(format!(
                                "failed generating flagship webhook_secret: {e}"
                            ))
                        })?;
                    let webhook_secret_enc = encrypt_webhook_secret(
                        miniapp_identity_secret,
                        FLAGSHIP_APP_ID,
                        &raw_webhook_secret,
                    )?;

                    tx.execute(
                        "INSERT INTO miniapp_app_credentials (
                            app_id, owner_user_id, merchant_id, developer_org_id,
                            app_secret_prefix, app_secret_hash, webhook_secret_enc,
                            allowed_redirect_uris_json, webhook_url, pre_checkout_url,
                            created_at_ms, updated_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '[]', NULL, NULL, ?8, ?8)",
                        params![
                            FLAGSHIP_APP_ID,
                            OFFICIAL_FABUSHI_OWNER_USER_ID,
                            OFFICIAL_FABUSHI_MERCHANT_ID,
                            OFFICIAL_FABUSHI_ORG_ID,
                            &app_secret_prefix,
                            &app_secret_hash,
                            &webhook_secret_enc,
                            now_ms,
                        ],
                    )?;
                    changed = true;
                }
                Some(prev) if prev.owner_user_id == OFFICIAL_FABUSHI_OWNER_USER_ID => {
                    let need_merchant_link =
                        prev.merchant_id.as_deref() != Some(OFFICIAL_FABUSHI_MERCHANT_ID);
                    if let Some(ref sec) = env_app_secret {
                        let env_hash = hash_one_time_secret(sec);
                        if prev.app_secret_hash != env_hash || need_merchant_link {
                            let prefix: String = sec.chars().take(14).collect();
                            tx.execute(
                                "UPDATE miniapp_app_credentials
                                 SET merchant_id = ?1, app_secret_prefix = ?2,
                                     app_secret_hash = ?3, updated_at_ms = ?4
                                 WHERE app_id = ?5 AND owner_user_id = ?6",
                                params![
                                    OFFICIAL_FABUSHI_MERCHANT_ID,
                                    &prefix,
                                    &env_hash,
                                    now_ms,
                                    FLAGSHIP_APP_ID,
                                    OFFICIAL_FABUSHI_OWNER_USER_ID,
                                ],
                            )?;
                            changed = true;
                        }
                    } else if need_merchant_link {
                        tx.execute(
                            "UPDATE miniapp_app_credentials
                             SET merchant_id = ?1, updated_at_ms = ?2
                             WHERE app_id = ?3 AND owner_user_id = ?4",
                            params![
                                OFFICIAL_FABUSHI_MERCHANT_ID,
                                now_ms,
                                FLAGSHIP_APP_ID,
                                OFFICIAL_FABUSHI_OWNER_USER_ID,
                            ],
                        )?;
                        changed = true;
                    }
                }
                Some(_) => {}
            }

            Ok(changed)
        })
    }

    // -----------------------------------------------------------------------
    // Merchant Profiles, Ledger & Payouts
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_upsert_merchant(
        &self,
        owner_user_id: UserId,
        developer_org_id: &str,
        merchant_name: &str,
        settlement_currency: &str,
        contact_email: Option<&str>,
        payout_destination: Option<&str>,
        webhook_url: Option<&str>,
        now_ms: i64,
    ) -> Result<MerchantProfileDto, MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT merchant_id FROM miniapp_merchants WHERE owner_user_id = ?1",
                    params![owner_user_id.0 as i64],
                    |r| r.get(0),
                )
                .optional()?;

            let merchant_id = if let Some(mid) = existing {
                tx.execute(
                    "UPDATE miniapp_merchants
                     SET developer_org_id = ?1, merchant_name = ?2, settlement_currency = ?3,
                         contact_email = COALESCE(?4, contact_email),
                         payout_destination = COALESCE(?5, payout_destination),
                         webhook_url = COALESCE(?6, webhook_url),
                         updated_at_ms = ?7
                     WHERE merchant_id = ?8",
                    params![
                        developer_org_id,
                        merchant_name,
                        settlement_currency,
                        contact_email,
                        payout_destination,
                        webhook_url,
                        now_ms,
                        &mid,
                    ],
                )?;
                mid
            } else {
                let new_id = format!("mch_{}", &Uuid::new_v4().simple().to_string()[..16]);
                tx.execute(
                    "INSERT INTO miniapp_merchants (
                        merchant_id, owner_user_id, developer_org_id, merchant_name, status,
                        fee_bps, settlement_currency, available_balance_minor,
                        pending_balance_minor, total_settled_minor, contact_email,
                        payout_destination, webhook_url, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, 0, 0, 0, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        &new_id,
                        owner_user_id.0 as i64,
                        developer_org_id,
                        merchant_name,
                        i64::from(DEFAULT_MERCHANT_FEE_BPS),
                        settlement_currency,
                        contact_email,
                        payout_destination,
                        webhook_url,
                        now_ms,
                    ],
                )?;
                new_id
            };

            tx.execute(
                "UPDATE miniapp_app_credentials
                 SET merchant_id = ?1, updated_at_ms = ?2
                 WHERE owner_user_id = ?3 AND (merchant_id IS NULL OR merchant_id = '')",
                params![&merchant_id, now_ms, owner_user_id.0 as i64],
            )?;

            let sql = format!("SELECT {MERCHANT_COLS} FROM miniapp_merchants WHERE merchant_id = ?1");
            let profile = tx.query_row(&sql, params![&merchant_id], row_to_merchant)?;
            Ok(profile)
        })
    }

    pub fn miniapp_get_merchant_by_owner(
        &self,
        owner_user_id: UserId,
    ) -> Result<Option<MerchantProfileDto>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            let sql =
                format!("SELECT {MERCHANT_COLS} FROM miniapp_merchants WHERE owner_user_id = ?1");
            out = conn
                .query_row(&sql, params![owner_user_id.0 as i64], row_to_merchant)
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    pub fn miniapp_get_merchant_by_id(
        &self,
        merchant_id: &str,
    ) -> Result<Option<MerchantProfileDto>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            let sql =
                format!("SELECT {MERCHANT_COLS} FROM miniapp_merchants WHERE merchant_id = ?1");
            out = conn
                .query_row(&sql, params![merchant_id], row_to_merchant)
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    pub fn miniapp_list_merchant_ledger(
        &self,
        merchant_id: &str,
        limit: usize,
    ) -> Result<MerchantLedgerResponse, MiniAppStoreError> {
        let cap = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        let mut resp = MerchantLedgerResponse::default();
        self.pool.with_reader(|conn| {
            let bal: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT available_balance_minor, pending_balance_minor
                     FROM miniapp_merchants WHERE merchant_id = ?1",
                    params![merchant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let (avail, pending) = bal.unwrap_or((0, 0));

            let mut stmt = conn
                .prepare(
                    "SELECT entry_id, merchant_id, order_id, entry_type, currency,
                            gross_minor, fee_minor, net_minor, balance_after_minor,
                            description, created_at_ms
                     FROM miniapp_merchant_ledger
                     WHERE merchant_id = ?1
                     ORDER BY created_at_ms DESC, entry_id DESC
                     LIMIT ?2",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let entries = stmt
                .query_map(params![merchant_id, cap], |r| {
                    Ok(MerchantLedgerEntryDto {
                        entry_id: r.get(0)?,
                        merchant_id: r.get(1)?,
                        order_id: r.get(2)?,
                        entry_type: r.get(3)?,
                        currency: r.get(4)?,
                        gross_minor: r.get(5)?,
                        fee_minor: r.get(6)?,
                        net_minor: r.get(7)?,
                        balance_after_minor: r.get(8)?,
                        description: r.get(9)?,
                        created_at_ms: r.get(10)?,
                    })
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| TelegramError::Database(e.to_string()))?;

            resp = MerchantLedgerResponse {
                merchant_id: merchant_id.to_string(),
                available_balance_minor: avail,
                pending_balance_minor: pending,
                entries,
            };
            Ok(())
        })?;
        Ok(resp)
    }

    pub fn miniapp_create_merchant_payout(
        &self,
        merchant_id: &str,
        amount_minor: i64,
        currency: &str,
        destination: Option<&str>,
        idempotency_key: Option<&str>,
        now_ms: i64,
    ) -> Result<MerchantPayoutResponse, MiniAppStoreError> {
        if amount_minor <= 0 {
            return Err(MiniAppStoreError::InvalidInput(
                "payout amount_minor must be positive".into(),
            ));
        }
        run_immediate_tx(self, |tx| {
            let scoped_idem = idempotency_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|k| format!("payout:{merchant_id}:{k}"));

            if let Some(ref idem) = scoped_idem {
                let existing: Option<(String, i64, String, String, i64, i64)> = tx
                    .query_row(
                        "SELECT entry_id, gross_minor, currency, description, balance_after_minor, created_at_ms
                         FROM miniapp_merchant_ledger
                         WHERE merchant_id = ?1 AND entry_type = 'payout' AND idempotency_key = ?2",
                        params![merchant_id, idem],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                    )
                    .optional()?;
                if let Some((pid, gross, cur, desc, bal_after, created)) = existing {
                    return Ok(MerchantPayoutResponse {
                        payout_id: pid,
                        merchant_id: merchant_id.to_string(),
                        amount_minor: gross,
                        currency: cur,
                        status: "queued".to_string(),
                        destination: desc,
                        balance_after_minor: bal_after,
                        created_at_ms: created,
                    });
                }
            }

            let row: Option<(i64, Option<String>)> = tx
                .query_row(
                    "SELECT available_balance_minor, payout_destination
                     FROM miniapp_merchants WHERE merchant_id = ?1",
                    params![merchant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((avail, default_dest)) = row else {
                return Err(MiniAppStoreError::NotFound("merchant not found".into()));
            };
            if avail < amount_minor {
                return Err(MiniAppStoreError::InsufficientFunds(format!(
                    "available balance ({avail}) is less than requested payout ({amount_minor})"
                )));
            }
            let resolved_dest = destination
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or(default_dest)
                .unwrap_or_else(|| "default_settlement_account".to_string());

            let new_avail = avail - amount_minor;
            tx.execute(
                "UPDATE miniapp_merchants
                 SET available_balance_minor = ?1, updated_at_ms = ?2
                 WHERE merchant_id = ?3",
                params![new_avail, now_ms, merchant_id],
            )?;

            let payout_id = format!("payout_{}", &Uuid::new_v4().simple().to_string()[..20]);
            tx.execute(
                "INSERT INTO miniapp_merchant_ledger (
                    entry_id, merchant_id, order_id, entry_type, currency,
                    gross_minor, fee_minor, net_minor, balance_after_minor,
                    idempotency_key, description, created_at_ms
                 ) VALUES (?1, ?2, NULL, 'payout', ?3, ?4, 0, ?5, ?6, ?7, ?8, ?9)",
                params![
                    &payout_id,
                    merchant_id,
                    currency,
                    amount_minor,
                    -amount_minor,
                    new_avail,
                    scoped_idem.as_deref(),
                    &resolved_dest,
                    now_ms,
                ],
            )?;

            Ok(MerchantPayoutResponse {
                payout_id,
                merchant_id: merchant_id.to_string(),
                amount_minor,
                currency: currency.to_string(),
                status: "queued".to_string(),
                destination: resolved_dest,
                balance_after_minor: new_avail,
                created_at_ms: now_ms,
            })
        })
    }

    pub fn miniapp_list_merchant_payouts(
        &self,
        merchant_id: &str,
        limit: usize,
    ) -> Result<Vec<MerchantPayoutResponse>, MiniAppStoreError> {
        let cap = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        let mut out = Vec::new();
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT entry_id, gross_minor, currency, description, balance_after_minor, created_at_ms
                     FROM miniapp_merchant_ledger
                     WHERE merchant_id = ?1 AND entry_type = 'payout'
                     ORDER BY created_at_ms DESC LIMIT ?2",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            out = stmt
                .query_map(params![merchant_id, cap], |r| {
                    Ok(MerchantPayoutResponse {
                        payout_id: r.get(0)?,
                        merchant_id: merchant_id.to_string(),
                        amount_minor: r.get(1)?,
                        currency: r.get(2)?,
                        status: "queued".to_string(),
                        destination: r.get(3)?,
                        balance_after_minor: r.get(4)?,
                        created_at_ms: r.get(5)?,
                    })
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // App Credentials & Ownership Lookup
    // -----------------------------------------------------------------------

    pub fn miniapp_resolve_app_owner_and_title(
        &self,
        app_id: &str,
    ) -> Result<(Option<i64>, Option<String>), MiniAppStoreError> {
        let mut result = (None, None);
        self.pool.with_reader(|conn| {
            let fapp_row: Option<(i64, String)> = conn
                .query_row(
                    "SELECT publisher_user_id, title FROM fapp_packages
                     WHERE app_id = ?1 ORDER BY published_at_ms DESC, id DESC LIMIT 1",
                    params![app_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            if let Some((pub_uid, title)) = fapp_row {
                result = (if pub_uid > 0 { Some(pub_uid) } else { None }, Some(title));
                return Ok(());
            }
            let bot_app_row: Option<(i64, String)> = conn
                .query_row(
                    "SELECT b.owner_user_id, m.title
                     FROM mini_apps m
                     LEFT JOIN bots_registry b ON b.bot_user_id = m.bot_user_id
                     WHERE m.app_id = ?1 LIMIT 1",
                    params![app_id],
                    |r| Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(0), r.get(1)?)),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            if let Some((owner_uid, title)) = bot_app_row {
                result = (
                    if owner_uid > 0 { Some(owner_uid) } else { None },
                    Some(title),
                );
            }
            Ok(())
        })?;
        Ok(result)
    }

    pub fn miniapp_get_app_credentials(
        &self,
        app_id: &str,
    ) -> Result<Option<MiniAppCredentialRecord>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            let sql = format!("SELECT {CRED_COLS} FROM miniapp_app_credentials WHERE app_id = ?1");
            out = conn
                .query_row(&sql, params![app_id], row_to_cred)
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    pub fn miniapp_upsert_app_credentials(
        &self,
        input: UpsertAppCredentialsInput<'_>,
    ) -> Result<MiniAppCredentialRecord, MiniAppStoreError> {
        let uris_json = serde_json::to_string(input.allowed_redirect_uris)
            .unwrap_or_else(|_| "[]".to_string());
        run_immediate_tx(self, |tx| {
            let existing: Option<MiniAppCredentialRecord> = {
                let sql =
                    format!("SELECT {CRED_COLS} FROM miniapp_app_credentials WHERE app_id = ?1");
                tx.query_row(&sql, params![input.app_id], row_to_cred)
                    .optional()?
            };

            if let Some(prev) = existing {
                let next_prefix = input
                    .app_secret_prefix
                    .unwrap_or(prev.app_secret_prefix.as_str());
                let next_hash = input
                    .app_secret_hash
                    .unwrap_or(prev.app_secret_hash.as_str());
                let next_wh_enc = input
                    .webhook_secret_enc
                    .unwrap_or(prev.webhook_secret_enc.as_str());
                let next_merchant = input.merchant_id.or(prev.merchant_id.as_deref());
                let next_wh_url = input.webhook_url.or(prev.webhook_url.as_deref());
                let next_pre_url = input.pre_checkout_url.or(prev.pre_checkout_url.as_deref());

                tx.execute(
                    "UPDATE miniapp_app_credentials
                     SET merchant_id = ?1, developer_org_id = ?2,
                         app_secret_prefix = ?3, app_secret_hash = ?4,
                         webhook_secret_enc = ?5, allowed_redirect_uris_json = ?6,
                         webhook_url = ?7, pre_checkout_url = ?8, updated_at_ms = ?9
                     WHERE app_id = ?10",
                    params![
                        next_merchant,
                        input.developer_org_id,
                        next_prefix,
                        next_hash,
                        next_wh_enc,
                        &uris_json,
                        next_wh_url,
                        next_pre_url,
                        input.now_ms,
                        input.app_id,
                    ],
                )?;
            } else {
                let prefix = input.app_secret_prefix.ok_or_else(|| {
                    MiniAppStoreError::InvalidInput("missing initial app_secret_prefix".into())
                })?;
                let hash = input.app_secret_hash.ok_or_else(|| {
                    MiniAppStoreError::InvalidInput("missing initial app_secret_hash".into())
                })?;
                let wh_enc = input.webhook_secret_enc.ok_or_else(|| {
                    MiniAppStoreError::InvalidInput("missing initial webhook_secret_enc".into())
                })?;

                tx.execute(
                    "INSERT INTO miniapp_app_credentials (
                        app_id, owner_user_id, merchant_id, developer_org_id,
                        app_secret_prefix, app_secret_hash, webhook_secret_enc,
                        allowed_redirect_uris_json, webhook_url, pre_checkout_url,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                    params![
                        input.app_id,
                        input.owner_user_id.0 as i64,
                        input.merchant_id,
                        input.developer_org_id,
                        prefix,
                        hash,
                        wh_enc,
                        &uris_json,
                        input.webhook_url,
                        input.pre_checkout_url,
                        input.now_ms,
                    ],
                )?;
            }

            let sql = format!("SELECT {CRED_COLS} FROM miniapp_app_credentials WHERE app_id = ?1");
            Ok(tx.query_row(&sql, params![input.app_id], row_to_cred)?)
        })
    }

    // -----------------------------------------------------------------------
    // User Scopes, Auth Codes, Scoped Access Tokens & User Contact
    // -----------------------------------------------------------------------

    pub fn miniapp_get_user_scopes(
        &self,
        user_id: UserId,
        app_id: &str,
    ) -> Result<(Vec<String>, i64), MiniAppStoreError> {
        let mut scopes = Vec::new();
        let mut max_updated = 0i64;
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT scope, updated_at_ms FROM miniapp_user_scopes
                     WHERE user_id = ?1 AND app_id = ?2 AND granted = 1",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![user_id.0 as i64, app_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            for (scope, ts) in rows {
                scopes.push(scope);
                if ts > max_updated {
                    max_updated = ts;
                }
            }
            Ok(())
        })?;
        Ok((canonical_sorted_scopes(scopes), max_updated))
    }

    pub fn miniapp_update_user_scopes(
        &self,
        user_id: UserId,
        app_id: &str,
        scopes: &[String],
        grant: bool,
        reason: Option<&str>,
        now_ms: i64,
    ) -> Result<(Vec<String>, i64), MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            if grant {
                tx.execute(
                    "INSERT INTO miniapp_user_scopes (user_id, app_id, scope, granted, reason, updated_at_ms)
                     VALUES (?1, ?2, 'openid', 1, ?3, ?4)
                     ON CONFLICT(user_id, app_id, scope) DO UPDATE SET
                        granted = 1, updated_at_ms = excluded.updated_at_ms",
                    params![user_id.0 as i64, app_id, reason, now_ms],
                )?;
            }
            for scope in scopes {
                if !grant && scope == "openid" {
                    continue;
                }
                tx.execute(
                    "INSERT INTO miniapp_user_scopes (user_id, app_id, scope, granted, reason, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(user_id, app_id, scope) DO UPDATE SET
                        granted = excluded.granted,
                        reason = COALESCE(excluded.reason, miniapp_user_scopes.reason),
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        user_id.0 as i64,
                        app_id,
                        scope,
                        i64::from(grant),
                        reason,
                        now_ms,
                    ],
                )?;
            }
            if !grant {
                tx.execute(
                    "UPDATE miniapp_auth_tokens
                     SET revoked_at_ms = ?1
                     WHERE user_id = ?2 AND app_id = ?3 AND revoked_at_ms IS NULL",
                    params![now_ms, user_id.0 as i64, app_id],
                )?;
            }
            let mut stmt = tx.prepare(
                "SELECT scope FROM miniapp_user_scopes
                 WHERE user_id = ?1 AND app_id = ?2 AND granted = 1",
            )?;
            let granted_raw: Vec<String> = stmt
                .query_map(params![user_id.0 as i64, app_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((canonical_sorted_scopes(granted_raw), now_ms))
        })
    }

    pub fn miniapp_insert_auth_code(
        &self,
        rec: &MiniAppAuthCodeRecord,
    ) -> Result<(), MiniAppStoreError> {
        let scopes_json =
            serde_json::to_string(&rec.scopes).unwrap_or_else(|_| "[\"openid\"]".to_string());
        run_immediate_tx(self, |tx| {
            tx.execute(
                "INSERT INTO miniapp_auth_codes (
                    code_hash, app_id, user_id, scopes_json, code_challenge,
                    code_challenge_method, state, nonce, redirect_uri,
                    expires_at_ms, consumed_at_ms, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)",
                params![
                    &rec.code_hash,
                    &rec.app_id,
                    rec.user_id.0 as i64,
                    &scopes_json,
                    rec.code_challenge.as_deref(),
                    rec.code_challenge_method.as_deref(),
                    rec.state.as_deref(),
                    rec.nonce.as_deref(),
                    rec.redirect_uri.as_deref(),
                    rec.expires_at_ms,
                    rec.created_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    /// Atomically validates and consumes a one-time MiniApp auth code (enforcing app binding,
    /// expiry, single-use replay rejection, redirect_uri binding, and RFC 7636 PKCE S256).
    pub fn miniapp_consume_auth_code_atomic(
        &self,
        app_id: &str,
        code_hash: &str,
        code_verifier: Option<&str>,
        redirect_uri: Option<&str>,
        now_ms: i64,
    ) -> Result<MiniAppAuthCodeRecord, MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            let row: Option<(
                String,
                i64,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                i64,
                Option<i64>,
                i64,
            )> = tx
                .query_row(
                    "SELECT app_id, user_id, scopes_json, code_challenge, code_challenge_method,
                            state, nonce, redirect_uri, expires_at_ms, consumed_at_ms, created_at_ms
                     FROM miniapp_auth_codes WHERE code_hash = ?1",
                    params![code_hash],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                            r.get(10)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                row_app_id,
                uid,
                scopes_json,
                code_challenge,
                code_challenge_method,
                state,
                nonce,
                expected_redirect_uri,
                expires_at_ms,
                consumed_at_ms,
                created_at_ms,
            )) = row
            else {
                return Err(MiniAppStoreError::NotFound(
                    "authorization code is invalid or unknown".into(),
                ));
            };

            if row_app_id != app_id {
                return Err(MiniAppStoreError::Forbidden(
                    "authorization code was issued for a different app_id".into(),
                ));
            }
            if consumed_at_ms.is_some() {
                return Err(MiniAppStoreError::AlreadyUsed(
                    "authorization code has already been consumed".into(),
                ));
            }
            if now_ms >= expires_at_ms {
                return Err(MiniAppStoreError::Expired(
                    "authorization code has expired".into(),
                ));
            }
            if let Some(ref exp_uri) = expected_redirect_uri {
                if redirect_uri.map(str::trim) != Some(exp_uri.as_str()) {
                    return Err(MiniAppStoreError::InvalidInput(
                        "redirect_uri does not match authorization code".into(),
                    ));
                }
            }
            if let Some(ref challenge) = code_challenge {
                let Some(verifier) = code_verifier else {
                    return Err(MiniAppStoreError::InvalidInput(
                        "PKCE code_verifier is required for this authorization code".into(),
                    ));
                };
                if !verify_pkce_s256(verifier, challenge) {
                    return Err(MiniAppStoreError::InvalidInput(
                        "PKCE S256 code_verifier verification failed".into(),
                    ));
                }
            }

            let changed = tx.execute(
                "UPDATE miniapp_auth_codes
                 SET consumed_at_ms = ?1
                 WHERE code_hash = ?2 AND consumed_at_ms IS NULL",
                params![now_ms, code_hash],
            )?;
            if changed != 1 {
                return Err(MiniAppStoreError::AlreadyUsed(
                    "authorization code was concurrently consumed".into(),
                ));
            }

            let scopes: Vec<String> =
                serde_json::from_str(&scopes_json).unwrap_or_else(|_| vec!["openid".to_string()]);
            Ok(MiniAppAuthCodeRecord {
                code_hash: code_hash.to_string(),
                app_id: row_app_id,
                user_id: UserId(uid.max(0) as u64),
                scopes,
                code_challenge,
                code_challenge_method,
                state,
                nonce,
                redirect_uri: expected_redirect_uri,
                expires_at_ms,
                created_at_ms,
            })
        })
    }

    pub fn miniapp_insert_auth_token(
        &self,
        rec: &MiniAppAuthTokenRecord,
    ) -> Result<(), MiniAppStoreError> {
        let scopes_json =
            serde_json::to_string(&rec.scopes).unwrap_or_else(|_| "[\"openid\"]".to_string());
        run_immediate_tx(self, |tx| {
            tx.execute(
                "INSERT INTO miniapp_auth_tokens (
                    token_hash, app_id, user_id, scopes_json,
                    expires_at_ms, revoked_at_ms, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                params![
                    &rec.token_hash,
                    &rec.app_id,
                    rec.user_id.0 as i64,
                    &scopes_json,
                    rec.expires_at_ms,
                    rec.created_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    pub fn miniapp_get_active_auth_token(
        &self,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<Option<MiniAppAuthTokenRecord>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            let row: Option<(String, i64, String, i64, Option<i64>, i64)> = conn
                .query_row(
                    "SELECT app_id, user_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms
                     FROM miniapp_auth_tokens WHERE token_hash = ?1",
                    params![token_hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            if let Some((app_id, uid, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms)) =
                row
            {
                if revoked_at_ms.is_none() && now_ms < expires_at_ms {
                    let scopes: Vec<String> = serde_json::from_str(&scopes_json)
                        .unwrap_or_else(|_| vec!["openid".to_string()]);
                    out = Some(MiniAppAuthTokenRecord {
                        token_hash: token_hash.to_string(),
                        app_id,
                        user_id: UserId(uid.max(0) as u64),
                        scopes,
                        expires_at_ms,
                        created_at_ms,
                    });
                }
            }
            Ok(())
        })?;
        Ok(out)
    }

    pub fn miniapp_get_user_contact_row(
        &self,
        user_id: UserId,
    ) -> Result<Option<MiniAppUserContactRow>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            out = conn
                .query_row(
                    "SELECT username, first_name, last_name, profile_photo_file_id,
                            email, email_verified, phone
                     FROM users WHERE user_id = ?1",
                    params![user_id.0 as i64],
                    |r| {
                        Ok(MiniAppUserContactRow {
                            username: r.get(0)?,
                            first_name: r.get(1)?,
                            last_name: r.get(2)?,
                            profile_photo_file_id: r.get(3)?,
                            email: r.get(4)?,
                            email_verified: r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0,
                            phone: r.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Payment Orders, Atomic Stars Settlement, Fiat Webhook Settlement & Refunds
    // -----------------------------------------------------------------------

    pub fn miniapp_create_payment_order(
        &self,
        input: CreatePaymentOrderInput<'_>,
    ) -> Result<(MiniAppPaymentOrderRecord, bool), MiniAppStoreError> {
        let items_json =
            serde_json::to_string(input.line_items).unwrap_or_else(|_| "[]".to_string());
        run_immediate_tx(self, |tx| {
            let existing: Option<MiniAppPaymentOrderRecord> = {
                let sql = format!(
                    "SELECT {ORDER_COLS} FROM miniapp_payment_orders
                     WHERE app_id = ?1 AND (out_trade_no = ?2 OR (?3 IS NOT NULL AND idempotency_key = ?3))
                     LIMIT 1"
                );
                tx.query_row(
                    &sql,
                    params![input.app_id, input.out_trade_no, input.idempotency_key],
                    row_to_order,
                )
                .optional()?
            };

            if let Some(prev) = existing {
                let buyer_mismatch = match (prev.buyer_open_id.as_deref(), input.buyer_open_id) {
                    (Some(prev_oid), Some(req_oid)) => prev_oid != req_oid,
                    (Some(_), None) | (None, Some(_)) => true,
                    (None, None) => false,
                };
                if prev.amount_minor != input.amount_minor
                    || !prev.currency.eq_ignore_ascii_case(input.currency)
                    || prev.goods_type != input.goods_type
                    || buyer_mismatch
                {
                    return Err(MiniAppStoreError::Conflict(
                        "idempotency conflict: out_trade_no or Idempotency-Key already exists with different amount/currency/goods_type/buyer_open_id".into(),
                    ));
                }
                return Ok((prev, false));
            }

            let order_id = format!("ord_mapp_{}", Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO miniapp_payment_orders (
                    order_id, app_id, merchant_id, out_trade_no, idempotency_key,
                    title, description, goods_type, currency, amount_minor, fee_bps,
                    platform_fee_minor, merchant_net_minor, refunded_minor,
                    buyer_user_id, buyer_open_id, selected_rail, status,
                    line_items_json, pre_checkout_url, notify_url, metadata_json,
                    is_subscription, subscription_period_secs, receipt_id,
                    external_trade_no, expires_at_ms, paid_at_ms, created_at_ms, updated_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                    0, 0, 0, NULL, ?12, NULL, 'created',
                    ?13, ?14, ?15, ?16, ?17, ?18, NULL, NULL, ?19, NULL, ?20, ?20
                 )",
                params![
                    &order_id,
                    input.app_id,
                    input.merchant_id,
                    input.out_trade_no,
                    input.idempotency_key,
                    input.title,
                    input.description,
                    input.goods_type.as_str(),
                    input.currency,
                    input.amount_minor,
                    i64::from(input.fee_bps),
                    input.buyer_open_id,
                    &items_json,
                    input.pre_checkout_url,
                    input.notify_url,
                    input.metadata_json,
                    i64::from(input.is_subscription),
                    input.subscription_period_secs,
                    input.expires_at_ms,
                    input.now_ms,
                ],
            )?;

            let created = query_order_by_id(tx, &order_id)?.ok_or_else(|| {
                MiniAppStoreError::Database("failed to reload newly created order".into())
            })?;
            Ok((created, true))
        })
    }

    pub fn miniapp_get_payment_order(
        &self,
        order_id: &str,
    ) -> Result<Option<MiniAppPaymentOrderRecord>, MiniAppStoreError> {
        let mut out = None;
        self.pool.with_reader(|conn| {
            let sql = format!("SELECT {ORDER_COLS} FROM miniapp_payment_orders WHERE order_id = ?1");
            out = conn
                .query_row(&sql, params![order_id], row_to_order)
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_transition_order_status(
        &self,
        order_id: &str,
        allowed_from: &[MiniAppOrderStatus],
        to_status: MiniAppOrderStatus,
        buyer_user_id: Option<UserId>,
        buyer_open_id: Option<&str>,
        selected_rail: Option<MiniAppPaymentRail>,
        now_ms: i64,
    ) -> Result<MiniAppPaymentOrderRecord, MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            let Some(order) = query_order_by_id(tx, order_id)? else {
                return Err(MiniAppStoreError::NotFound("order not found".into()));
            };
            if !allowed_from.contains(&order.status) {
                return Err(MiniAppStoreError::Conflict(format!(
                    "cannot transition order from `{}` to `{}`",
                    order.status, to_status
                )));
            }
            tx.execute(
                "UPDATE miniapp_payment_orders
                 SET status = ?1,
                     buyer_user_id = COALESCE(?2, buyer_user_id),
                     buyer_open_id = COALESCE(?3, buyer_open_id),
                     selected_rail = COALESCE(?4, selected_rail),
                     updated_at_ms = ?5
                 WHERE order_id = ?6",
                params![
                    to_status.as_str(),
                    buyer_user_id.map(|u| u.0 as i64),
                    buyer_open_id,
                    selected_rail.map(|r| r.as_str()),
                    now_ms,
                    order_id,
                ],
            )?;
            query_order_by_id(tx, order_id)?
                .ok_or_else(|| MiniAppStoreError::Database("failed to reload order".into()))
        })
    }

    pub fn miniapp_cancel_payment_order(
        &self,
        order_id: &str,
        now_ms: i64,
    ) -> Result<MiniAppPaymentOrderRecord, MiniAppStoreError> {
        self.miniapp_transition_order_status(
            order_id,
            &[
                MiniAppOrderStatus::Created,
                MiniAppOrderStatus::PendingPay,
                MiniAppOrderStatus::PreCheckout,
            ],
            MiniAppOrderStatus::Closed,
            None,
            None,
            None,
            now_ms,
        )
    }

    /// Atomically debits the buyer's Stars wallet (`wallet_balances` + `wallet_transactions`),
    /// computes the exact integer fee split, settles `miniapp_payment_orders`, credits
    /// `miniapp_merchants.available_balance_minor`, and inserts the double-entry
    /// `miniapp_merchant_ledger` row in ONE `BEGIN IMMEDIATE` transaction.
    pub fn miniapp_settle_stars_order_atomic(
        &self,
        order_id: &str,
        buyer_user_id: UserId,
        buyer_open_id: &str,
        now_ms: i64,
    ) -> Result<StarsSettlementOutcome, MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            let Some(order) = query_order_by_id(tx, order_id)? else {
                return Err(MiniAppStoreError::NotFound("order not found".into()));
            };

            if order.status == MiniAppOrderStatus::Paid {
                if order.buyer_user_id == Some(buyer_user_id)
                    && order.selected_rail == Some(MiniAppPaymentRail::Stars)
                {
                    let bal: i64 = tx
                        .query_row(
                            "SELECT stars_balance FROM wallet_balances WHERE user_id = ?1",
                            params![buyer_user_id.0 as i64],
                            |r| r.get(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                    return Ok(StarsSettlementOutcome {
                        order,
                        buyer_stars_balance_after: bal,
                        is_fresh_settlement: false,
                    });
                }
                return Err(MiniAppStoreError::Conflict("order is already paid".into()));
            }

            if !matches!(
                order.status,
                MiniAppOrderStatus::Created
                    | MiniAppOrderStatus::PendingPay
                    | MiniAppOrderStatus::PreCheckout
            ) {
                return Err(MiniAppStoreError::Conflict(format!(
                    "order cannot be paid in status `{}`",
                    order.status
                )));
            }
            if now_ms >= order.expires_at_ms {
                return Err(MiniAppStoreError::Expired("payment order has expired".into()));
            }
            if let Some(ref bound_oid) = order.buyer_open_id {
                if bound_oid != buyer_open_id {
                    return Err(MiniAppStoreError::Forbidden(
                        "order is bound to a different buyer openid".into(),
                    ));
                }
            }
            if !order.currency.eq_ignore_ascii_case("XTR") || order.amount_minor <= 0 {
                return Err(MiniAppStoreError::InvalidInput(
                    "Stars settlement requires positive XTR order amount".into(),
                ));
            }

            // Ensure wallet row exists and debit atomically.
            tx.execute(
                "INSERT OR IGNORE INTO wallet_balances (user_id, stars_balance, ton_nano, updated_at_ms)
                 VALUES (?1, 0, 0, ?2)",
                params![buyer_user_id.0 as i64, now_ms],
            )?;
            let current_stars: i64 = tx.query_row(
                "SELECT stars_balance FROM wallet_balances WHERE user_id = ?1",
                params![buyer_user_id.0 as i64],
                |r| r.get(0),
            )?;
            if current_stars < order.amount_minor {
                return Err(MiniAppStoreError::InsufficientFunds(format!(
                    "insufficient Fabushi Stars balance: have {current_stars}, need {}",
                    order.amount_minor
                )));
            }

            let new_buyer_stars = current_stars - order.amount_minor;
            tx.execute(
                "UPDATE wallet_balances SET stars_balance = ?1, updated_at_ms = ?2 WHERE user_id = ?3",
                params![new_buyer_stars, now_ms, buyer_user_id.0 as i64],
            )?;

            let wallet_tx_id = format!("mapp_pay:{order_id}");
            let wallet_desc = format!("MiniApp payment: {} ({})", order.title, order.app_id);
            tx.execute(
                "INSERT INTO wallet_transactions (
                    tx_id, user_id, peer_user_id, kind, amount_stars, description, created_at_ms
                 ) VALUES (?1, ?2, NULL, 'miniapp_payment', ?3, ?4, ?5)",
                params![
                    &wallet_tx_id,
                    buyer_user_id.0 as i64,
                    -order.amount_minor,
                    &wallet_desc,
                    now_ms,
                ],
            )?;

            let split = compute_payment_split(order.amount_minor, order.fee_bps)
                .map_err(|e| MiniAppStoreError::InvalidInput(e.to_string()))?;
            let receipt_id = format!("rcpt_mapp_{}", &Uuid::new_v4().simple().to_string()[..20]);

            tx.execute(
                "UPDATE miniapp_payment_orders
                 SET status = 'paid', buyer_user_id = ?1, buyer_open_id = ?2,
                     selected_rail = 'stars', platform_fee_minor = ?3,
                     merchant_net_minor = ?4, receipt_id = ?5,
                     paid_at_ms = ?6, updated_at_ms = ?6
                 WHERE order_id = ?7",
                params![
                    buyer_user_id.0 as i64,
                    buyer_open_id,
                    split.platform_fee_minor,
                    split.merchant_net_minor,
                    &receipt_id,
                    now_ms,
                    order_id,
                ],
            )?;

            tx.execute(
                "UPDATE miniapp_merchants
                 SET available_balance_minor = available_balance_minor + ?1,
                     total_settled_minor = total_settled_minor + ?1,
                     updated_at_ms = ?2
                 WHERE merchant_id = ?3",
                params![split.merchant_net_minor, now_ms, &order.merchant_id],
            )?;
            let merchant_bal: i64 = tx.query_row(
                "SELECT available_balance_minor FROM miniapp_merchants WHERE merchant_id = ?1",
                params![&order.merchant_id],
                |r| r.get(0),
            )?;

            let entry_id = format!("mled_{}", &Uuid::new_v4().simple().to_string()[..20]);
            let sale_idem = format!("sale:{order_id}");
            let ledger_desc = format!("Stars sale: {} ({})", order.title, order.out_trade_no);
            tx.execute(
                "INSERT INTO miniapp_merchant_ledger (
                    entry_id, merchant_id, order_id, entry_type, currency,
                    gross_minor, fee_minor, net_minor, balance_after_minor,
                    idempotency_key, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'sale_net', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &entry_id,
                    &order.merchant_id,
                    order_id,
                    &order.currency,
                    split.gross_minor,
                    split.platform_fee_minor,
                    split.merchant_net_minor,
                    merchant_bal,
                    &sale_idem,
                    &ledger_desc,
                    now_ms,
                ],
            )?;

            let settled = query_order_by_id(tx, order_id)?.ok_or_else(|| {
                MiniAppStoreError::Database("failed to reload settled Stars order".into())
            })?;
            grant_entitlement_for_paid_order_tx(tx, &settled, buyer_user_id, now_ms)?;
            Ok(StarsSettlementOutcome {
                order: settled,
                buyer_stars_balance_after: new_buyer_stars,
                is_fresh_settlement: true,
            })
        })
    }

    /// Atomically records `(provider, event_id)` in `billing_webhook_events` AND settles a
    /// verified fiat MiniApp order (`ord_mapp_*`), verifying exact amount & currency and
    /// crediting the merchant ledger in ONE `BEGIN IMMEDIATE` transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_record_fiat_webhook_and_settle_order_atomic(
        &self,
        provider: &str,
        event_id: &str,
        payload_sha256: &str,
        order_id: &str,
        external_trade_no: Option<&str>,
        rail: MiniAppPaymentRail,
        paid_minor: i64,
        event_currency: Option<&str>,
        now_ms: i64,
    ) -> Result<(bool, MiniAppPaymentOrderRecord), MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            let Some(order) = query_order_by_id(tx, order_id)? else {
                return Err(MiniAppStoreError::NotFound(format!(
                    "miniapp order `{order_id}` not found"
                )));
            };

            if rail == MiniAppPaymentRail::Stars {
                return Err(MiniAppStoreError::InvalidInput(
                    "fiat webhook cannot settle using the stars rail".into(),
                ));
            }
            if order.currency.eq_ignore_ascii_case("XTR") {
                return Err(MiniAppStoreError::InvalidInput(
                    "fiat webhook cannot settle an XTR (Stars) order".into(),
                ));
            }
            let Some(cur) = event_currency.map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(MiniAppStoreError::InvalidInput(
                    "fiat webhook missing required event currency".into(),
                ));
            };
            if !cur.eq_ignore_ascii_case(&order.currency) {
                return Err(MiniAppStoreError::InvalidInput(format!(
                    "webhook currency (`{cur}`) does not match order currency (`{}`)",
                    order.currency
                )));
            }
            if !is_rail_allowed(
                MiniAppPlatform::Desktop,
                order.goods_type,
                &order.currency,
                rail,
            ) {
                return Err(MiniAppStoreError::InvalidInput(format!(
                    "payment rail `{}` is not allowed to settle `{}` order",
                    rail.as_str(),
                    order.currency
                )));
            }
            if paid_minor != order.amount_minor {
                return Err(MiniAppStoreError::InvalidInput(format!(
                    "webhook amount ({paid_minor}) does not match order amount ({})",
                    order.amount_minor
                )));
            }

            let dedup_inserted = tx.execute(
                "INSERT OR IGNORE INTO billing_webhook_events (
                    provider, event_id, payload_sha256, processed_at_ms
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![provider, event_id, payload_sha256, now_ms],
            )?;
            if dedup_inserted == 0 {
                return Ok((false, order));
            }

            if matches!(
                order.status,
                MiniAppOrderStatus::Paid
                    | MiniAppOrderStatus::Refunded
                    | MiniAppOrderStatus::PartiallyRefunded
            ) {
                return Ok((false, order));
            }

            let split = compute_payment_split(order.amount_minor, order.fee_bps)
                .map_err(|e| MiniAppStoreError::InvalidInput(e.to_string()))?;
            let receipt_id = format!("rcpt_mapp_{}", &Uuid::new_v4().simple().to_string()[..20]);

            tx.execute(
                "UPDATE miniapp_payment_orders
                 SET status = 'paid', selected_rail = ?1,
                     platform_fee_minor = ?2, merchant_net_minor = ?3,
                     receipt_id = ?4, external_trade_no = COALESCE(?5, external_trade_no),
                     paid_at_ms = ?6, updated_at_ms = ?6
                 WHERE order_id = ?7",
                params![
                    rail.as_str(),
                    split.platform_fee_minor,
                    split.merchant_net_minor,
                    &receipt_id,
                    external_trade_no,
                    now_ms,
                    order_id,
                ],
            )?;

            tx.execute(
                "UPDATE miniapp_merchants
                 SET available_balance_minor = available_balance_minor + ?1,
                     total_settled_minor = total_settled_minor + ?1,
                     updated_at_ms = ?2
                 WHERE merchant_id = ?3",
                params![split.merchant_net_minor, now_ms, &order.merchant_id],
            )?;
            let merchant_bal: i64 = tx.query_row(
                "SELECT available_balance_minor FROM miniapp_merchants WHERE merchant_id = ?1",
                params![&order.merchant_id],
                |r| r.get(0),
            )?;

            let entry_id = format!("mled_{}", &Uuid::new_v4().simple().to_string()[..20]);
            let sale_idem = format!("sale:{order_id}");
            let ledger_desc = format!(
                "{} sale: {} ({})",
                rail.as_str(),
                order.title,
                order.out_trade_no
            );
            tx.execute(
                "INSERT INTO miniapp_merchant_ledger (
                    entry_id, merchant_id, order_id, entry_type, currency,
                    gross_minor, fee_minor, net_minor, balance_after_minor,
                    idempotency_key, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'sale_net', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &entry_id,
                    &order.merchant_id,
                    order_id,
                    &order.currency,
                    split.gross_minor,
                    split.platform_fee_minor,
                    split.merchant_net_minor,
                    merchant_bal,
                    &sale_idem,
                    &ledger_desc,
                    now_ms,
                ],
            )?;

            let settled = query_order_by_id(tx, order_id)?.ok_or_else(|| {
                MiniAppStoreError::Database("failed to reload settled fiat order".into())
            })?;
            if let Some(buyer_uid) = settled.buyer_user_id {
                grant_entitlement_for_paid_order_tx(tx, &settled, buyer_uid, now_ms)?;
            }
            Ok((true, settled))
        })
    }

    /// Atomically processes a full or partial refund, proportionally reversing platform fee and
    /// merchant net ledger credit, and crediting back the buyer's Stars wallet for Stars orders.
    pub fn miniapp_refund_order_atomic(
        &self,
        input: RefundOrderInput<'_>,
    ) -> Result<(RefundMiniAppOrderResponse, MiniAppPaymentOrderRecord, bool), MiniAppStoreError>
    {
        run_immediate_tx(self, |tx| {
            let scoped_idem = input
                .idempotency_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|k| format!("refund:{}:{k}", input.order_id));

            if let Some(ref idem) = scoped_idem {
                let existing: Option<(String, i64, String, String, i64)> = tx
                    .query_row(
                        "SELECT refund_id, amount_minor, currency, rail, created_at_ms
                         FROM miniapp_refunds
                         WHERE order_id = ?1 AND merchant_id = ?2 AND idempotency_key = ?3",
                        params![input.order_id, input.merchant_id, idem],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                if let Some((rid, amt, cur, rail_s, created_ms)) = existing {
                    let order = query_order_by_id(tx, input.order_id)?.ok_or_else(|| {
                        MiniAppStoreError::NotFound("order not found".into())
                    })?;
                    let rail =
                        MiniAppPaymentRail::from_str(&rail_s).unwrap_or(MiniAppPaymentRail::Stars);
                    let resp = RefundMiniAppOrderResponse {
                        refund_id: rid,
                        order_id: order.order_id.clone(),
                        status: order.status,
                        refunded_amount_minor: amt,
                        total_refunded_minor: order.refunded_minor,
                        currency: cur,
                        rail,
                        created_at_ms: created_ms,
                    };
                    return Ok((resp, order, false));
                }
            }

            let Some(order) = query_order_by_id(tx, input.order_id)? else {
                return Err(MiniAppStoreError::NotFound("order not found".into()));
            };
            if order.merchant_id != input.merchant_id {
                return Err(MiniAppStoreError::Forbidden(
                    "order does not belong to this merchant".into(),
                ));
            }
            if !matches!(
                order.status,
                MiniAppOrderStatus::Paid | MiniAppOrderStatus::PartiallyRefunded
            ) {
                return Err(MiniAppStoreError::Conflict(format!(
                    "order cannot be refunded in status `{}`",
                    order.status
                )));
            }

            let remaining = order.amount_minor.saturating_sub(order.refunded_minor);
            let refund_amount = input.amount_minor.unwrap_or(remaining);
            if refund_amount <= 0 {
                return Err(MiniAppStoreError::InvalidInput(
                    "refund amount_minor must be positive".into(),
                ));
            }
            let new_total_refunded = order
                .refunded_minor
                .checked_add(refund_amount)
                .ok_or_else(|| MiniAppStoreError::InvalidInput("refund amount overflow".into()))?;
            if new_total_refunded > order.amount_minor {
                return Err(MiniAppStoreError::InvalidInput(format!(
                    "refund amount ({refund_amount}) exceeds remaining refundable balance ({remaining})"
                )));
            }

            let prev_split = compute_payment_split(order.refunded_minor, order.fee_bps)
                .map_err(|e| MiniAppStoreError::InvalidInput(e.to_string()))?;
            let new_split = compute_payment_split(new_total_refunded, order.fee_bps)
                .map_err(|e| MiniAppStoreError::InvalidInput(e.to_string()))?;
            let fee_refund_minor = new_split
                .platform_fee_minor
                .saturating_sub(prev_split.platform_fee_minor);
            let net_debit_minor = refund_amount.saturating_sub(fee_refund_minor);

            let rail = order.selected_rail.unwrap_or(MiniAppPaymentRail::Stars);
            let refund_id = format!("rfnd_{}", &Uuid::new_v4().simple().to_string()[..20]);

            // Verify merchant has sufficient available balance for reversal.
            let merchant_avail: i64 = tx.query_row(
                "SELECT available_balance_minor FROM miniapp_merchants WHERE merchant_id = ?1",
                params![&order.merchant_id],
                |r| r.get(0),
            )?;
            if merchant_avail < net_debit_minor {
                return Err(MiniAppStoreError::InsufficientFunds(format!(
                    "merchant available balance ({merchant_avail}) is less than refund net debit ({net_debit_minor})"
                )));
            }
            let new_merchant_avail = merchant_avail - net_debit_minor;

            if rail == MiniAppPaymentRail::Stars {
                let buyer_uid = order.buyer_user_id.ok_or_else(|| {
                    MiniAppStoreError::Database("paid Stars order missing buyer_user_id".into())
                })?;
                tx.execute(
                    "INSERT OR IGNORE INTO wallet_balances (user_id, stars_balance, ton_nano, updated_at_ms)
                     VALUES (?1, 0, 0, ?2)",
                    params![buyer_uid.0 as i64, input.now_ms],
                )?;
                tx.execute(
                    "UPDATE wallet_balances
                     SET stars_balance = stars_balance + ?1, updated_at_ms = ?2
                     WHERE user_id = ?3",
                    params![refund_amount, input.now_ms, buyer_uid.0 as i64],
                )?;
                let wallet_tx_id = format!("mapp_refund:{refund_id}");
                let desc = format!(
                    "MiniApp refund: {} ({})",
                    order.title,
                    input.reason.unwrap_or("merchant refund")
                );
                tx.execute(
                    "INSERT INTO wallet_transactions (
                        tx_id, user_id, peer_user_id, kind, amount_stars, description, created_at_ms
                     ) VALUES (?1, ?2, NULL, 'miniapp_refund', ?3, ?4, ?5)",
                    params![
                        &wallet_tx_id,
                        buyer_uid.0 as i64,
                        refund_amount,
                        &desc,
                        input.now_ms,
                    ],
                )?;
            }

            tx.execute(
                "UPDATE miniapp_merchants
                 SET available_balance_minor = ?1, updated_at_ms = ?2
                 WHERE merchant_id = ?3",
                params![new_merchant_avail, input.now_ms, &order.merchant_id],
            )?;

            let entry_id = format!("mled_{}", &Uuid::new_v4().simple().to_string()[..20]);
            let ledger_idem = format!("refund_debit:{refund_id}");
            let ledger_desc = format!(
                "Refund debit ({}): {}",
                order.out_trade_no,
                input.reason.unwrap_or("merchant refund")
            );
            tx.execute(
                "INSERT INTO miniapp_merchant_ledger (
                    entry_id, merchant_id, order_id, entry_type, currency,
                    gross_minor, fee_minor, net_minor, balance_after_minor,
                    idempotency_key, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'refund_debit', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &entry_id,
                    &order.merchant_id,
                    &order.order_id,
                    &order.currency,
                    -refund_amount,
                    -fee_refund_minor,
                    -net_debit_minor,
                    new_merchant_avail,
                    &ledger_idem,
                    &ledger_desc,
                    input.now_ms,
                ],
            )?;

            let next_status = if new_total_refunded == order.amount_minor {
                MiniAppOrderStatus::Refunded
            } else {
                MiniAppOrderStatus::PartiallyRefunded
            };
            tx.execute(
                "UPDATE miniapp_payment_orders
                 SET refunded_minor = ?1, status = ?2, updated_at_ms = ?3
                 WHERE order_id = ?4",
                params![
                    new_total_refunded,
                    next_status.as_str(),
                    input.now_ms,
                    &order.order_id,
                ],
            )?;

            if next_status == MiniAppOrderStatus::Refunded {
                revoke_entitlement_for_order_tx(tx, &order.order_id, input.now_ms)?;
            }

            tx.execute(
                "INSERT INTO miniapp_refunds (
                    refund_id, order_id, merchant_id, amount_minor, fee_refund_minor,
                    net_debit_minor, currency, rail, reason, idempotency_key,
                    status, created_at_ms, completed_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'succeeded', ?11, ?11)",
                params![
                    &refund_id,
                    &order.order_id,
                    &order.merchant_id,
                    refund_amount,
                    fee_refund_minor,
                    net_debit_minor,
                    &order.currency,
                    rail.as_str(),
                    input.reason,
                    scoped_idem.as_deref(),
                    input.now_ms,
                ],
            )?;

            let updated = query_order_by_id(tx, &order.order_id)?.ok_or_else(|| {
                MiniAppStoreError::Database("failed to reload refunded order".into())
            })?;
            let resp = RefundMiniAppOrderResponse {
                refund_id,
                order_id: updated.order_id.clone(),
                status: next_status,
                refunded_amount_minor: refund_amount,
                total_refunded_minor: new_total_refunded,
                currency: updated.currency.clone(),
                rail,
                created_at_ms: input.now_ms,
            };
            Ok((resp, updated, true))
        })
    }

    // -----------------------------------------------------------------------
    // Webhook Deliveries
    // -----------------------------------------------------------------------

    pub fn miniapp_insert_webhook_delivery(
        &self,
        rec: &MiniAppWebhookDeliveryRecord,
    ) -> Result<(), MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            tx.execute(
                "INSERT INTO miniapp_webhook_deliveries (
                    delivery_id, order_id, event_id, event_type, target_url,
                    payload_json, attempt_count, last_http_status, last_error,
                    status, next_retry_at_ms, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    &rec.delivery_id,
                    &rec.order_id,
                    &rec.event_id,
                    &rec.event_type,
                    &rec.target_url,
                    &rec.payload_json,
                    rec.attempt_count,
                    rec.last_http_status,
                    rec.last_error.as_deref(),
                    &rec.status,
                    rec.next_retry_at_ms,
                    rec.created_at_ms,
                    rec.updated_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_update_webhook_delivery(
        &self,
        delivery_id: &str,
        attempt_count: i64,
        last_http_status: Option<i64>,
        last_error: Option<&str>,
        status: &str,
        next_retry_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<(), MiniAppStoreError> {
        run_immediate_tx(self, |tx| {
            tx.execute(
                "UPDATE miniapp_webhook_deliveries
                 SET attempt_count = ?1, last_http_status = ?2, last_error = ?3,
                     status = ?4, next_retry_at_ms = ?5, updated_at_ms = ?6
                 WHERE delivery_id = ?7",
                params![
                    attempt_count,
                    last_http_status,
                    last_error,
                    status,
                    next_retry_at_ms,
                    now_ms,
                    delivery_id,
                ],
            )?;
            Ok(())
        })
    }

    pub fn miniapp_list_webhook_deliveries(
        &self,
        order_id: &str,
    ) -> Result<Vec<MiniAppWebhookDeliveryRecord>, MiniAppStoreError> {
        let mut out = Vec::new();
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT delivery_id, order_id, event_id, event_type, target_url,
                            payload_json, attempt_count, last_http_status, last_error,
                            status, next_retry_at_ms, created_at_ms, updated_at_ms
                     FROM miniapp_webhook_deliveries
                     WHERE order_id = ?1
                     ORDER BY created_at_ms DESC
                     LIMIT 50",
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            out = stmt
                .query_map(params![order_id], |r| {
                    Ok(MiniAppWebhookDeliveryRecord {
                        delivery_id: r.get(0)?,
                        order_id: r.get(1)?,
                        event_id: r.get(2)?,
                        event_type: r.get(3)?,
                        target_url: r.get(4)?,
                        payload_json: r.get(5)?,
                        attempt_count: r.get(6)?,
                        last_http_status: r.get(7)?,
                        last_error: r.get(8)?,
                        status: r.get(9)?,
                        next_retry_at_ms: r.get(10)?,
                        created_at_ms: r.get(11)?,
                        updated_at_ms: r.get(12)?,
                    })
                })
                .map_err(|e| TelegramError::Database(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })?;
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Paid Plugin Entitlements (`miniapp_entitlements`)
    // -----------------------------------------------------------------------

    /// Grants or refreshes an active entitlement for `(app_id, user_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_grant_entitlement(
        &self,
        app_id: &str,
        user_id: UserId,
        kind: gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind,
        plan_id: Option<&str>,
        order_id: Option<&str>,
        expires_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<MiniAppEntitlementRecord, MiniAppStoreError> {
        let entitlement_id = order_id
            .map(|oid| format!("ent_{oid}"))
            .unwrap_or_else(|| format!("ent_{}", &Uuid::new_v4().simple().to_string()[..20]));
        run_immediate_tx(self, |tx| {
            tx.execute(
                "INSERT INTO miniapp_entitlements (
                    entitlement_id, app_id, user_id, entitlement_kind, status,
                    plan_id, order_id, granted_at_ms, expires_at_ms, revoked_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7, ?8, NULL, ?7)
                 ON CONFLICT(entitlement_id) DO UPDATE SET
                    entitlement_kind = excluded.entitlement_kind,
                    status = 'active',
                    plan_id = excluded.plan_id,
                    expires_at_ms = excluded.expires_at_ms,
                    revoked_at_ms = NULL,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    &entitlement_id,
                    app_id,
                    user_id.0 as i64,
                    kind.as_str(),
                    plan_id,
                    order_id,
                    now_ms,
                    expires_at_ms,
                ],
            )?;
            Ok(MiniAppEntitlementRecord {
                entitlement_id,
                app_id: app_id.to_string(),
                user_id,
                entitlement_kind: kind,
                status: "active".to_string(),
                plan_id: plan_id.map(str::to_string),
                order_id: order_id.map(str::to_string),
                granted_at_ms: now_ms,
                expires_at_ms,
                revoked_at_ms: None,
                updated_at_ms: now_ms,
            })
        })
    }

    /// Revokes all active entitlements for `(app_id, user_id)` (or for a specific `order_id`).
    pub fn miniapp_revoke_entitlement_for_order(
        &self,
        order_id: &str,
        now_ms: i64,
    ) -> Result<usize, MiniAppStoreError> {
        run_immediate_tx(self, |tx| revoke_entitlement_for_order_tx(tx, order_id, now_ms))
    }

    /// Resolves the best active entitlement for `(app_id, user_id)` at `now_ms`.
    /// Checks `miniapp_entitlements` first and falls back to legacy settled `miniapp_payment_orders`
    /// for orders settled prior to Migration v68.
    pub fn miniapp_get_active_entitlement(
        &self,
        app_id: &str,
        user_id: UserId,
        now_ms: i64,
    ) -> Result<Option<MiniAppEntitlementRecord>, MiniAppStoreError> {
        use gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind;
        let mut found: Option<MiniAppEntitlementRecord> = None;
        self.pool.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT entitlement_id, app_id, user_id, entitlement_kind, status,
                            plan_id, order_id, granted_at_ms, expires_at_ms, revoked_at_ms, updated_at_ms
                     FROM miniapp_entitlements
                     WHERE app_id = ?1
                       AND user_id = ?2
                       AND status = 'active'
                       AND revoked_at_ms IS NULL
                       AND (expires_at_ms IS NULL OR expires_at_ms > ?3)
                     ORDER BY (expires_at_ms IS NULL) DESC, expires_at_ms DESC, updated_at_ms DESC
                     LIMIT 1",
                    params![app_id, user_id.0 as i64, now_ms],
                    |r| {
                        let uid: i64 = r.get(2)?;
                        let kind_s: String = r.get(3)?;
                        Ok(MiniAppEntitlementRecord {
                            entitlement_id: r.get(0)?,
                            app_id: r.get(1)?,
                            user_id: UserId(uid.max(0) as u64),
                            entitlement_kind: MiniAppEntitlementKind::from_str(&kind_s)
                                .unwrap_or(MiniAppEntitlementKind::Purchased),
                            status: r.get(4)?,
                            plan_id: r.get(5)?,
                            order_id: r.get(6)?,
                            granted_at_ms: r.get(7)?,
                            expires_at_ms: r.get(8)?,
                            revoked_at_ms: r.get(9)?,
                            updated_at_ms: r.get(10)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;

            if row.is_some() {
                found = row;
                return Ok(());
            }

            // Backward-compatibility fallback for orders paid prior to Migration v68.
            let legacy = conn
                .query_row(
                    "SELECT order_id, is_subscription, subscription_period_secs, paid_at_ms, updated_at_ms
                     FROM miniapp_payment_orders
                     WHERE app_id = ?1
                       AND buyer_user_id = ?2
                       AND status = 'paid'
                     ORDER BY paid_at_ms DESC, updated_at_ms DESC
                     LIMIT 1",
                    params![app_id, user_id.0 as i64],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)? != 0,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))?;

            if let Some((oid, is_sub, period_secs, paid_at_ms, updated_at_ms)) = legacy {
                let granted_ms = paid_at_ms.unwrap_or(updated_at_ms);
                let exp_ms = if is_sub {
                    period_secs
                        .filter(|s| *s > 0)
                        .map(|s| granted_ms.saturating_add(s.saturating_mul(1000)))
                } else {
                    None
                };
                if exp_ms.is_none_or(|exp| exp > now_ms) {
                    found = Some(MiniAppEntitlementRecord {
                        entitlement_id: format!("ent_{oid}"),
                        app_id: app_id.to_string(),
                        user_id,
                        entitlement_kind: if is_sub {
                            MiniAppEntitlementKind::Subscription
                        } else {
                            MiniAppEntitlementKind::Purchased
                        },
                        status: "active".to_string(),
                        plan_id: None,
                        order_id: Some(oid),
                        granted_at_ms: granted_ms,
                        expires_at_ms: exp_ms,
                        revoked_at_ms: None,
                        updated_at_ms,
                    });
                }
            }
            Ok(())
        })?;
        Ok(found)
    }
}

fn grant_entitlement_for_paid_order_tx(
    tx: &Connection,
    order: &MiniAppPaymentOrderRecord,
    buyer_user_id: UserId,
    now_ms: i64,
) -> Result<(), MiniAppStoreError> {
    let entitlement_id = format!("ent_{}", order.order_id);
    let kind = if order.is_subscription {
        "subscription"
    } else {
        "purchased"
    };
    let expires_at_ms = if order.is_subscription {
        let period_secs: Option<i64> = tx
            .query_row(
                "SELECT subscription_period_secs FROM miniapp_payment_orders WHERE order_id = ?1",
                params![&order.order_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        period_secs
            .filter(|s| *s > 0)
            .map(|secs| now_ms.saturating_add(secs.saturating_mul(1000)))
    } else {
        None
    };
    tx.execute(
        "INSERT INTO miniapp_entitlements (
            entitlement_id, app_id, user_id, entitlement_kind, status,
            plan_id, order_id, granted_at_ms, expires_at_ms, revoked_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, 'active', NULL, ?5, ?6, ?7, NULL, ?6)
         ON CONFLICT(entitlement_id) DO UPDATE SET
            entitlement_kind = excluded.entitlement_kind,
            status = 'active',
            expires_at_ms = excluded.expires_at_ms,
            revoked_at_ms = NULL,
            updated_at_ms = excluded.updated_at_ms",
        params![
            &entitlement_id,
            &order.app_id,
            buyer_user_id.0 as i64,
            kind,
            &order.order_id,
            now_ms,
            expires_at_ms,
        ],
    )?;
    Ok(())
}

fn revoke_entitlement_for_order_tx(
    tx: &Connection,
    order_id: &str,
    now_ms: i64,
) -> Result<usize, MiniAppStoreError> {
    let count = tx.execute(
        "UPDATE miniapp_entitlements
         SET status = 'revoked', revoked_at_ms = ?1, updated_at_ms = ?1
         WHERE order_id = ?2 AND status = 'active'",
        params![now_ms, order_id],
    )?;
    Ok(count)
}

