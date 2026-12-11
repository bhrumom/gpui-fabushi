#![forbid(unsafe_code)]

//! Pure-Rust cryptographic primitives for Fabushi MiniApp Offline Entitlement Leases
//! (`typ: "fabushi-entitlement+jwt"`).
//!
//! Enables commercial / paid `.fapp` plugins to verify purchase & subscription rights
//! completely offline on Desktop, Mobile, and Extension hosts using the platform's
//! published P-256 ES256 JWKS (`/.well-known/jwks.json`), bound strictly to:
//! - `aud`: target reverse-DNS `app_id`
//! - `sub`: per-app isolated `openid` (`fb_oid_*`)
//! - optional `device_id`: bound device fingerprint
//! - bounded offline lease expiry (`exp`, default 14 days, hard cap 30 days)
//! - optional `subscription_expires_at`: underlying subscription cutoff.

pub use gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind;
use serde::{Deserialize, Serialize};

use crate::actor_jwt::{ActorJwtSigner, JwksDocument, verify_es256_jws};
use crate::error::SubscriptionError;

/// Required JWT header `typ` for Fabushi MiniApp offline entitlement lease tokens.
pub const MINIAPP_ENTITLEMENT_TOKEN_TYP: &str = "fabushi-entitlement+jwt";
/// Default offline entitlement lease duration (14 days, in seconds).
pub const DEFAULT_ENTITLEMENT_LEASE_SECS: i64 = 14 * 24 * 60 * 60;
/// Minimum allowed offline entitlement lease duration (1 hour, in seconds).
pub const MIN_ENTITLEMENT_LEASE_SECS: i64 = 60 * 60;
/// Maximum allowed offline entitlement lease duration (30 days, in seconds).
pub const MAX_ENTITLEMENT_LEASE_SECS: i64 = 30 * 24 * 60 * 60;
/// Maximum allowed forward clock skew on `iat` when verifying entitlement tokens (seconds).
pub const MINIAPP_ENTITLEMENT_MAX_CLOCK_SKEW_SECS: i64 = 30;

/// Authoritative platform-signed claims embedded in a `fabushi-entitlement+jwt` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppEntitlementClaims {
    pub iss: String,
    /// Per-app isolated OpenID (`fb_oid_*`) of the entitled user.
    pub sub: String,
    /// Target MiniApp reverse-DNS `app_id`.
    pub aud: String,
    /// Unique lease identifier (`ent_*`).
    pub jti: String,
    pub entitlement_kind: MiniAppEntitlementKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
    pub iat: i64,
    pub exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_expires_at: Option<i64>,
}

/// Clamps a requested offline entitlement lease duration into `[MIN_ENTITLEMENT_LEASE_SECS, MAX_ENTITLEMENT_LEASE_SECS]`.
pub fn clamp_entitlement_lease_secs(requested: Option<i64>) -> i64 {
    requested
        .unwrap_or(DEFAULT_ENTITLEMENT_LEASE_SECS)
        .clamp(MIN_ENTITLEMENT_LEASE_SECS, MAX_ENTITLEMENT_LEASE_SECS)
}

/// Signs [`MiniAppEntitlementClaims`] into a compact P-256 ES256 JWS with header
/// `typ: "fabushi-entitlement+jwt"`.
pub fn sign_miniapp_entitlement_token(
    signer: &ActorJwtSigner,
    claims: &MiniAppEntitlementClaims,
) -> Result<String, SubscriptionError> {
    if claims.iss.trim().is_empty()
        || claims.sub.trim().is_empty()
        || claims.aud.trim().is_empty()
        || claims.jti.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidInput(
            "entitlement token requires non-empty iss, sub, aud, and jti".to_string(),
        ));
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "entitlement token exp must be strictly greater than iat".to_string(),
        ));
    }
    let lease_secs = claims.exp.saturating_sub(claims.iat);
    if lease_secs > MAX_ENTITLEMENT_LEASE_SECS {
        return Err(SubscriptionError::InvalidInput(format!(
            "entitlement lease duration {lease_secs}s exceeds maximum {MAX_ENTITLEMENT_LEASE_SECS}s"
        )));
    }
    if let Some(sub_exp) = claims.subscription_expires_at {
        if sub_exp <= claims.iat {
            return Err(SubscriptionError::InvalidInput(
                "subscription_expires_at must be strictly greater than iat".to_string(),
            ));
        }
    }
    signer.sign_es256_jws(MINIAPP_ENTITLEMENT_TOKEN_TYP, claims)
}

