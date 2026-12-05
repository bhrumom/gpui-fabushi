use base64::Engine as _;
use p256::ecdsa::signature::Verifier as _;
use p256::pkcs8::DecodePublicKey as _;
use serde::{Deserialize, Serialize};

use crate::error::SubscriptionError;
use crate::payments::alipay::{
    alipay_verify_rsa2, decode_pem_or_base64_der, parse_alipay_public_key_pkcs1,
};

/// Public key material used to verify an Apple StoreKit 2 JWS transaction signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IapVerificationKey {
    /// P-256 public key encoded as X.509 SPKI PEM or raw Base64 DER (`ES256`).
    Es256SpkiPemOrB64(String),
    /// P-256 public key in SEC1 compressed or uncompressed bytes (`ES256`).
    Es256Sec1(Vec<u8>),
    /// RSA public key encoded as X.509 SPKI or PKCS#1 PEM/Base64 DER (`RS256`).
    Rs256PemOrB64(String),
}

/// Decoded Apple StoreKit 2 signed transaction payload (`JWSTransactionDecodedPayload`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppleStoreKitTransaction {
    pub transaction_id: String,
    pub original_transaction_id: String,
    pub product_id: String,
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_account_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// Verified Google Play Billing purchase payload (`INAPP_PURCHASE_DATA`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GooglePlayPurchase {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    pub package_name: String,
    pub product_id: String,
    pub purchase_time: i64,
    pub purchase_state: i32,
    pub purchase_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_renewing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct StoreKitJwsHeader {
    alg: String,
}

/// Verifies a compact 3-part Apple StoreKit 2 JWS (`header.payload.signature`) using ES256 or RS256
/// and returns the authenticated [`AppleStoreKitTransaction`].
pub fn verify_apple_storekit2_jws(
    jws: &str,
    verifier_key: &IapVerificationKey,
) -> Result<AppleStoreKitTransaction, SubscriptionError> {
    let mut parts = jws.trim().split('.');
    let header_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWS header segment".to_string()))?;
    let payload_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWS payload segment".to_string()))?;
    let sig_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWS signature segment".to_string()))?;
    if parts.next().is_some() {
        return Err(SubscriptionError::InvalidJwt(
            "JWS must have exactly 3 dot-separated segments".to_string(),
        ));
    }

    let header_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(header_b64.as_bytes())
        .map_err(|e| SubscriptionError::InvalidJwt(format!("invalid JWS header base64url: {e}")))?;
    let header: StoreKitJwsHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| SubscriptionError::InvalidJwt(format!("invalid JWS header JSON: {e}")))?;

    let sig_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| {
            SubscriptionError::SignatureVerificationFailed(format!(
                "invalid JWS signature base64url: {e}"
            ))
        })?;
    let signing_input = format!("{header_b64}.{payload_b64}");

    match verifier_key {
        IapVerificationKey::Es256SpkiPemOrB64(key_str) => {
            if header.alg != "ES256" {
                return Err(SubscriptionError::SignatureVerificationFailed(format!(
                    "expected ES256 JWS header alg, got `{}`",
                    header.alg
                )));
            }
            let der = decode_pem_or_base64_der(key_str)?;
            let vk = p256::ecdsa::VerifyingKey::from_public_key_der(&der).map_err(|e| {
                SubscriptionError::InvalidKeyMaterial(format!(
                    "invalid P-256 SPKI public key: {e}"
                ))
            })?;
            verify_p256_jws_signature(&vk, signing_input.as_bytes(), &sig_bytes)?;
        }
        IapVerificationKey::Es256Sec1(sec1) => {
            if header.alg != "ES256" {
                return Err(SubscriptionError::SignatureVerificationFailed(format!(
                    "expected ES256 JWS header alg, got `{}`",
                    header.alg
                )));
            }
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(sec1).map_err(|e| {
                SubscriptionError::InvalidKeyMaterial(format!(
                    "invalid P-256 SEC1 public key: {e}"
                ))
            })?;
            verify_p256_jws_signature(&vk, signing_input.as_bytes(), &sig_bytes)?;
        }
        IapVerificationKey::Rs256PemOrB64(key_str) => {
            if header.alg != "RS256" {
                return Err(SubscriptionError::SignatureVerificationFailed(format!(
                    "expected RS256 JWS header alg, got `{}`",
                    header.alg
                )));
            }
            let pkcs1_der = parse_alipay_public_key_pkcs1(key_str)?;
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::RSA_PKCS1_2048_8192_SHA256,
                &pkcs1_der,
            )
            .verify(signing_input.as_bytes(), &sig_bytes)
            .map_err(|_| {
                SubscriptionError::SignatureVerificationFailed(
                    "RS256 StoreKit JWS signature verification failed".to_string(),
                )
            })?;
        }
    }

    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|e| {
            SubscriptionError::InvalidJwt(format!("invalid JWS payload base64url: {e}"))
        })?;
    let tx: AppleStoreKitTransaction = serde_json::from_slice(&payload_bytes).map_err(|e| {
        SubscriptionError::InvalidJwt(format!("invalid StoreKit transaction JSON: {e}"))
    })?;

    if tx.transaction_id.trim().is_empty()
        || tx.original_transaction_id.trim().is_empty()
        || tx.product_id.trim().is_empty()
        || tx.bundle_id.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidJwt(
            "StoreKit transaction missing required identifier fields".to_string(),
        ));
    }

    Ok(tx)
}

