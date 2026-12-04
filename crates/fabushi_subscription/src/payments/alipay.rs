use std::collections::BTreeMap;

use base64::Engine as _;

use crate::error::SubscriptionError;

/// Builds the canonical Alipay RSA2 signing string: excludes `sign`, `sign_type`, and empty values,
/// orders keys ASCII-lexicographically (`BTreeMap`), and joins `k=v` pairs with `&`.
pub fn alipay_canonical_sign_content(params: &BTreeMap<String, String>) -> String {
    params
        .iter()
        .filter(|(k, v)| k.as_str() != "sign" && k.as_str() != "sign_type" && !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Strips optional PEM `-----BEGIN ...-----` / `-----END ...-----` armor lines and all whitespace,
/// then Base64-decodes the underlying DER bytes.
pub fn decode_pem_or_base64_der(raw: &str) -> Result<Vec<u8>, SubscriptionError> {
    let normalized = raw.replace("\\n", "\n").replace("\\r", "");
    let mut b64 = String::with_capacity(normalized.len());
    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || (trimmed.starts_with("-----BEGIN ") && trimmed.ends_with("-----"))
            || (trimmed.starts_with("-----END ") && trimmed.ends_with("-----"))
        {
            continue;
        }
        for ch in trimmed.chars() {
            if !ch.is_ascii_whitespace() {
                b64.push(ch);
            }
        }
    }
    if b64.is_empty() {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "empty key material".to_string(),
        ));
    }
    base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| {
            SubscriptionError::InvalidKeyMaterial(format!("invalid base64 key material: {e}"))
        })
}

/// Extracts PKCS#1 `RSAPublicKey` DER bytes from an X.509 SPKI PEM/base64 public key
/// (or raw PKCS#1 DER fallback), rejecting malformed or non-RSA keys.
pub fn parse_alipay_public_key_pkcs1(
    public_key_pem_or_b64: &str,
) -> Result<Vec<u8>, SubscriptionError> {
    let der = decode_pem_or_base64_der(public_key_pem_or_b64)?;
    let pkcs1 = match spki::SubjectPublicKeyInfoRef::try_from(der.as_slice()) {
        Ok(spki_ref) => {
            if spki_ref.algorithm.oid.to_string() != "1.2.840.113549.1.1.1" {
                return Err(SubscriptionError::InvalidKeyMaterial(format!(
                    "expected RSA public key OID (1.2.840.113549.1.1.1), got {}",
                    spki_ref.algorithm.oid
                )));
            }
            spki_ref.subject_public_key.raw_bytes().to_vec()
        }
        Err(_) => der,
    };
    if pkcs1.len() < 128 || pkcs1.first() != Some(&0x30) {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "malformed RSA public key DER structure".to_string(),
        ));
    }
    Ok(pkcs1)
}

/// Signs a canonical Alipay payload with PKCS#8 RSA-SHA256 (`RSA2`) and returns Base64 signature.
pub fn alipay_sign_rsa2(
    canonical: &str,
    private_key_pem_or_b64: &str,
) -> Result<String, SubscriptionError> {
    let der = decode_pem_or_base64_der(private_key_pem_or_b64)?;
    let key_pair = ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|e| {
        SubscriptionError::InvalidKeyMaterial(format!("invalid PKCS#8 RSA private key: {e}"))
    })?;
    let mut sig = vec![0u8; key_pair.public().modulus_len()];
    let rng = ring::rand::SystemRandom::new();
    key_pair
        .sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &rng,
            canonical.as_bytes(),
            &mut sig,
        )
        .map_err(|e| {
            SubscriptionError::SignatureVerificationFailed(format!("RSA2 signing failed: {e}"))
        })?;
    Ok(base64::engine::general_purpose::STANDARD.encode(&sig))
}

/// Verifies a Base64 Alipay `RSA2` (`SHA256withRSA`) signature over `canonical` against an
/// X.509 SPKI (or PKCS#1 fallback) RSA public key.
pub fn alipay_verify_rsa2(
    canonical: &str,
    signature_b64: &str,
    public_key_pem_or_b64: &str,
) -> Result<(), SubscriptionError> {
    let sig_clean: String = signature_b64
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if sig_clean.is_empty() {
        return Err(SubscriptionError::SignatureVerificationFailed(
            "empty signature".to_string(),
        ));
    }
    let pkcs1_der = parse_alipay_public_key_pkcs1(public_key_pem_or_b64)?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_clean.as_bytes())
        .map_err(|e| {
            SubscriptionError::SignatureVerificationFailed(format!(
                "invalid base64 signature: {e}"
            ))
        })?;
    ring::signature::UnparsedPublicKey::new(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        &pkcs1_der,
    )
    .verify(canonical.as_bytes(), &sig_bytes)
    .map_err(|_| {
        SubscriptionError::SignatureVerificationFailed(
            "RSA2 signature verification failed".to_string(),
        )
    })
}

/// Parses a non-negative decimal Alipay yuan amount string (up to 2 decimal places) into cents (fen).
pub fn parse_alipay_amount_cents(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    let (whole_str, frac_str) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
        || frac_str.len() > 2
    {
        return None;
    }
    let whole: i64 = whole_str.parse().ok()?;
    let frac: i64 = match frac_str.len() {
        0 => 0,
        1 => frac_str.parse::<i64>().ok()? * 10,
        2 => frac_str.parse::<i64>().ok()?,
        _ => return None,
    };
    whole.checked_mul(100)?.checked_add(frac)
}
