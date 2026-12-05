use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use crate::error::SubscriptionError;
use crate::payments::alipay::{alipay_sign_rsa2, alipay_verify_rsa2};

/// Required byte length of a WeChat Pay API v3 AES-256-GCM symmetric key.
pub const WECHAT_API_V3_KEY_LEN: usize = 32;
/// Required byte length of a WeChat Pay v3 AEAD_AES_256_GCM nonce.
pub const WECHAT_AEAD_NONCE_LEN: usize = NONCE_LEN;

/// Builds the canonical WeChat Pay v3 webhook verification message:
/// `"{timestamp}\n{nonce}\n{body}\n"`.
pub fn wechat_canonical_sign_message(timestamp: &str, nonce: &str, body: &str) -> String {
    format!("{timestamp}\n{nonce}\n{body}\n")
}

/// Builds the canonical WeChat Pay v3 outbound HTTP request signature message:
/// `"{METHOD}\n{canonical_url}\n{timestamp}\n{nonce}\n{body}\n"`.
pub fn wechat_canonical_request_message(
    method: &str,
    canonical_url: &str,
    timestamp: &str,
    nonce: &str,
    body: &str,
) -> String {
    format!(
        "{}\n{canonical_url}\n{timestamp}\n{nonce}\n{body}\n",
        method.trim().to_ascii_uppercase()
    )
}

/// Signs a WeChat Pay v3 canonical message with PKCS#8 RSA-SHA256 (`SHA256-RSA2048`).
pub fn wechat_sign_rsa_sha256(
    message: &str,
    private_key_pem_or_b64: &str,
) -> Result<String, SubscriptionError> {
    alipay_sign_rsa2(message, private_key_pem_or_b64)
}

/// Verifies a Base64 WeChat Pay v3 RSA-SHA256 signature against a platform SPKI/PKCS#1 public key.
pub fn wechat_verify_rsa_sha256(
    message: &str,
    signature_b64: &str,
    platform_public_key_pem_or_b64: &str,
) -> Result<(), SubscriptionError> {
    alipay_verify_rsa2(message, signature_b64, platform_public_key_pem_or_b64)
}

/// Encrypts a WeChat Pay v3 callback payload using genuine `AEAD_AES_256_GCM` and returns Base64
/// (`ciphertext || 16-byte GCM authentication tag`).
pub fn wechat_encrypt_aead_aes_256_gcm(
    api_v3_key: &[u8],
    associated_data: &[u8],
    nonce: &[u8],
    plaintext: &[u8],
) -> Result<String, SubscriptionError> {
    if api_v3_key.len() != WECHAT_API_V3_KEY_LEN {
        return Err(SubscriptionError::InvalidKeyMaterial(format!(
            "WeChat API v3 key must be {WECHAT_API_V3_KEY_LEN} bytes, got {}",
            api_v3_key.len()
        )));
    }
    let nonce_arr: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| {
        SubscriptionError::InvalidInput(format!(
            "WeChat AEAD nonce must be {NONCE_LEN} bytes, got {}",
            nonce.len()
        ))
    })?;

    let unbound = UnboundKey::new(&AES_256_GCM, api_v3_key).map_err(|_| {
        SubscriptionError::InvalidKeyMaterial("invalid AES-256-GCM key".to_string())
    })?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_arr),
        Aad::from(associated_data),
        &mut in_out,
    )
    .map_err(|_| SubscriptionError::EncryptionFailed("AES-256-GCM seal failed".to_string()))?;

    Ok(base64::engine::general_purpose::STANDARD.encode(in_out))
}

/// Decrypts a Base64 WeChat Pay v3 `AEAD_AES_256_GCM` callback resource payload.
pub fn wechat_decrypt_aead_aes_256_gcm(
    api_v3_key: &[u8],
    associated_data: &[u8],
    nonce: &[u8],
    ciphertext_b64: &str,
) -> Result<Vec<u8>, SubscriptionError> {
    if api_v3_key.len() != WECHAT_API_V3_KEY_LEN {
        return Err(SubscriptionError::InvalidKeyMaterial(format!(
            "WeChat API v3 key must be {WECHAT_API_V3_KEY_LEN} bytes, got {}",
            api_v3_key.len()
        )));
    }
    let nonce_arr: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| {
        SubscriptionError::InvalidInput(format!(
            "WeChat AEAD nonce must be {NONCE_LEN} bytes, got {}",
            nonce.len()
        ))
    })?;

    let cleaned: String = ciphertext_b64
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Err(SubscriptionError::DecryptionFailed(
            "empty ciphertext".to_string(),
        ));
    }
    let mut buf = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|e| {
            SubscriptionError::DecryptionFailed(format!("invalid base64 ciphertext: {e}"))
        })?;
    if buf.len() < AES_256_GCM.tag_len() {
        return Err(SubscriptionError::DecryptionFailed(
            "ciphertext shorter than GCM tag".to_string(),
        ));
    }

    let unbound = UnboundKey::new(&AES_256_GCM, api_v3_key).map_err(|_| {
        SubscriptionError::InvalidKeyMaterial("invalid AES-256-GCM key".to_string())
    })?;
    let key = LessSafeKey::new(unbound);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::from(associated_data),
            &mut buf,
        )
        .map_err(|_| {
            SubscriptionError::DecryptionFailed(
                "AES-256-GCM authentication tag verification failed".to_string(),
            )
        })?;

    Ok(plaintext.to_vec())
}
