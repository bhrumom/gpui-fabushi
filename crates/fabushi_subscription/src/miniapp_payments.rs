#![forbid(unsafe_code)]

//! Pure-Rust cryptographic & compliance primitives for Fabushi MiniApp Dual-Rail Payments:
//! - App Store / Google Play compliance rail routing (`resolve_allowed_payment_rails` &
//!   `is_rail_allowed`).
//! - Exact overflow-checked integer platform/merchant fee split (`compute_payment_split`).
//! - P-256 ES256 signed `pay_token` JWS (`typ: "fabushi-pay-token+jwt"`).
//! - Constant-time HMAC-SHA256 merchant webhook & `pre_checkout` signing/verification with
//!   replay window protection.

pub use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    MiniAppGoodsType, MiniAppOrderStatus, MiniAppPaymentRail, MiniAppPlatform,
};
use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::actor_jwt::{ActorJwtSigner, JwksDocument, verify_es256_jws};
use crate::error::SubscriptionError;
use crate::std_codec::{hex_decode, hex_encode};

/// Required JWT header `typ` for Fabushi MiniApp checkout `pay_token` JWS tokens.
pub const MINIAPP_PAY_TOKEN_TYP: &str = "fabushi-pay-token+jwt";
/// Maximum allowed forward clock skew on `iat` when verifying `pay_token` JWS (seconds).
pub const MINIAPP_PAY_TOKEN_MAX_CLOCK_SKEW_SECS: i64 = 30;
/// Maximum allowed basis points (`10_000 bps = 100%`).
pub const MAX_FEE_BPS: u32 = 10_000;
/// Default replay tolerance window for merchant webhooks & `pre_checkout` callbacks (5 minutes).
pub const DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS: i64 = 300;
/// Supported non-Stars ISO-4217 fiat currencies for MiniApp checkout.
pub const SUPPORTED_FIAT_CURRENCIES: &[&str] = &[
    "CNY", "USD", "EUR", "GBP", "HKD", "JPY", "SGD", "AUD", "CAD", "CHF", "KRW", "TWD",
];

/// Normalizes and validates a MiniApp payment currency code (`XTR` or supported ISO-4217 fiat).
pub fn normalize_payment_currency(currency: &str) -> Result<String, SubscriptionError> {
    let normalized = currency.trim().to_ascii_uppercase();
    if normalized == "XTR" || SUPPORTED_FIAT_CURRENCIES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(SubscriptionError::InvalidInput(format!(
            "unsupported payment currency `{}`",
            currency.trim()
        )))
    }
}

/// Resolves the ordered list of compliant payment rails for `(platform, goods_type, currency)`.
///
/// Compliance & routing matrix (fail-closed):
/// - `Ios | Android` + `Digital`: ONLY `XTR` -> `[Stars]`. Any fiat currency is rejected to
///   enforce App Store / Google Play digital goods IAP compliance.
/// - `Desktop | Web` (any goods type) OR `Physical | Service` (any platform):
///   - `XTR` -> `[Stars]`
///   - `CNY` -> `[Alipay, Wechat, Stripe]`
///   - Other supported ISO-4217 fiat (`USD`, `EUR`, `GBP`, `HKD`, `JPY`, `SGD`, `AUD`, `CAD`,
///     `CHF`, `KRW`, `TWD`) -> `[Stripe]`
/// - Any unsupported currency fails closed with [`SubscriptionError::InvalidInput`].
pub fn resolve_allowed_payment_rails(
    platform: MiniAppPlatform,
    goods_type: MiniAppGoodsType,
    currency: &str,
) -> Result<Vec<MiniAppPaymentRail>, SubscriptionError> {
    let cur = normalize_payment_currency(currency)?;

    if matches!(platform, MiniAppPlatform::Ios | MiniAppPlatform::Android)
        && goods_type == MiniAppGoodsType::Digital
    {
        if cur == "XTR" {
            return Ok(vec![MiniAppPaymentRail::Stars]);
        }
        return Err(SubscriptionError::InvalidInput(format!(
            "compliance blocked: digital goods on {} must settle in XTR (Stars), not `{cur}`",
            platform.as_str()
        )));
    }

    match cur.as_str() {
        "XTR" => Ok(vec![MiniAppPaymentRail::Stars]),
        "CNY" => Ok(vec![
            MiniAppPaymentRail::Alipay,
            MiniAppPaymentRail::Wechat,
            MiniAppPaymentRail::Stripe,
        ]),
        _ => Ok(vec![MiniAppPaymentRail::Stripe]),
    }
}

/// Deterministic boolean check of whether `rail` is compliant and allowed for
/// `(platform, goods_type, currency)`. Fails closed (`false`) on any unsupported currency or
/// policy violation.
pub fn is_rail_allowed(
    platform: MiniAppPlatform,
    goods_type: MiniAppGoodsType,
    currency: &str,
    rail: MiniAppPaymentRail,
) -> bool {
    resolve_allowed_payment_rails(platform, goods_type, currency)
        .map(|rails| rails.contains(&rail))
        .unwrap_or(false)
}

