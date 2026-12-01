//! Structured error types and ATProto XRPC JSON error responses for `bsky_appview`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use thiserror::Error;

use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for AppView operations.
pub type AppViewResult<T> = Result<T, AppViewError>;

/// Domain and protocol errors surfaced by `bsky_appview`.
#[derive(Debug, Error)]
pub enum AppViewError {
    #[error("InvalidRequest: {0}")]
    InvalidRequest(String),

    #[error("BadQueryString: {0}")]
    BadQueryString(String),

    #[error("ActorNotFound: {0}")]
    ActorNotFound(String),

    #[error("UnknownFeed: {0}")]
    UnknownFeed(String),

    #[error("UnknownList: {0}")]
    UnknownList(String),

    #[error("NotFound: {0}")]
    NotFound(String),

    #[error("AuthRequired: {0}")]
    AuthRequired(String),

    #[error("InvalidToken: {0}")]
    InvalidToken(String),

    #[error("ExpiredToken: {0}")]
    ExpiredToken(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("MethodNotImplemented: {0}")]
    MethodNotImplemented(String),

    #[error("InternalServerError: {0}")]
    Internal(String),
}

impl AppViewError {
    /// Returns the HTTP status code and canonical ATProto PascalCase error code.
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "InvalidRequest"),
            Self::BadQueryString(_) => (StatusCode::BAD_REQUEST, "BadQueryString"),
            Self::ActorNotFound(_) => (StatusCode::BAD_REQUEST, "ActorNotFound"),
            Self::UnknownFeed(_) => (StatusCode::BAD_REQUEST, "UnknownFeed"),
            Self::UnknownList(_) => (StatusCode::BAD_REQUEST, "UnknownList"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NotFound"),
            Self::AuthRequired(_) => (StatusCode::UNAUTHORIZED, "AuthRequired"),
            Self::InvalidToken(_) => (StatusCode::UNAUTHORIZED, "InvalidToken"),
            Self::ExpiredToken(_) => (StatusCode::UNAUTHORIZED, "ExpiredToken"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "Forbidden"),
            Self::MethodNotImplemented(_) => (StatusCode::NOT_IMPLEMENTED, "MethodNotImplemented"),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError"),
        }
    }

    /// Returns the human-readable error detail message without the code prefix.
    pub fn detail(&self) -> &str {
        match self {
            Self::InvalidRequest(m)
            | Self::BadQueryString(m)
            | Self::ActorNotFound(m)
            | Self::UnknownFeed(m)
            | Self::UnknownList(m)
            | Self::NotFound(m)
            | Self::AuthRequired(m)
            | Self::InvalidToken(m)
            | Self::ExpiredToken(m)
            | Self::Forbidden(m)
            | Self::MethodNotImplemented(m)
            | Self::Internal(m) => m.as_str(),
        }
    }
}

impl IntoResponse for AppViewError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let body = XrpcErrorBody::new(code, Some(self.detail().to_owned()));
        (status, Json(body)).into_response()
    }
}

impl From<atproto_core::AtprotoError> for AppViewError {
    fn from(err: atproto_core::AtprotoError) -> Self {
        Self::InvalidRequest(err.to_string())
    }
}

impl From<rusqlite::Error> for AppViewError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(format!("sqlite error: {err}"))
    }
}

impl From<serde_json::Error> for AppViewError {
    fn from(err: serde_json::Error) -> Self {
        Self::InvalidRequest(format!("json error: {err}"))
    }
}

impl From<tantivy::TantivyError> for AppViewError {
    fn from(err: tantivy::TantivyError) -> Self {
        Self::Internal(format!("search index error: {err}"))
    }
}

impl From<std::io::Error> for AppViewError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(format!("io error: {err}"))
    }
}