fn verify_p256_jws_signature(
    vk: &p256::ecdsa::VerifyingKey,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> Result<(), SubscriptionError> {
    if sig_bytes.len() != 64 {
        return Err(SubscriptionError::SignatureVerificationFailed(format!(
            "ES256 JWS signature must be 64 bytes (r || s), got {}",
            sig_bytes.len()
        )));
    }
    let sig = p256::ecdsa::Signature::from_slice(sig_bytes).map_err(|e| {
        SubscriptionError::SignatureVerificationFailed(format!("invalid ES256 signature: {e}"))
    })?;
    vk.verify(signing_input, &sig).map_err(|_| {
        SubscriptionError::SignatureVerificationFailed(
            "ES256 StoreKit JWS signature verification failed".to_string(),
        )
    })
}

/// Verifies a Google Play purchase JSON payload using RSA-SHA256 and returns the structured
/// [`GooglePlayPurchase`] record.
pub fn verify_google_play_purchase(
    payload: &str,
    signature_b64: &str,
    public_key_pem_or_b64: &str,
) -> Result<GooglePlayPurchase, SubscriptionError> {
    if payload.trim().is_empty() {
        return Err(SubscriptionError::InvalidInput(
            "empty Google Play purchase payload".to_string(),
        ));
    }
    alipay_verify_rsa2(payload, signature_b64, public_key_pem_or_b64)?;
    let purchase: GooglePlayPurchase = serde_json::from_str(payload).map_err(|e| {
        SubscriptionError::InvalidInput(format!("invalid Google Play purchase JSON: {e}"))
    })?;
    if purchase.package_name.trim().is_empty()
        || purchase.product_id.trim().is_empty()
        || purchase.purchase_token.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidInput(
            "Google Play purchase missing required fields".to_string(),
        ));
    }
    Ok(purchase)
}

/// Enforcement policy for validating a cryptographically verified Apple StoreKit 2 transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppleIapPolicy<'a> {
    pub expected_bundle_id: &'a str,
    pub allow_sandbox: bool,
    pub now_ms: i64,
}

/// Validates business-level invariants on a verified [`AppleStoreKitTransaction`]:
/// - exact `bundle_id` match against the configured app bundle identifier,
/// - rejection of revoked transactions (`revocation_date.is_some()`),
/// - rejection of `Sandbox`/`Xcode`/non-`Production` environments unless `allow_sandbox == true`,
/// - rejection of expired subscription receipts (`expires_date <= now_ms`).
pub fn validate_apple_storekit_policy(
    tx: &AppleStoreKitTransaction,
    policy: &AppleIapPolicy<'_>,
) -> Result<(), SubscriptionError> {
    let expected = policy.expected_bundle_id.trim();
    if expected.is_empty() || !tx.bundle_id.trim().eq_ignore_ascii_case(expected) {
        return Err(SubscriptionError::InvalidInput(format!(
            "Apple IAP bundle_id `{}` does not match expected `{expected}`",
            tx.bundle_id
        )));
    }
    if tx.revocation_date.is_some() {
        return Err(SubscriptionError::InvalidInput(
            "Apple StoreKit transaction has been revoked".to_string(),
        ));
    }
    if let Some(env_raw) = tx.environment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let is_prod = env_raw.eq_ignore_ascii_case("Production");
        let is_sandbox =
            env_raw.eq_ignore_ascii_case("Sandbox") || env_raw.eq_ignore_ascii_case("Xcode");
        if !is_prod && !(policy.allow_sandbox && is_sandbox) {
            return Err(SubscriptionError::InvalidInput(format!(
                "Apple StoreKit environment `{env_raw}` is not permitted"
            )));
        }
    }
    if let Some(exp_ms) = tx.expires_date {
        if exp_ms <= policy.now_ms {
            return Err(SubscriptionError::InvalidInput(format!(
                "Apple StoreKit transaction expired at {exp_ms}"
            )));
        }
    }
    Ok(())
}

/// Validates business-level invariants on a verified [`GooglePlayPurchase`]:
/// - `purchase_state == 0` (Purchased),
/// - exact `package_name` match against the configured Android package identifier.
pub fn validate_google_play_policy(
    purchase: &GooglePlayPurchase,
    expected_package_name: &str,
) -> Result<(), SubscriptionError> {
    if purchase.purchase_state != 0 {
        return Err(SubscriptionError::InvalidInput(
            "Google Play purchase_state must be 0 (purchased)".to_string(),
        ));
    }
    let expected = expected_package_name.trim();
    if expected.is_empty() || !purchase.package_name.trim().eq_ignore_ascii_case(expected) {
        return Err(SubscriptionError::InvalidInput(format!(
            "Google Play package_name `{}` does not match expected `{expected}`",
            purchase.package_name
        )));
    }
    Ok(())
}