/// Enforces that `rail` is compliant and allowed for `(platform, goods_type, currency)`.
pub fn require_rail_allowed(
    platform: MiniAppPlatform,
    goods_type: MiniAppGoodsType,
    currency: &str,
    rail: MiniAppPaymentRail,
) -> Result<(), SubscriptionError> {
    let allowed = resolve_allowed_payment_rails(platform, goods_type, currency)?;
    if allowed.contains(&rail) {
        Ok(())
    } else {
        Err(SubscriptionError::InvalidInput(format!(
            "payment rail `{}` is not allowed for ({}, {}, {})",
            rail.as_str(),
            platform.as_str(),
            goods_type.as_str(),
            currency.trim().to_ascii_uppercase()
        )))
    }
}

/// Exact integer settlement split between platform fee and merchant net proceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentSplit {
    pub gross_minor: i64,
    pub platform_fee_minor: i64,
    pub merchant_net_minor: i64,
}

/// Computes an exact, overflow-checked integer fee split in minor units (zero floating point).
///
/// Uses half-up rounding (`(gross * fee_bps + 5_000) / 10_000`) and guarantees
/// `platform_fee_minor + merchant_net_minor == gross_minor` for all valid `amount_minor >= 0`
/// and `fee_bps <= 10_000`.
pub fn compute_payment_split(
    amount_minor: i64,
    fee_bps: u32,
) -> Result<PaymentSplit, SubscriptionError> {
    if amount_minor < 0 {
        return Err(SubscriptionError::InvalidInput(
            "amount_minor must be non-negative".to_string(),
        ));
    }
    if fee_bps > MAX_FEE_BPS {
        return Err(SubscriptionError::InvalidInput(format!(
            "fee_bps `{fee_bps}` exceeds maximum {MAX_FEE_BPS}"
        )));
    }

    let gross_128 = i128::from(amount_minor);
    let bps_128 = i128::from(fee_bps);
    let scaled = gross_128
        .checked_mul(bps_128)
        .and_then(|v| v.checked_add(5_000))
        .ok_or_else(|| {
            SubscriptionError::MathOverflow("payment split multiplication overflow".to_string())
        })?;
    let fee_128 = scaled / 10_000;
    let platform_fee_minor = i64::try_from(fee_128).map_err(|_| {
        SubscriptionError::MathOverflow("platform_fee_minor exceeds i64".to_string())
    })?;
    let merchant_net_minor = amount_minor.checked_sub(platform_fee_minor).ok_or_else(|| {
        SubscriptionError::MathOverflow("merchant_net_minor underflow".to_string())
    })?;

    Ok(PaymentSplit {
        gross_minor: amount_minor,
        platform_fee_minor,
        merchant_net_minor,
    })
}

/// Authoritative server-signed checkout claims encoded in a `pay_token` ES256 JWS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppPayTokenClaims {
    pub order_id: String,
    pub app_id: String,
    pub merchant_id: String,
    pub amount_minor: i64,
    pub currency: String,
    pub goods_type: MiniAppGoodsType,
    pub iat: i64,
    pub exp: i64,
}

/// Signs [`MiniAppPayTokenClaims`] into a compact P-256 ES256 JWS with header
/// `typ: "fabushi-pay-token+jwt"`.
pub fn sign_miniapp_pay_token(
    signer: &ActorJwtSigner,
    claims: &MiniAppPayTokenClaims,
) -> Result<String, SubscriptionError> {
    if claims.order_id.trim().is_empty()
        || claims.app_id.trim().is_empty()
        || claims.merchant_id.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidInput(
            "pay_token requires non-empty order_id, app_id, and merchant_id".to_string(),
        ));
    }
    if claims.amount_minor <= 0 {
        return Err(SubscriptionError::InvalidInput(
            "pay_token amount_minor must be positive".to_string(),
        ));
    }
    let normalized_currency = normalize_payment_currency(&claims.currency)?;
    if claims.currency != normalized_currency {
        return Err(SubscriptionError::InvalidInput(format!(
            "pay_token currency must be canonical uppercase `{normalized_currency}`"
        )));
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "pay_token exp must be strictly greater than iat".to_string(),
        ));
    }
    signer.sign_es256_jws(MINIAPP_PAY_TOKEN_TYP, claims)
}

