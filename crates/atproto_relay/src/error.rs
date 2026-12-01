//! Error types and ATProto XRPC JSON error response mapping for `atproto_relay`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use thiserror::Error;

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for `atproto_relay` operations.
pub type RelayResult<T> = std::result::Result<T, RelayError>;

/// Structured Relay error mapped directly to ATProto XRPC HTTP status codes and error identifiers.
#[derive(Debug, Error)]
pub enum RelayError {
    #[error("InvalidRequest: {0}")]
    InvalidRequest(String),

    #[error("HostBanned: {0}")]
    HostBanned(String),

    #[error("HostNotFound: {0}")]
    HostNotFound(String),

    #[error("RepoNotFound: {0}")]
    RepoNotFound(String),

    #[error("RepoTakendown: {0}")]
    RepoTakendown(String),

    #[error("FutureRev: {0}")]
    FutureRev(String),

    #[error("NonMonotonicRev: {0}")]
    NonMonotonicRev(String),

    #[error("InvalidCommit: {0}")]
    InvalidCommit(String),

    #[error("AuthRequired: {0}")]
    Unauthorized(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("NotFound: {0}")]
    NotFound(String),

    #[error("MethodNotAllowed: {0}")]
    MethodNotAllowed(String),

    #[error("UpgradeRequired: {0}")]
    UpgradeRequired(String),

    #[error("RateLimitExceeded: {0}")]
    RateLimitExceeded(String),

    #[error("UpstreamFailure: {0}")]
    Upstream(String),

    #[error("ServiceUnavailable: {0}")]
    ServiceUnavailable(String),

    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("ATProto protocol error: {0}")]
    Atproto(#[from] AtprotoError),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl RelayError {
    /// Returns the HTTP status code and canonical ATProto XRPC error identifier.
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "InvalidRequest"),
            Self::HostBanned(_) => (StatusCode::FORBIDDEN, "HostBanned"),
            Self::HostNotFound(_) => (StatusCode::BAD_REQUEST, "HostNotFound"),
            Self::RepoNotFound(_) => (StatusCode::BAD_REQUEST, "RepoNotFound"),
            Self::RepoTakendown(_) => (StatusCode::BAD_REQUEST, "RepoTakendown"),
            Self::FutureRev(_) => (StatusCode::BAD_REQUEST, "FutureRev"),
            Self::NonMonotonicRev(_) => (StatusCode::BAD_REQUEST, "NonMonotonicRev"),
            Self::InvalidCommit(_) => (StatusCode::BAD_REQUEST, "InvalidCommit"),
            Self::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "AuthRequired"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "Forbidden"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NotFound"),
            Self::MethodNotAllowed(_) => (StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed"),
            Self::UpgradeRequired(_) => (StatusCode::UPGRADE_REQUIRED, "UpgradeRequired"),
            Self::RateLimitExceeded(_) => (StatusCode::TOO_MANY_REQUESTS, "RateLimitExceeded"),
            Self::Upstream(_) => (StatusCode::BAD_GATEWAY, "UpstreamFailure"),
            Self::ServiceUnavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable"),
            Self::Atproto(_) => (StatusCode::BAD_REQUEST, "InvalidRequest"),
            Self::Database(_) | Self::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError")
            }
        }
    }

    /// Returns the human-readable error message exposed in `XrpcErrorBody.message`.
    pub fn message(&self) -> String {
        match self {
            Self::InvalidRequest(m)
            | Self::HostBanned(m)
            | Self::HostNotFound(m)
            | Self::RepoNotFound(m)
            | Self::RepoTakendown(m)
            | Self::FutureRev(m)
            | Self::NonMonotonicRev(m)
            | Self::InvalidCommit(m)
            | Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::MethodNotAllowed(m)
            | Self::UpgradeRequired(m)
            | Self::RateLimitExceeded(m)
            | Self::Upstream(m)
            | Self::ServiceUnavailable(m)
            | Self::Internal(m) => m.clone(),
            Self::Database(err) => format!("storage error: {err}"),
            Self::Atproto(err) => err.to_string(),
        }
    }
}

impl IntoResponse for RelayError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let body = XrpcErrorBody::new(code, Some(self.message()));
        let mut resp = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"atproto-relay-admin\""),
            );
        }
        resp
    }
}
