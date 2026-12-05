use ring::hmac;

use crate::error::SubscriptionError;
use crate::std_codec::{hex_decode, hex_encode};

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
    let payload = stripe_signed_payload(timestamp_secs, raw_body);
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, &payload);
    Ok(format!("t={timestamp_secs},v1={}", hex_encode(tag.as_ref())))
}

/// Verifies a `Stripe-Signature` header against `raw_body`, `secret`, `now_secs`, and
/// `tolerance_secs` (rejecting timestamps outside `|now_secs - t| <= tolerance_secs`).
///
/// Supports multiple `v1=` signatures in the same header (used during Stripe secret rotation)
/// and performs constant-time MAC verification via `ring::hmac::verify`. Returns the verified timestamp on success.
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

    for part in header.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((key, value)) = part.split_once('=') else {
            return Err(SubscriptionError::SignatureVerificationFailed(
                "malformed Stripe-Signature segment".to_string(),
            ));
        };
        let (key, value) = (key.trim(), value.trim());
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
            "v1" if !value.is_empty() => v1_sigs.push(value),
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

    if now_secs.abs_diff(ts) > u64::try_from(tolerance_secs).unwrap_or(0) {
        return Err(SubscriptionError::TimestampOutOfTolerance {
            timestamp: ts,
            now: now_secs,
            tolerance_secs,
        });
    }

    let payload = stripe_signed_payload(ts, raw_body);
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    for candidate_hex in v1_sigs {
        if let Ok(candidate_bytes) = hex_decode(candidate_hex)
            && hmac::verify(&key, &payload, &candidate_bytes).is_ok()
        {
            return Ok(ts);
        }
    }

    Err(SubscriptionError::SignatureVerificationFailed(
        "Stripe v1 HMAC signature mismatch".to_string(),
    ))
}

fn stripe_signed_payload(timestamp_secs: i64, raw_body: &[u8]) -> Vec<u8> {
    let prefix = format!("{timestamp_secs}.");
    let mut buf = Vec::with_capacity(prefix.len() + raw_body.len());
    buf.extend_from_slice(prefix.as_bytes());
    buf.extend_from_slice(raw_body);
    buf
}
