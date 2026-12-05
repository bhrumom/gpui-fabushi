use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::SubscriptionError;

type HmacSha256 = Hmac<Sha256>;

/// Default Stripe webhook timestamp replay tolerance in seconds (5 minutes).
pub const DEFAULT_STRIPE_TOLERANCE_SECS: i64 = 300;

/// Signs a raw webhook body using Stripe's `Stripe-Signature` HMAC-SHA256 scheme:
/// `t=<timestamp_secs>,v1=<hex(HMAC_SHA256(secret, "<timestamp_secs>." || raw_body))>`.
pub fn sign_stripe_signature(
    secret: &str,
    timestamp_secs: i64,
    raw_body: &[u8],
) -> Result<String, SubscriptionError> {
    if secret.trim().is_empty() {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "empty Stripe webhook secret".to_string(),
        ));
    }
    let digest = compute_stripe_hmac(secret, timestamp_secs, raw_body)?;
    Ok(format!("t={timestamp_secs},v1={}", hex::encode(digest)))
}

/// Verifies a `Stripe-Signature` header against `raw_body`, `secret`, `now_secs`, and
/// `tolerance_secs` (rejecting timestamps outside `|now_secs - t| <= tolerance_secs`).
///
/// Supports multiple `v1=` signatures in the same header (used during Stripe secret rotation)
/// and performs constant-time MAC comparison via `subtle`. Returns the verified timestamp on success.
pub fn verify_stripe_signature(
    header: &str,
    raw_body: &[u8],
    secret: &str,
    now_secs: i64,
    tolerance_secs: i64,
) -> Result<i64, SubscriptionError> {
    if secret.trim().is_empty() {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "empty Stripe webhook secret".to_string(),
        ));
    }
    if tolerance_secs < 0 {
        return Err(SubscriptionError::InvalidInput(
            "tolerance_secs must be non-negative".to_string(),
        ));
    }
    if header.trim().is_empty() {
        return Err(SubscriptionError::SignatureVerificationFailed(
            "missing Stripe-Signature header".to_string(),
        ));
    }

    let mut timestamp: Option<i64> = None;
    let mut v1_sigs: Vec<&str> = Vec::new();

    for segment in header.split(',') {
        let part = segment.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(SubscriptionError::SignatureVerificationFailed(
                "malformed Stripe-Signature segment".to_string(),
            ));
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "t" => {
                let parsed = value.parse::<i64>().map_err(|_| {
                    SubscriptionError::SignatureVerificationFailed(
                        "invalid timestamp in Stripe-Signature".to_string(),
                    )
                })?;
                if let Some(prev) = timestamp
                    && prev != parsed
                {
                    return Err(SubscriptionError::SignatureVerificationFailed(
                        "conflicting timestamps in Stripe-Signature".to_string(),
                    ));
                }
                timestamp = Some(parsed);
            }
            "v1" if !value.is_empty() => {
                v1_sigs.push(value);
            }
            _ => {}
        }
    }

    let ts = timestamp.ok_or_else(|| {
        SubscriptionError::SignatureVerificationFailed(
            "missing timestamp `t` in Stripe-Signature".to_string(),
        )
    })?;
    if v1_sigs.is_empty() {
        return Err(SubscriptionError::SignatureVerificationFailed(
            "missing `v1` signature in Stripe-Signature".to_string(),
        ));
    }

    let delta = now_secs.abs_diff(ts);
    let max_delta = u64::try_from(tolerance_secs).unwrap_or(0);
    if delta > max_delta {
        return Err(SubscriptionError::TimestampOutOfTolerance {
            timestamp: ts,
            now: now_secs,
            tolerance_secs,
        });
    }

    let expected = compute_stripe_hmac(secret, ts, raw_body)?;
    for candidate_hex in v1_sigs {
        let Ok(candidate_bytes) = hex::decode(candidate_hex) else {
            continue;
        };
        if candidate_bytes.len() == expected.len()
            && bool::from(expected.as_slice().ct_eq(candidate_bytes.as_slice()))
        {
            return Ok(ts);
        }
    }

    Err(SubscriptionError::SignatureVerificationFailed(
        "Stripe v1 HMAC signature mismatch".to_string(),
    ))
}

fn compute_stripe_hmac(
    secret: &str,
    timestamp_secs: i64,
    raw_body: &[u8],
) -> Result<[u8; 32], SubscriptionError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|e| {
        SubscriptionError::InvalidKeyMaterial(format!("HMAC key init failed: {e}"))
    })?;
    mac.update(timestamp_secs.to_string().as_bytes());
    mac.update(b".");
    mac.update(raw_body);
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}