/// Verifies a compact P-256 ES256 `pay_token` JWS against `jwks`, checking signature,
/// `typ == "fabushi-pay-token+jwt"`, structural bounds, expiry, and clock skew.
pub fn verify_miniapp_pay_token(
    jwks: &JwksDocument,
    token: &str,
    now_secs: i64,
) -> Result<MiniAppPayTokenClaims, SubscriptionError> {
    let claims: MiniAppPayTokenClaims = verify_es256_jws(token, jwks, MINIAPP_PAY_TOKEN_TYP)?;

    if claims.order_id.trim().is_empty()
        || claims.app_id.trim().is_empty()
        || claims.merchant_id.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidJwt(
            "pay_token requires non-empty order_id, app_id, and merchant_id".to_string(),
        ));
    }
    if claims.amount_minor <= 0 {
        return Err(SubscriptionError::InvalidJwt(
            "pay_token amount_minor must be positive".to_string(),
        ));
    }
    let normalized_currency = normalize_payment_currency(&claims.currency)
        .map_err(|e| SubscriptionError::InvalidJwt(e.to_string()))?;
    if claims.currency != normalized_currency {
        return Err(SubscriptionError::InvalidJwt(format!(
            "pay_token currency `{}` must be canonical `{normalized_currency}`",
            claims.currency
        )));
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "pay_token exp must be strictly greater than iat".to_string(),
        ));
    }
    if now_secs >= claims.exp {
        return Err(SubscriptionError::JwtExpired {
            exp: claims.exp,
            now: now_secs,
        });
    }
    if claims.iat > now_secs.saturating_add(MINIAPP_PAY_TOKEN_MAX_CLOCK_SKEW_SECS) {
        return Err(SubscriptionError::JwtNotYetValid {
            iat: claims.iat,
            now: now_secs,
        });
    }

    Ok(claims)
}

/// Signs a merchant webhook or `pre_checkout` callback body using timestamp-bound HMAC-SHA256:
/// `v1=<hex(HMAC_SHA256(secret, "<timestamp_secs>." || body_bytes))>`.
pub fn sign_merchant_webhook(
    secret: &str,
    timestamp_secs: i64,
    body_bytes: &[u8],
) -> Result<String, SubscriptionError> {
    if secret.trim().is_empty() {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "empty merchant webhook secret".to_string(),
        ));
    }
    let payload = merchant_webhook_signed_payload(timestamp_secs, body_bytes);
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, &payload);
    Ok(format!("v1={}", hex_encode(tag.as_ref())))
}

/// Verifies a merchant webhook or `pre_checkout` HMAC-SHA256 signature (`v1=<hex>`, optionally
/// comma-separated for secret rotation) in constant time with replay-window enforcement
/// (`|now_secs - timestamp_secs| <= tolerance_secs`).
pub fn verify_merchant_webhook(
    secret: &str,
    timestamp_secs: i64,
    body_bytes: &[u8],
    header_sig: &str,
    now_secs: i64,
    tolerance_secs: i64,
) -> Result<(), SubscriptionError> {
    if secret.trim().is_empty() {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "empty merchant webhook secret".to_string(),
        ));
    }
    if tolerance_secs < 0 {
        return Err(SubscriptionError::InvalidInput(
            "tolerance_secs must be non-negative".to_string(),
        ));
    }
    if header_sig.trim().is_empty() {
        return Err(SubscriptionError::SignatureVerificationFailed(
            "missing merchant webhook signature header".to_string(),
        ));
    }
    if now_secs.abs_diff(timestamp_secs) > u64::try_from(tolerance_secs).unwrap_or(0) {
        return Err(SubscriptionError::TimestampOutOfTolerance {
            timestamp: timestamp_secs,
            now: now_secs,
            tolerance_secs,
        });
    }

    let mut v1_candidates: Vec<&str> = Vec::new();
    for segment in header_sig
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some((version, value)) = segment.split_once('=') else {
            return Err(SubscriptionError::SignatureVerificationFailed(
                "malformed merchant webhook signature segment".to_string(),
            ));
        };
        if version.trim() == "v1" && !value.trim().is_empty() {
            v1_candidates.push(value.trim());
        }
    }
    if v1_candidates.is_empty() {
        return Err(SubscriptionError::SignatureVerificationFailed(
            "missing `v1` signature in merchant webhook header".to_string(),
        ));
    }

    let payload = merchant_webhook_signed_payload(timestamp_secs, body_bytes);
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    for candidate_hex in v1_candidates {
        if let Ok(candidate_bytes) = hex_decode(candidate_hex)
            && candidate_bytes.len() == 32
            && hmac::verify(&key, &payload, &candidate_bytes).is_ok()
        {
            return Ok(());
        }
    }

    Err(SubscriptionError::SignatureVerificationFailed(
        "merchant webhook v1 HMAC signature mismatch".to_string(),
    ))
}

fn merchant_webhook_signed_payload(timestamp_secs: i64, body_bytes: &[u8]) -> Vec<u8> {
    let prefix = format!("{timestamp_secs}.");
    let mut buf = Vec::with_capacity(prefix.len() + body_bytes.len());
    buf.extend_from_slice(prefix.as_bytes());
    buf.extend_from_slice(body_bytes);
    buf
}
