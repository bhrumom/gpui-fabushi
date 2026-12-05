use gpui_telegram_proto::{ApiKeyPermissionLevel, ApiKeyResourceScope, ScopedApiKey};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};

use crate::error::SubscriptionError;
use crate::std_codec::{ct_eq_bytes, hex_decode, hex_encode};

/// Prefix shared by all Fabushi personal and service-account workspace API keys.
pub const API_KEY_PREFIX: &str = "fb_sk_";
/// Character length of the public lookup identifier immediately following `fb_sk_`.
pub const API_KEY_PREFIX_ID_LEN: usize = 12;
/// Entropy in bytes for the secret suffix of a generated API key (256 bits).
pub const API_KEY_SECRET_BYTES: usize = 32;

/// Freshly generated API key material. Only `key_prefix` and `key_hash` should be persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedApiKey {
    /// Complete secret key (`fb_sk_<12-char-prefix>_<64-hex-secret>`), shown once on creation.
    pub full_key: String,
    /// Non-secret display & lookup prefix (`fb_sk_<12-char-prefix>`).
    pub key_prefix: String,
    /// Lowercase SHA-256 hex digest of `full_key` stored at rest.
    pub key_hash: String,
}

/// Generates a cryptographically random scoped API key (`fb_sk_<12-hex>_<64-hex>`).
pub fn generate_scoped_api_key() -> Result<GeneratedApiKey, SubscriptionError> {
    let rng = SystemRandom::new();
    let mut prefix_bytes = [0u8; 6];
    let mut secret_bytes = [0u8; API_KEY_SECRET_BYTES];
    rng.fill(&mut prefix_bytes)
        .map_err(|_| SubscriptionError::InvalidKeyMaterial("CSPRNG failure".to_string()))?;
    rng.fill(&mut secret_bytes)
        .map_err(|_| SubscriptionError::InvalidKeyMaterial("CSPRNG failure".to_string()))?;

    let prefix_id = hex_encode(&prefix_bytes);
    let secret_hex = hex_encode(&secret_bytes);
    let key_prefix = format!("{API_KEY_PREFIX}{prefix_id}");
    let full_key = format!("{key_prefix}_{secret_hex}");
    let key_hash = hash_api_key(&full_key);

    Ok(GeneratedApiKey {
        full_key,
        key_prefix,
        key_hash,
    })
}

/// Computes the lowercase SHA-256 hex digest stored at rest for an API key.
pub fn hash_api_key(raw_key: &str) -> String {
    hex_encode(digest(&SHA256, raw_key.as_bytes()).as_ref())
}

/// Constant-time verification of a raw API key against its stored SHA-256 hex digest.
pub fn verify_api_key_hash(raw_key: &str, expected_hash: &str) -> bool {
    let Ok(expected_bytes) = hex_decode(expected_hash.trim()) else {
        return false;
    };
    if expected_bytes.len() != 32 {
        return false;
    }
    let actual = digest(&SHA256, raw_key.as_bytes());
    ct_eq_bytes(actual.as_ref(), &expected_bytes)
}

/// Validates structural format of a Fabushi scoped API key (`fb_sk_<12-alnum>_<32..=128-secret>`).
pub fn is_valid_api_key_format(raw_key: &str) -> bool {
    let Some(rest) = raw_key.strip_prefix(API_KEY_PREFIX) else {
        return false;
    };
    let Some((prefix_id, secret)) = rest.split_once('_') else {
        return false;
    };
    if prefix_id.len() != API_KEY_PREFIX_ID_LEN
        || !prefix_id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return false;
    }
    if !(32..=128).contains(&secret.len()) {
        return false;
    }
    secret
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Extracts the non-secret `fb_sk_<12-char-prefix>` identifier from a syntactically valid key.
pub fn extract_api_key_prefix(raw_key: &str) -> Option<String> {
    if !is_valid_api_key_format(raw_key) {
        return None;
    }
    let rest = raw_key.strip_prefix(API_KEY_PREFIX)?;
    let (prefix_id, _) = rest.split_once('_')?;
    Some(format!("{API_KEY_PREFIX}{prefix_id}"))
}

/// Authorizes `key` for `required_scope` at `now_ms`, rejecting revoked, expired, or under-scoped keys.
pub fn check_api_key_access(
    key: &ScopedApiKey,
    required_scope: ApiKeyResourceScope,
    now_ms: i64,
) -> Result<(), SubscriptionError> {
    if key.revoked_at_ms.is_some() {
        return Err(SubscriptionError::ApiKeyRevoked);
    }
    if let Some(exp) = key.expires_at_ms
        && now_ms >= exp
    {
        return Err(SubscriptionError::ApiKeyExpired { expired_at_ms: exp });
    }

    match key.permission_level {
        ApiKeyPermissionLevel::All => Ok(()),
        ApiKeyPermissionLevel::ReadOnly => {
            if required_scope.is_read_only_allowed() {
                Ok(())
            } else {
                Err(SubscriptionError::InsufficientScope {
                    required: required_scope.as_str().to_string(),
                })
            }
        }
        ApiKeyPermissionLevel::Restricted => {
            if key.scopes.contains(&required_scope) {
                Ok(())
            } else {
                Err(SubscriptionError::InsufficientScope {
                    required: required_scope.as_str().to_string(),
                })
            }
        }
    }
}
