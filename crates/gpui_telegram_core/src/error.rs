use std::fmt;

/// Unified error hierarchy for GPUI Telegram domain, networking, storage, and sync operations
#[derive(Debug)]
pub enum TelegramError {
    Auth(String),
    AuthFailed(String),
    GenerationFenced { expected: u64, actual: u64 },
    NotFound(String),
    PtsSequenceGap { last_seen: u64, incoming: u64 },
    SnapshotRequired,
    PermissionDenied(String),
    Validation(String),
    Database(String),
    Network(String),
    Serialization(String),
    Internal(String),
}

impl fmt::Display for TelegramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(msg) => write!(f, "Authentication error: {msg}"),
            Self::AuthFailed(msg) => write!(f, "Authentication failed: {msg}"),
            Self::GenerationFenced { expected, actual } => write!(
                f,
                "Session stale or generation fenced: expected {expected}, actual {actual}"
            ),
            Self::NotFound(msg) => write!(f, "Entity not found: {msg}"),
            Self::PtsSequenceGap { last_seen, incoming } => write!(
                f,
                "PTS sequence gap detected: last_seen {last_seen}, incoming {incoming}"
            ),
            Self::SnapshotRequired => write!(f, "Snapshot required for recovery"),
            Self::PermissionDenied(msg) => write!(f, "Permission denied: {msg}"),
            Self::Validation(msg) => write!(f, "Validation error: {msg}"),
            Self::Database(msg) => write!(f, "Database error: {msg}"),
            Self::Network(msg) => write!(f, "Network error: {msg}"),
            Self::Serialization(msg) => write!(f, "Serialization error: {msg}"),
            Self::Internal(msg) => write!(f, "Internal error: {msg}"),
        }
    }
}

impl std::error::Error for TelegramError {}

pub type Result<T> = std::result::Result<T, TelegramError>;

impl From<serde_json::Error> for TelegramError {
    fn from(err: serde_json::Error) -> Self {
        TelegramError::Serialization(err.to_string())
    }
}

impl From<std::io::Error> for TelegramError {
    fn from(err: std::io::Error) -> Self {
        TelegramError::Internal(err.to_string())
    }
}

impl From<std::num::ParseIntError> for TelegramError {
    fn from(err: std::num::ParseIntError) -> Self {
        TelegramError::Validation(err.to_string())
    }
}

