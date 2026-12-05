//! Canonical Fabushi async HTTP client and shared error/query plumbing for `/api/v1/fabushi/*`.
//!
//! Consolidates structured `snake_case` API error extraction, query encoding, bot-scope routing,
//! and authenticated JSON request execution previously duplicated across legacy `hermes_client`
//! and `orca_client`.

use std::fmt;

use gpui_telegram_proto::fabushi_harness_contracts::{
    FabushiHarnessHealthDto, FabushiHarnessOverviewDto, FabushiHarnessToolCatalogResponse,
    FabushiRpcRequest, FabushiRpcResponse,
};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;

/// Structured error returned by [`FabushiClient`] (and legacy `OrcaClient` alias), preserving
/// exact server `snake_case` error codes from `{"error": {"code": "...", "message": "..."}}`.
#[derive(Debug, Error)]
pub enum FabushiClientError {
    #[error("Fabushi API error ({status}, {code}): {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("Proxy error: {0}")]
    Proxy(String),
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl FabushiClientError {
    /// Extracts structured `(code, message)` from a Fabushi API error response body in canonical
    /// precedence order:
    /// `error.code` -> `error_detail.code` -> `error` (string) -> `code` (string) -> HTTP default.
    pub fn from_response(status: u16, body: &str) -> Self {
        let trimmed = body.trim();
        let (code, message) = extract_fabushi_error_fields(status, trimmed);
        Self::Api {
            status,
            code,
            message,
        }
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => Some(code.as_str()),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_code(&self, expected: &str) -> bool {
        self.code() == Some(expected)
    }
}

impl From<FabushiClientError> for HttpClientError {
    fn from(err: FabushiClientError) -> Self {
        match err {
            FabushiClientError::Network(e) => Self::Network(e),
            FabushiClientError::Proxy(msg) => Self::Proxy(msg),
            FabushiClientError::Serialization(e) => Self::Serialization(e),
            FabushiClientError::Api {
                status: 401,
                message,
                ..
            } => Self::Unauthorized(message),
            FabushiClientError::Api {
                status: 409,
                code,
                message,
            } => Self::Conflict(format!("{code}: {message}")),
            FabushiClientError::Api {
                status,
                code,
                message,
            } => Self::Api {
                status,
                message: format!("{code}: {message}"),
            },
        }
    }
}

impl From<HttpClientError> for FabushiClientError {
    fn from(err: HttpClientError) -> Self {
        match err {
            HttpClientError::Network(e) => Self::Network(e),
            HttpClientError::Proxy(msg) => Self::Proxy(msg),
            HttpClientError::Serialization(e) => Self::Serialization(e),
            HttpClientError::Unauthorized(msg) => Self::Api {
                status: 401,
                code: "unauthorized".to_string(),
                message: msg,
            },
            HttpClientError::Conflict(msg) => Self::Api {
                status: 409,
                code: "conflict".to_string(),
                message: msg,
            },
            HttpClientError::Api { status, message } => Self::Api {
                status,
                code: default_code_for_status(status).to_string(),
                message,
            },
        }
    }
}

pub(crate) fn default_code_for_status(status: u16) -> &'static str {
    match status {
        400 => "invalid_argument",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        408 => "wait_timeout",
        409 => "conflict",
        410 => "expired",
        413 => "payload_too_large",
        422 => "unprocessable_entity",
        429 => "rate_limited",
        503 => "service_unavailable",
        _ => "server_error",
    }
}

/// Extracts `(code, message)` from a Fabushi JSON or plain-text HTTP error body.
pub fn extract_fabushi_error_fields(status: u16, body: &str) -> (String, String) {
    let trimmed = body.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let code = val
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str)
            .or_else(|| {
                val.get("error_detail")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
            })
            .or_else(|| val.get("error").and_then(Value::as_str))
            .or_else(|| val.get("code").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_code_for_status(status))
            .to_string();

        let message = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .or_else(|| {
                val.get("error_detail")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
            })
            .or_else(|| val.get("message").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}: {code}"));

        return (code, message);
    }

    let code = default_code_for_status(status).to_string();
    let message = if trimmed.is_empty() {
        format!("HTTP {status} error")
    } else {
        trimmed.to_string()
    };
    (code, message)
}

/// Builds a URL path with RFC 3986 percent-encoded query parameters.
pub fn build_query_path(base: &str, params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let mut out = String::from(base);
    let mut sep = if base.contains('?') { '&' } else { '?' };
    for (k, v) in params {
        out.push(sep);
        out.push_str(&percent_encode_rfc3986(k));
        out.push('=');
        out.push_str(&percent_encode_rfc3986(v));
        sep = '&';
    }
    out
}

/// Shared authenticated JSON HTTP request helper over [`HttpClient`] preserving structured
/// [`FabushiClientError`] codes.
pub async fn send_fabushi_json<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
    http: &HttpClient,
    token: Option<&str>,
    method: Method,
    path: &str,
    body: Option<&B>,
) -> Result<R, FabushiClientError> {
    let client = http.client.clone();
    let url = http.endpoint_url(path);
    let bearer = token.map(ToOwned::to_owned);
    let json_body = match body {
        Some(b) => Some(serde_json::to_value(b)?),
        None => None,
    };
    let (status, text) = http
        .run_on_tokio(async move {
            let mut req = client.request(method, &url);
            if let Some(ref t) = bearer {
                req = req.bearer_auth(t);
            }
            if let Some(ref val) = json_body {
                req = req.json(val);
            }
            let resp = req.send().await?;
            let status = resp.status().as_u16();
            let text = resp.text().await?;
            Ok((status, text))
        })
        .await
        .map_err(FabushiClientError::from)?;

    if !(200..300).contains(&status) {
        return Err(FabushiClientError::from_response(status, &text));
    }
    Ok(serde_json::from_str(&text)?)
}

/// Canonical async client targeting `/api/v1/fabushi/*` Unified Agent Harness & RPC endpoints.
#[derive(Clone)]
pub struct FabushiClient {
    http: HttpClient,
    token: Option<String>,
}

impl fmt::Debug for FabushiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FabushiClient")
            .field("base_url", &self.http.base_url)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

impl FabushiClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http, token: None }
    }

    pub fn from_url(base_url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            http: HttpClient::new(base_url.into()),
            token,
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub async fn send_json<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<R, FabushiClientError> {
        send_fabushi_json(&self.http, self.token.as_deref(), method, path, body).await
    }

    pub async fn harness_status(&self) -> Result<FabushiHarnessHealthDto, FabushiClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/harness/status", None::<&()>)
            .await
    }

    pub async fn harness_overview(&self) -> Result<FabushiHarnessOverviewDto, FabushiClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/harness/overview", None::<&()>)
            .await
    }

    pub async fn harness_tools(
        &self,
        query: Option<&str>,
        limit: Option<usize>,
    ) -> Result<FabushiHarnessToolCatalogResponse, FabushiClientError> {
        let mut params = Vec::new();
        if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            params.push(("q", q.trim().to_string()));
        }
        if let Some(lim) = limit {
            params.push(("limit", lim.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/harness/tools", &params);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn rpc(&self, req: &FabushiRpcRequest) -> Result<FabushiRpcResponse, FabushiClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/rpc", Some(req))
            .await
    }
}
