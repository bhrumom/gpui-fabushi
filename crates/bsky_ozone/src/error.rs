//! XRPC error types and HTTP status mappings for `bsky_ozone`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use thiserror::Error;

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for Ozone operations.
pub type OzoneResult<T> = std::result::Result<T, OzoneError>;

/// Canonical Ozone moderation & labeler service errors mapped to ATProto XRPC JSON responses.
#[derive(Debug, Error)]
pub enum OzoneError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("invalid label: {0}")]
    InvalidLabel(String),

    #[error("cannot delete self: {0}")]
    CannotDeleteSelf(String),

    #[error("team member already exists: {0}")]
    MemberAlreadyExists(String),

    #[error("team member not found: {0}")]
    MemberNotFound(String),

    #[error("duplicate external id: {0}")]
    DuplicateExternalId(String),

    #[error("subject has conflicting action: {0}")]
    SubjectHasAction(String),

    #[error("repo not found: {0}")]
    RepoNotFound(String),

    #[error("record not found: {0}")]
    RecordNotFound(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("invalid token: {0}")]
    InvalidToken(String),

    #[error("expired token: {0}")]
    ExpiredToken(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("method not allowed: {0}")]
    MethodNotAllowed(String),

    #[error("upgrade required: {0}")]
    UpgradeRequired(String),

    #[error("internal server error: {0}")]
    Internal(String),
}

impl OzoneError {
    /// Returns the `(HTTP StatusCode, XRPC PascalCase error code, detail message)` triple.
    pub fn to_xrpc_parts(&self) -> (StatusCode, &'static str, String) {
        match self {
            Self::InvalidRequest(m) => (StatusCode::BAD_REQUEST, "InvalidRequest", m.clone()),
            Self::InvalidLabel(m) => (StatusCode::BAD_REQUEST, "InvalidRequest", m.clone()),
            Self::CannotDeleteSelf(m) => (StatusCode::BAD_REQUEST, "CannotDeleteSelf", m.clone()),
            Self::MemberAlreadyExists(m) => {
                (StatusCode::BAD_REQUEST, "MemberAlreadyExists", m.clone())
            }
            Self::MemberNotFound(m) => (StatusCode::NOT_FOUND, "MemberNotFound", m.clone()),
            Self::DuplicateExternalId(m) => {
                (StatusCode::BAD_REQUEST, "DuplicateExternalId", m.clone())
            }
            Self::SubjectHasAction(m) => (StatusCode::BAD_REQUEST, "SubjectHasAction", m.clone()),
            Self::RepoNotFound(m) => (StatusCode::NOT_FOUND, "RepoNotFound", m.clone()),
            Self::RecordNotFound(m) => (StatusCode::NOT_FOUND, "RecordNotFound", m.clone()),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, "NotFound", m.clone()),
            Self::AuthRequired(m) => (StatusCode::UNAUTHORIZED, "AuthRequired", m.clone()),
            Self::InvalidToken(m) => (StatusCode::UNAUTHORIZED, "InvalidToken", m.clone()),
            Self::ExpiredToken(m) => (StatusCode::UNAUTHORIZED, "ExpiredToken", m.clone()),
            Self::Forbidden(m) => (StatusCode::FORBIDDEN, "Forbidden", m.clone()),
            Self::MethodNotAllowed(m) => {
                (StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", m.clone())
            }
            Self::UpgradeRequired(m) => {
                (StatusCode::UPGRADE_REQUIRED, "UpgradeRequired", m.clone())
            }
            Self::Internal(m) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalServerError",
                m.clone(),
            ),
        }
    }
}

impl IntoResponse for OzoneError {
    fn into_response(self) -> Response {
        let (status, code, message) = self.to_xrpc_parts();
        let body = XrpcErrorBody::new(code, Some(message));
        (status, Json(body)).into_response()
    }
}

impl From<AtprotoError> for OzoneError {
    fn from(err: AtprotoError) -> Self {
        match err {
            AtprotoError::Label(msg) => Self::InvalidLabel(msg),
            AtprotoError::Syntax { .. } | AtprotoError::Lexicon { .. } => {
                Self::InvalidRequest(err.to_string())
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for OzoneError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(format!("sqlite error: {err}"))
    }
}

impl From<serde_json::Error> for OzoneError {
    fn from(err: serde_json::Error) -> Self {
        Self::InvalidRequest(format!("JSON error: {err}"))
    }
}