/// Verifies a compact P-256 ES256 MiniApp offline entitlement lease JWS against `jwks`.
///
/// Strictly enforces (fail-closed):
/// - Valid ES256 signature under a pinned key in `jwks` with `typ == "fabushi-entitlement+jwt"`
/// - Exact `aud == expected_app_id`
/// - Optional `iss`, `sub`, and `device_id` bindings
/// - Non-expired `exp` and `subscription_expires_at` (when present)
/// - Bounded forward clock skew on `iat` (`<= 30s`) and bounded lease span (`<= 30 days`)
pub fn verify_miniapp_entitlement_token(
    jwks: &JwksDocument,
    token: &str,
    expected_issuer: Option<&str>,
    expected_app_id: &str,
    expected_sub: Option<&str>,
    expected_device_id: Option<&str>,
    now_secs: i64,
) -> Result<MiniAppEntitlementClaims, SubscriptionError> {
    let claims: MiniAppEntitlementClaims =
        verify_es256_jws(token, jwks, MINIAPP_ENTITLEMENT_TOKEN_TYP)?;

    if claims.iss.trim().is_empty()
        || claims.sub.trim().is_empty()
        || claims.aud.trim().is_empty()
        || claims.jti.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidJwt(
            "entitlement token missing required iss/sub/aud/jti".to_string(),
        ));
    }
    if let Some(exp_iss) = expected_issuer.map(str::trim).filter(|s| !s.is_empty()) {
        if claims.iss.trim() != exp_iss {
            return Err(SubscriptionError::InvalidJwt(format!(
                "entitlement token issuer `{}` does not match expected `{exp_iss}`",
                claims.iss
            )));
        }
    }
    if !claims.aud.eq_ignore_ascii_case(expected_app_id.trim()) {
        return Err(SubscriptionError::InvalidJwt(format!(
            "entitlement token audience `{}` does not match app `{}`",
            claims.aud,
            expected_app_id.trim()
        )));
    }
    if let Some(exp_sub) = expected_sub.map(str::trim).filter(|s| !s.is_empty()) {
        if claims.sub.trim() != exp_sub {
            return Err(SubscriptionError::InvalidJwt(
                "entitlement token subject mismatch".to_string(),
            ));
        }
    }
    if let Some(bound_dev) = claims
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(caller_dev) = expected_device_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(SubscriptionError::InvalidJwt(
                "entitlement token is device-bound but no device_id was provided".to_string(),
            ));
        };
        if bound_dev != caller_dev {
            return Err(SubscriptionError::InvalidJwt(
                "entitlement token device_id binding mismatch".to_string(),
            ));
        }
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "entitlement token exp must be strictly greater than iat".to_string(),
        ));
    }
    if claims.exp.saturating_sub(claims.iat) > MAX_ENTITLEMENT_LEASE_SECS {
        return Err(SubscriptionError::InvalidJwt(
            "entitlement token lease duration exceeds hard cap".to_string(),
        ));
    }
    if now_secs >= claims.exp {
        return Err(SubscriptionError::JwtExpired {
            exp: claims.exp,
            now: now_secs,
        });
    }
    if let Some(sub_exp) = claims.subscription_expires_at {
        if now_secs >= sub_exp {
            return Err(SubscriptionError::JwtExpired {
                exp: sub_exp,
                now: now_secs,
            });
        }
    }
    if claims.iat > now_secs.saturating_add(MINIAPP_ENTITLEMENT_MAX_CLOCK_SKEW_SECS) {
        return Err(SubscriptionError::JwtNotYetValid {
            iat: claims.iat,
            now: now_secs,
        });
    }

    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::miniapp_payments::{
        MiniAppGoodsType, MiniAppPayTokenClaims, sign_miniapp_pay_token,
    };

    fn test_signer() -> ActorJwtSigner {
        ActorJwtSigner::generate().expect("test P-256 signer")
    }

    fn sample_claims(now: i64) -> MiniAppEntitlementClaims {
        MiniAppEntitlementClaims {
            iss: "https://fabushi.app".to_string(),
            sub: "fb_oid_user123".to_string(),
            aud: "com.acme.pro-plugin".to_string(),
            jti: "ent_test_001".to_string(),
            entitlement_kind: MiniAppEntitlementKind::Purchased,
            plan_id: Some("pro-lifetime".to_string()),
            order_id: Some("ord_mapp_001".to_string()),
            device_id: Some("dev_mac_01".to_string()),
            min_version: Some("1.0.0".to_string()),
            max_version: None,
            iat: now,
            exp: now + DEFAULT_ENTITLEMENT_LEASE_SECS,
            subscription_expires_at: None,
        }
    }

    #[test]
    fn entitlement_token_roundtrip_and_strict_bindings() {
        let signer = test_signer();
        let jwks = signer.jwks();
        let now = 1_765_000_000;
        let claims = sample_claims(now);

        let token = sign_miniapp_entitlement_token(&signer, &claims).expect("sign");
        let verified = verify_miniapp_entitlement_token(
            &jwks,
            &token,
            Some("https://fabushi.app"),
            "com.acme.pro-plugin",
            Some("fb_oid_user123"),
            Some("dev_mac_01"),
            now + 60,
        )
        .expect("verify");
        assert_eq!(verified, claims);

        // Wrong app_id rejected
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &token,
            Some("https://fabushi.app"),
            "com.other.app",
            Some("fb_oid_user123"),
            Some("dev_mac_01"),
            now + 60,
        )
        .is_err());

        // Wrong subject rejected
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &token,
            Some("https://fabushi.app"),
            "com.acme.pro-plugin",
            Some("fb_oid_attacker"),
            Some("dev_mac_01"),
            now + 60,
        )
        .is_err());

        // Wrong or missing device_id rejected for device-bound token
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &token,
            Some("https://fabushi.app"),
            "com.acme.pro-plugin",
            Some("fb_oid_user123"),
            Some("dev_other"),
            now + 60,
        )
        .is_err());
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &token,
            Some("https://fabushi.app"),
            "com.acme.pro-plugin",
            Some("fb_oid_user123"),
            None,
            now + 60,
        )
        .is_err());
    }

    #[test]
    fn entitlement_token_rejects_expiry_tamper_and_wrong_typ() {
        let signer = test_signer();
        let jwks = signer.jwks();
        let now = 1_765_000_000;
        let mut claims = sample_claims(now);
        claims.entitlement_kind = MiniAppEntitlementKind::Subscription;
        claims.subscription_expires_at = Some(now + 3600);
        let token = sign_miniapp_entitlement_token(&signer, &claims).expect("sign");

        // Subscription expiry triggers even before lease exp
        assert!(matches!(
            verify_miniapp_entitlement_token(
                &jwks,
                &token,
                None,
                "com.acme.pro-plugin",
                None,
                Some("dev_mac_01"),
                now + 3600,
            ),
            Err(SubscriptionError::JwtExpired { .. })
        ));

        // Tampered signature rejected
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &tampered,
            None,
            "com.acme.pro-plugin",
            None,
            Some("dev_mac_01"),
            now + 10,
        )
        .is_err());

        // Cross-type token confusion (pay_token passed as entitlement_token) rejected
        let pay_tok = sign_miniapp_pay_token(
            &signer,
            &MiniAppPayTokenClaims {
                order_id: "ord_1".into(),
                app_id: "com.acme.pro-plugin".into(),
                merchant_id: "mch_1".into(),
                amount_minor: 500,
                currency: "XTR".into(),
                goods_type: MiniAppGoodsType::Digital,
                iat: now,
                exp: now + 600,
            },
        )
        .expect("pay_token");
        assert!(verify_miniapp_entitlement_token(
            &jwks,
            &pay_tok,
            None,
            "com.acme.pro-plugin",
            None,
            None,
            now + 10,
        )
        .is_err());
    }

    #[test]
    fn rejects_excessive_lease_duration() {
        let signer = test_signer();
        let now = 1_765_000_000;
        let mut claims = sample_claims(now);
        claims.exp = now + MAX_ENTITLEMENT_LEASE_SECS + 1;
        assert!(sign_miniapp_entitlement_token(&signer, &claims).is_err());
    }
}
