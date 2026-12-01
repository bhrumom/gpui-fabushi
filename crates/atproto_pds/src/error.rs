//! XRPC-compliant error types and Axum HTTP response conversion for `atproto_pds`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use thiserror::Error;

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Unified error type for all AT Protocol PDS operations and HTTP/XRPC handlers.
#[derive(Debug, Error)]
pub enum PdsError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("invalid handle: {0}")]
    InvalidHandle(String),
    #[error("handle not available: {0}")]
    HandleNotAvailable(String),
    #[error("invalid invite code: {0}")]
    InvalidInviteCode(String),
    #[error("bad expiration: {0}")]
    BadExpiration(String),
    #[error("invalid swap: {0}")]
    InvalidSwap(String),
    #[error("record not found: {0}")]
    RecordNotFound(String),
    #[error("blob not found: {0}")]
    BlobNotFound(String),
    #[error("block not found: {0}")]
    BlockNotFound(String),
    #[error("repo not found: {0}")]
    RepoNotFound(String),
    #[error("repo takendown: {0}")]
    RepoTakendown(String),
    #[error("repo suspended: {0}")]
    RepoSuspended(String),
    #[error("repo deactivated: {0}")]
    RepoDeactivated(String),
    #[error("account takendown: {0}")]
    AccountTakedown(String),
    #[error("authentication required: {0}")]
    AuthRequired(String),
    #[error("invalid token: {0}")]
    InvalidToken(String),
    #[error("expired token: {0}")]
    ExpiredToken(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("method not allowed: {0}")]
    MethodNotAllowed(String),
    #[error("payload too large: {0}")]
    PayloadTooLarge(String),
    #[error("upgrade required: {0}")]
    UpgradeRequired(String),
    #[error("upstream error: {0}")]
    UpstreamError(String),
    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl PdsError {
    /// Returns the HTTP status code and ATProto XRPC error identifier pair.
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "InvalidRequest"),
            Self::InvalidHandle(_) => (StatusCode::BAD_REQUEST, "InvalidHandle"),
            Self::HandleNotAvailable(_) => (StatusCode::BAD_REQUEST, "HandleNotAvailable"),
            Self::InvalidInviteCode(_) => (StatusCode::BAD_REQUEST, "InvalidInviteCode"),
            Self::BadExpiration(_) => (StatusCode::BAD_REQUEST, "BadExpiration"),
            Self::InvalidSwap(_) => (StatusCode::BAD_REQUEST, "InvalidSwap"),
            Self::RecordNotFound(_) => (StatusCode::BAD_REQUEST, "RecordNotFound"),
            Self::BlobNotFound(_) => (StatusCode::BAD_REQUEST, "BlobNotFound"),
            Self::BlockNotFound(_) => (StatusCode::BAD_REQUEST, "BlockNotFound"),
            Self::RepoNotFound(_) => (StatusCode::BAD_REQUEST, "RepoNotFound"),
            Self::RepoTakendown(_) => (StatusCode::BAD_REQUEST, "RepoTakendown"),
            Self::RepoSuspended(_) => (StatusCode::BAD_REQUEST, "RepoSuspended"),
            Self::RepoDeactivated(_) => (StatusCode::BAD_REQUEST, "RepoDeactivated"),
            Self::AccountTakedown(_) => (StatusCode::BAD_REQUEST, "AccountTakedown"),
            Self::AuthRequired(_) => (StatusCode::UNAUTHORIZED, "AuthRequired"),
            Self::InvalidToken(_) => (StatusCode::UNAUTHORIZED, "InvalidToken"),
            Self::ExpiredToken(_) => (StatusCode::UNAUTHORIZED, "ExpiredToken"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "Forbidden"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NotFound"),
            Self::MethodNotAllowed(_) => (StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed"),
            Self::PayloadTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "PayloadTooLarge"),
            Self::UpgradeRequired(_) => (StatusCode::UPGRADE_REQUIRED, "UpgradeRequired"),
            Self::UpstreamError(_) => (StatusCode::BAD_GATEWAY, "UpstreamFailure"),
            Self::ServiceUnavailable(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable")
            }
            Self::Database(_) => (StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError"),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError"),
        }
    }

    /// Returns the human-readable detail message without the error variant prefix.
    pub fn detail(&self) -> &str {
        match self {
            Self::InvalidRequest(m)
            | Self::InvalidHandle(m)
            | Self::HandleNotAvailable(m)
            | Self::InvalidInviteCode(m)
            | Self::BadExpiration(m)
            | Self::InvalidSwap(m)
            | Self::RecordNotFound(m)
            | Self::BlobNotFound(m)
            | Self::BlockNotFound(m)
            | Self::RepoNotFound(m)
            | Self::RepoTakendown(m)
            | Self::RepoSuspended(m)
            | Self::RepoDeactivated(m)
            | Self::AccountTakedown(m)
            | Self::AuthRequired(m)
            | Self::InvalidToken(m)
            | Self::ExpiredToken(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::MethodNotAllowed(m)
            | Self::PayloadTooLarge(m)
            | Self::UpgradeRequired(m)
            | Self::UpstreamError(m)
            | Self::ServiceUnavailable(m)
            | Self::Database(m)
            | Self::Internal(m) => m.as_str(),
        }
    }
}

impl IntoResponse for PdsError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let body = XrpcErrorBody::new(code, Some(self.detail().to_owned()));
        (status, Json(body)).into_response()
    }
}

impl From<AtprotoError> for PdsError {
    fn from(err: AtprotoError) -> Self {
        match err {
            AtprotoError::Syntax { kind, message } if kind == "handle" => {
                Self::InvalidHandle(message)
            }
            AtprotoError::Syntax { message, .. }
            | AtprotoError::Cid(message)
            | AtprotoError::Cbor(message)
            | AtprotoError::NonCanonicalCbor(message)
            | AtprotoError::Json(message)
            | AtprotoError::Blob(message)
            | AtprotoError::RichText(message)
            | AtprotoError::Lexicon { message, .. }
            | AtprotoError::Car(message) => Self::InvalidRequest(message),
            AtprotoError::FloatsNotAllowed => {
                Self::InvalidRequest("floats are forbidden in ATProto DRISL data model".to_owned())
            }
            AtprotoError::CarHashMismatch { expected, actual } => {
                Self::InvalidRequest(format!("CAR block hash mismatch: expected {expected}, got {actual}"))
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for PdsError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

impl From<serde_json::Error> for PdsError {
    fn from(err: serde_json::Error) -> Self {
        Self::InvalidRequest(format!("JSON error: {err}"))
    }
}

/// Convenience result alias for PDS operations.
pub type PdsResult<T> = std::result::Result<T, PdsError>;
