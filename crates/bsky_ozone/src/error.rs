//! XRPC error types and HTTP status mappings for `bsky_ozone`.

use std::fmt;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for Ozone operations.
pub type OzoneResult<T> = std::result::Result<T, OzoneError>;

/// Canonical Ozone moderation & labeler service errors mapped to ATProto XRPC JSON responses.
#[derive(Debug)]
pub enum OzoneError {
    InvalidRequest(String),
    InvalidLabel(String),
    CannotDeleteSelf(String),
    MemberAlreadyExists(String),
    MemberNotFound(String),
    DuplicateExternalId(String),
    SubjectHasAction(String),
    RepoNotFound(String),
    RecordNotFound(String),
    NotFound(String),
    AuthRequired(String),
    InvalidToken(String),
    ExpiredToken(String),
    Forbidden(String),
    MethodNotAllowed(String),
    UpgradeRequired(String),
    Internal(String),
}

impl fmt::Display for OzoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            Self::InvalidLabel(m) => write!(f, "invalid label: {m}"),
            Self::CannotDeleteSelf(m) => write!(f, "cannot delete self: {m}"),
            Self::MemberAlreadyExists(m) => write!(f, "team member already exists: {m}"),
            Self::MemberNotFound(m) => write!(f, "team member not found: {m}"),
            Self::DuplicateExternalId(m) => write!(f, "duplicate external id: {m}"),
            Self::SubjectHasAction(m) => write!(f, "subject has conflicting action: {m}"),
            Self::RepoNotFound(m) => write!(f, "repo not found: {m}"),
            Self::RecordNotFound(m) => write!(f, "record not found: {m}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::AuthRequired(m) => write!(f, "authentication required: {m}"),
            Self::InvalidToken(m) => write!(f, "invalid token: {m}"),
            Self::ExpiredToken(m) => write!(f, "expired token: {m}"),
            Self::Forbidden(m) => write!(f, "forbidden: {m}"),
            Self::MethodNotAllowed(m) => write!(f, "method not allowed: {m}"),
            Self::UpgradeRequired(m) => write!(f, "upgrade required: {m}"),
            Self::Internal(m) => write!(f, "internal server error: {m}"),
        }
    }
}

impl std::error::Error for OzoneError {}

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
