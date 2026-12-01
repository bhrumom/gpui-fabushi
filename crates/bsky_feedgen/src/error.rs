//! XRPC error types and HTTP mappings for `bsky_feedgen`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use thiserror::Error;

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for Feed Generator operations.
pub type FeedGenResult<T> = std::result::Result<T, FeedGenError>;

/// Canonical ATProto Custom Feed Generator errors mapped to XRPC JSON responses.
#[derive(Debug, Error)]
pub enum FeedGenError {
    #[error("unknown feed: {0}")]
    UnknownFeed(String),

    #[error("unsupported algorithm: {0}")]
    UnsupportedAlgorithm(String),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("invalid token: {0}")]
    InvalidToken(String),

    #[error("expired token: {0}")]
    ExpiredToken(String),

    #[error("internal server error: {0}")]
    Internal(String),
}

impl FeedGenError {
    /// Returns the `(HTTP StatusCode, XRPC PascalCase error code, message)` triple.
    pub fn to_xrpc_parts(&self) -> (StatusCode, &'static str, String) {
        match self {
            Self::UnknownFeed(m) => (StatusCode::BAD_REQUEST, "UnknownFeed", m.clone()),
            Self::UnsupportedAlgorithm(m) => {
                (StatusCode::BAD_REQUEST, "UnsupportedAlgorithm", m.clone())
            }
            Self::InvalidRequest(m) => (StatusCode::BAD_REQUEST, "InvalidRequest", m.clone()),
            Self::AuthRequired(m) => (StatusCode::UNAUTHORIZED, "AuthRequired", m.clone()),
            Self::InvalidToken(m) => (StatusCode::UNAUTHORIZED, "InvalidToken", m.clone()),
            Self::ExpiredToken(m) => (StatusCode::UNAUTHORIZED, "ExpiredToken", m.clone()),
            Self::Internal(m) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalServerError",
                m.clone(),
            ),
        }
    }
}

impl IntoResponse for FeedGenError {
    fn into_response(self) -> Response {
        let (status, code, message) = self.to_xrpc_parts();
        let body = XrpcErrorBody::new(code, Some(message));
        (status, Json(body)).into_response()
    }
}

impl From<AtprotoError> for FeedGenError {
    fn from(err: AtprotoError) -> Self {
        match err {
            AtprotoError::Syntax { .. } | AtprotoError::Lexicon { .. } => {
                Self::InvalidRequest(err.to_string())
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for FeedGenError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(format!("sqlite error: {err}"))
    }
}

impl From<serde_json::Error> for FeedGenError {
    fn from(err: serde_json::Error) -> Self {
        Self::InvalidRequest(format!("JSON error: {err}"))
    }
}
