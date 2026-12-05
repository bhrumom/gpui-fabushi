use thiserror::Error;

/// Domain errors for Fabushi subscription billing, quotas, keys, and payment cryptography.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SubscriptionError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("unknown billing plan: {0}")]
    UnknownPlan(String),

    #[error("unknown model: {0}")]
    UnknownModel(String),

    #[error("invalid cryptographic key material: {0}")]
    InvalidKeyMaterial(String),

    #[error("signature verification failed: {0}")]
    SignatureVerificationFailed(String),

    #[error(
        "timestamp {timestamp} is outside tolerance window of {tolerance_secs}s around {now}"
    )]
    TimestampOutOfTolerance {
        timestamp: i64,
        now: i64,
        tolerance_secs: i64,
    },

    #[error("encryption failed: {0}")]
    EncryptionFailed(String),

    #[error("decryption failed: {0}")]
    DecryptionFailed(String),

    #[error("invalid API key format: {0}")]
    InvalidApiKeyFormat(String),

    #[error("API key has been revoked")]
    ApiKeyRevoked,

    #[error("API key expired at {expired_at_ms}")]
    ApiKeyExpired { expired_at_ms: i64 },

    #[error("API key lacks required scope: {required}")]
    InsufficientScope { required: String },

    #[error("invalid JWT: {0}")]
    InvalidJwt(String),

    #[error("JWT expired at {exp} (now={now})")]
    JwtExpired { exp: i64, now: i64 },

    #[error("JWT not yet valid (iat={iat}, now={now})")]
    JwtNotYetValid { iat: i64, now: i64 },

    #[error("unknown JWKS key id: {0}")]
    UnknownKeyId(String),

    #[error("numeric overflow: {0}")]
    MathOverflow(String),
}
