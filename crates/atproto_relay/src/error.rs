//! Error types and ATProto XRPC JSON error response mapping for `atproto_relay`.

use std::fmt;

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use atproto_core::error::AtprotoError;
use atproto_core::lexicon::XrpcErrorBody;

/// Result alias for `atproto_relay` operations.
pub type RelayResult<T> = std::result::Result<T, RelayError>;

/// Structured Relay error mapped directly to ATProto XRPC HTTP status codes and error identifiers.
#[derive(Debug)]
pub enum RelayError {
    InvalidRequest(String),
    HostBanned(String),
    HostNotFound(String),
    RepoNotFound(String),
    RepoTakendown(String),
    FutureRev(String),
    NonMonotonicRev(String),
    InvalidCommit(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    MethodNotAllowed(String),
    UpgradeRequired(String),
    RateLimitExceeded(String),
    Upstream(String),
    ServiceUnavailable(String),
    Database(rusqlite::Error),
    Atproto(AtprotoError),
    Internal(String),
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(m) => write!(f, "InvalidRequest: {m}"),
            Self::HostBanned(m) => write!(f, "HostBanned: {m}"),
            Self::HostNotFound(m) => write!(f, "HostNotFound: {m}"),
            Self::RepoNotFound(m) => write!(f, "RepoNotFound: {m}"),
            Self::RepoTakendown(m) => write!(f, "RepoTakendown: {m}"),
            Self::FutureRev(m) => write!(f, "FutureRev: {m}"),
            Self::NonMonotonicRev(m) => write!(f, "NonMonotonicRev: {m}"),
            Self::InvalidCommit(m) => write!(f, "InvalidCommit: {m}"),
            Self::Unauthorized(m) => write!(f, "AuthRequired: {m}"),
            Self::Forbidden(m) => write!(f, "Forbidden: {m}"),
            Self::NotFound(m) => write!(f, "NotFound: {m}"),
            Self::MethodNotAllowed(m) => write!(f, "MethodNotAllowed: {m}"),
            Self::UpgradeRequired(m) => write!(f, "UpgradeRequired: {m}"),
            Self::RateLimitExceeded(m) => write!(f, "RateLimitExceeded: {m}"),
            Self::Upstream(m) => write!(f, "UpstreamFailure: {m}"),
            Self::ServiceUnavailable(m) => write!(f, "ServiceUnavailable: {m}"),
            Self::Database(e) => write!(f, "Database error: {e}"),
            Self::Atproto(e) => write!(f, "ATProto protocol error: {e}"),
            Self::Internal(m) => write!(f, "Internal error: {m}"),
        }
    }
}

impl std::error::Error for RelayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(e) => Some(e),
            Self::Atproto(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for RelayError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err)
    }
}

impl From<AtprotoError> for RelayError {
    fn from(err: AtprotoError) -> Self {
        Self::Atproto(err)
    }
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
