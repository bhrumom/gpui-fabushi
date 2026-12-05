use std::fmt;

/// Domain errors for Fabushi subscription billing, quotas, keys, and payment cryptography.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionError {
    InvalidInput(String),
    UnknownPlan(String),
    UnknownModel(String),
    InvalidKeyMaterial(String),
    SignatureVerificationFailed(String),
    TimestampOutOfTolerance {
        timestamp: i64,
        now: i64,
        tolerance_secs: i64,
    },
    EncryptionFailed(String),
    DecryptionFailed(String),
    InvalidApiKeyFormat(String),
    ApiKeyRevoked,
    ApiKeyExpired {
        expired_at_ms: i64,
    },
    InsufficientScope {
        required: String,
    },
    InvalidJwt(String),
    JwtExpired {
        exp: i64,
        now: i64,
    },
    JwtNotYetValid {
        iat: i64,
        now: i64,
    },
    UnknownKeyId(String),
    MathOverflow(String),
}

impl fmt::Display for SubscriptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::UnknownPlan(p) => write!(f, "unknown billing plan: {p}"),
            Self::UnknownModel(m) => write!(f, "unknown model: {m}"),
            Self::InvalidKeyMaterial(msg) => write!(f, "invalid cryptographic key material: {msg}"),
            Self::SignatureVerificationFailed(msg) => {
                write!(f, "signature verification failed: {msg}")
            }
            Self::TimestampOutOfTolerance {
                timestamp,
                now,
                tolerance_secs,
            } => write!(
                f,
                "timestamp {timestamp} is outside tolerance window of {tolerance_secs}s around {now}"
            ),
            Self::EncryptionFailed(msg) => write!(f, "encryption failed: {msg}"),
            Self::DecryptionFailed(msg) => write!(f, "decryption failed: {msg}"),
            Self::InvalidApiKeyFormat(msg) => write!(f, "invalid API key format: {msg}"),
            Self::ApiKeyRevoked => f.write_str("API key has been revoked"),
            Self::ApiKeyExpired { expired_at_ms } => {
                write!(f, "API key expired at {expired_at_ms}")
            }
            Self::InsufficientScope { required } => {
                write!(f, "API key lacks required scope: {required}")
            }
            Self::InvalidJwt(msg) => write!(f, "invalid JWT: {msg}"),
            Self::JwtExpired { exp, now } => write!(f, "JWT expired at {exp} (now={now})"),
            Self::JwtNotYetValid { iat, now } => {
                write!(f, "JWT not yet valid (iat={iat}, now={now})")
            }
            Self::UnknownKeyId(kid) => write!(f, "unknown JWKS key id: {kid}"),
            Self::MathOverflow(msg) => write!(f, "numeric overflow: {msg}"),
        }
    }
}

impl std::error::Error for SubscriptionError {}
