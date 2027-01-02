//! Typed async client SDK for OpenCode v2–compatible Integrations, 5-Method Connect Flows,
//! Well-Known Discovery, and Multi-Account Credentials (`OC-F19`), plus the shared
//! non-redirecting `opencode_core` priority HTTP transport.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use opencode_core::{WireError, WireKind, WriteLane};
use parking_lot::RwLock;
use reqwest::Method;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, RETRY_AFTER};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::net::billing_client::{
    ApiWireError, DEFAULT_API_TIMEOUT_SECS, HEADER_OPENCODE_ORG_ID, PriorityLaneDispatcher,
    classify_and_build_error, map_reqwest_error, parse_retry_after_ms,
};
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use crate::net::proxy::ClientProxyConfig;

/// Error alias for [`IntegrationsClient`] operations.
pub type IntegrationsClientError = ApiWireError;

fn build_no_redirect_client(
    timeout: Duration,
    proxy: Option<&ClientProxyConfig>,
) -> Result<reqwest::Client, ApiWireError> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    match proxy {
        Some(cfg) if cfg.is_direct() => {
            builder = builder.no_proxy();
        }
        Some(cfg) => match cfg.to_reqwest_proxy() {
            Ok(Some(p)) => builder = builder.no_proxy().proxy(p),
            Ok(None) => builder = builder.no_proxy(),
            Err(_) if cfg.fallback_to_direct => builder = builder.no_proxy(),
            Err(err) => {
                return Err(ApiWireError::new(
                    WireError::new(WireKind::Unreachable, err.to_string()),
                    Some("proxy_error".to_string()),
                    None,
                ));
            }
        },
        None => {}
    }
    if let Some(ca_path) = crate::net::proxy::resolve_custom_ca_cert_path()
        && let Ok(pem_bytes) = std::fs::read(&ca_path)
    {
        if let Ok(certs) = reqwest::Certificate::from_pem_bundle(&pem_bytes) {
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        } else if let Ok(cert) = reqwest::Certificate::from_pem(&pem_bytes) {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder.build().map_err(|e| {
        ApiWireError::new(
            WireError::new(
                WireKind::Unreachable,
                format!("Failed to build HTTP client: {e}"),
            ),
            Some("client_build_error".to_string()),
            None,
        )
    })
}

pub(crate) struct RoutedRequestSpec<'a> {
    pub(crate) lane: WriteLane,
    pub(crate) method: Method,
    pub(crate) path: &'a str,
    pub(crate) token: Option<&'a str>,
    pub(crate) workspace_id: Option<&'a str>,
}

#[derive(Clone)]
pub(crate) struct PriorityApiTransport {
    timeout: Duration,
    dispatcher: PriorityLaneDispatcher,
    cached_client: Arc<RwLock<Option<(Option<ClientProxyConfig>, reqwest::Client)>>>,
}

impl PriorityApiTransport {
    pub(crate) fn new(timeout: Duration, dispatcher: PriorityLaneDispatcher) -> Self {
        Self {
            timeout,
            dispatcher,
            cached_client: Arc::new(RwLock::new(None)),
        }
    }

    pub(crate) fn dispatcher(&self) -> &PriorityLaneDispatcher {
        &self.dispatcher
    }

    pub(crate) fn with_dispatcher(mut self, dispatcher: PriorityLaneDispatcher) -> Self {
        self.dispatcher = dispatcher;
        self
    }

    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        *self.cached_client.write() = None;
        self
    }

    fn resolve_client(
        &self,
        proxy: Option<ClientProxyConfig>,
    ) -> Result<reqwest::Client, ApiWireError> {
        if let Some((cached_proxy, client)) = self.cached_client.read().as_ref()
            && *cached_proxy == proxy
        {
            return Ok(client.clone());
        }
        let built = build_no_redirect_client(self.timeout, proxy.as_ref())?;
        *self.cached_client.write() = Some((proxy, built.clone()));
        Ok(built)
    }

    pub(crate) async fn execute_text(
        &self,
        http: &HttpClient,
        spec: RoutedRequestSpec<'_>,
        accept: &'static str,
        json_body: Option<Value>,
    ) -> Result<(u16, String), ApiWireError> {
        self.execute_text_with_headers(http, spec, accept, json_body, &[])
            .await
    }

    pub(crate) async fn execute_text_with_headers(
        &self,
        http: &HttpClient,
        spec: RoutedRequestSpec<'_>,
        accept: &'static str,
        json_body: Option<Value>,
        extra_headers: &[(&'static str, &'static str)],
    ) -> Result<(u16, String), ApiWireError> {
        if let Err(err) = http.ensure_request_egress_allowed(&spec.method, spec.path).await {
            return Err(ApiWireError::new(
                WireError::new(WireKind::Unreachable, err.to_string()),
                Some("egress_guard_blocked".to_string()),
                None,
            ));
        }
        let client = self.resolve_client(http.proxy())?;
        let url = http.endpoint_url(spec.path);
        let device_id = http.device_id();
        let bearer = spec
            .token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let org_id = spec
            .workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let headers_owned: Vec<(&'static str, &'static str)> = extra_headers.to_vec();
        let dispatcher = self.dispatcher.clone();
        let (lane, method) = (spec.lane, spec.method);

        let outcome = http
            .run_on_tokio(async move {
                let _permit = dispatcher.acquire(lane).await;
                let mut req = client
                    .request(method, &url)
                    .header("X-Device-Id", device_id)
                    .header(ACCEPT, accept);
                if let Some(ref t) = bearer {
                    req = req.bearer_auth(t);
                }
                if let Some(ref org) = org_id {
                    req = req.header(HEADER_OPENCODE_ORG_ID, org);
                }
                for (hk, hv) in &headers_owned {
                    req = req.header(*hk, *hv);
                }
                if let Some(ref val) = json_body {
                    req = req.json(val);
                }
                let resp = match req.send().await {
                    Ok(r) => r,
                    Err(e) => return Ok(Err(map_reqwest_error(e))),
                };
                let status = resp.status().as_u16();
                let content_type = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let location = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let now_ms = chrono::Utc::now().timestamp_millis();
                let retry_after_ms = resp
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|r| parse_retry_after_ms(r, now_ms));
                let body = match resp.text().await {
                    Ok(t) => t,
                    Err(e) => return Ok(Err(map_reqwest_error(e))),
                };
                if let Some(err) = classify_and_build_error(
                    status,
                    content_type.as_deref(),
                    &body,
                    location.as_deref(),
                    retry_after_ms,
                ) {
                    return Ok(Err(err));
                }
                Ok(Ok((status, body)))
            })
            .await;

        match outcome {
            Ok(inner) => inner,
            Err(HttpClientError::Proxy(msg)) => Err(ApiWireError::new(
                WireError::new(WireKind::Unreachable, msg),
                Some("proxy_error".to_string()),
                None,
            )),
            Err(other) => Err(ApiWireError::new(
                WireError::new(WireKind::Dropped, other.to_string()),
                Some("runtime_error".to_string()),
                None,
            )),
        }
    }

    pub(crate) async fn execute_json<
        B: Serialize + ?Sized,
        R: DeserializeOwned + Send + 'static,
    >(
        &self,
        http: &HttpClient,
        spec: RoutedRequestSpec<'_>,
        body: Option<&B>,
    ) -> Result<R, ApiWireError> {
        self.execute_json_with_headers(http, spec, body, &[]).await
    }

    pub(crate) async fn execute_json_with_headers<
        B: Serialize + ?Sized,
        R: DeserializeOwned + Send + 'static,
    >(
        &self,
        http: &HttpClient,
        spec: RoutedRequestSpec<'_>,
        body: Option<&B>,
        extra_headers: &[(&'static str, &'static str)],
    ) -> Result<R, ApiWireError> {
        let json_body = match body {
            Some(b) => Some(serde_json::to_value(b).map_err(|e| {
                ApiWireError::new(
                    WireError::new(
                        WireKind::PartialOutput,
                        format!("Failed to serialize request JSON: {e}"),
                    ),
                    Some("serialization_error".to_string()),
                    None,
                )
            })?),
            None => None,
        };
        let (status, text) = self
            .execute_text_with_headers(http, spec, "application/json", json_body, extra_headers)
            .await?;
        serde_json::from_str(&text).map_err(|e| {
            ApiWireError::new(
                WireError::new(
                    WireKind::PartialOutput,
                    format!("Failed to decode JSON response: {e}"),
                ),
                Some("deserialization_error".to_string()),
                Some(status),
            )
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IntegrationConnectMethodKind {
    #[serde(rename = "oauth")]
    OAuth,
    #[serde(rename = "key")]
    Key,
    #[serde(rename = "external")]
    External,
    #[serde(rename = "command")]
    Command,
    #[serde(rename = "env")]
    Env,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationOAuthMode {
    Auto,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationConnectionKind {
    Credential,
    Env,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationFormFieldType {
    Text,
    Secret,
    Select,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationFormOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IntegrationFormPredicate {
    Equals {
        field: String,
        value: Value,
    },
    NotEquals {
        field: String,
        value: Value,
    },
    In {
        field: String,
        values: Vec<Value>,
    },
    Present {
        field: String,
    },
    All {
        predicates: Vec<IntegrationFormPredicate>,
    },
    Any {
        predicates: Vec<IntegrationFormPredicate>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationFormField {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub field_type: IntegrationFormFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<IntegrationFormOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<IntegrationFormPredicate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationConnectMethod {
    pub id: String,
    pub kind: IntegrationConnectMethodKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<IntegrationOAuthMode>,
    #[serde(default)]
    pub paste: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<IntegrationFormField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationConnectionDto {
    pub kind: IntegrationConnectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub needs_auth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationViewDto {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub popular: bool,
    #[serde(default)]
    pub methods: Vec<IntegrationConnectMethod>,
    #[serde(default)]
    pub connections: Vec<IntegrationConnectionDto>,
    #[serde(default)]
    pub connected_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_config: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListIntegrationsResponse {
    #[serde(default)]
    pub integrations: Vec<IntegrationViewDto>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterWellKnownRequest {
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_fallback: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisterWellKnownResponse {
    #[serde(flatten)]
    pub integration: IntegrationViewDto,
    pub origin: String,
    #[serde(default)]
    pub fetched_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptTimeDto {
    pub created: i64,
    pub expires: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStateDto {
    Pending,
    Complete,
    Failed,
    Expired,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectKeyRequest {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
}

impl fmt::Debug for ConnectKeyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectKeyRequest")
            .field("key", &"[REDACTED]")
            .field("method_id", &self.method_id)
            .field("label", &self.label)
            .field("activate", &self.activate)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConnectExternalRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StartOAuthRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_loopback: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartOAuthResponse {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub mode: IntegrationOAuthMode,
    #[serde(default)]
    pub authorize_url: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub paste_supported: bool,
    #[serde(default)]
    pub paste: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpop_thumbprint: Option<String>,
    pub time: AttemptTimeDto,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteOAuthRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OAuthAttemptStatusResponse {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub status: AttemptStateDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialSummaryDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpop_thumbprint: Option<String>,
    pub time: AttemptTimeDto,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StartCommandRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAttemptStatusResponse {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub status: AttemptStateDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    pub time: AttemptTimeDto,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CredentialValueDto {
    #[serde(rename = "oauth")]
    OAuth {
        access_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dpop_key_pkcs8_b64: Option<String>,
    },
    Key {
        api_key: String,
    },
    External {
        method_id: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        settings: BTreeMap<String, Value>,
    },
}

impl fmt::Debug for CredentialValueDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OAuth {
                expires_at_ms,
                client_id,
                email,
                account_id,
                dpop_key_pkcs8_b64,
                ..
            } => f
                .debug_struct("CredentialValueDto::OAuth")
                .field("access_token", &"[REDACTED]")
                .field("refresh_token", &"[REDACTED]")
                .field("expires_at_ms", expires_at_ms)
                .field("client_id", client_id)
                .field("email", email)
                .field("account_id", account_id)
                .field("has_dpop_key", &dpop_key_pkcs8_b64.is_some())
                .finish(),
            Self::Key { .. } => f
                .debug_struct("CredentialValueDto::Key")
                .field("api_key", &"[REDACTED]")
                .finish(),
            Self::External {
                method_id,
                settings,
            } => f
                .debug_struct("CredentialValueDto::External")
                .field("method_id", method_id)
                .field("settings", settings)
                .finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialSummaryDto {
    pub id: String,
    pub credential_id: String,
    pub integration_id: String,
    pub label: String,
    pub value_kind: String,
    pub method_id: String,
    pub active: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub has_refresh_token: bool,
    #[serde(default)]
    pub has_dpop_key: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListCredentialsResponse {
    #[serde(default)]
    pub credentials: Vec<CredentialSummaryDto>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateCredentialRequest {
    pub integration_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method_id: Option<String>,
    pub value: CredentialValueDto,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PatchCredentialRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<CredentialValueDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeReportDto {
    pub integration_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub attempted: bool,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCredentialResponse {
    pub ok: bool,
    pub deleted_credential_id: String,
    pub integration_id: String,
    pub was_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_active_credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke: Option<RevokeReportDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedCredentialRecordDto {
    pub credential_id: String,
    pub integration_id: String,
    pub label: String,
    pub method_id: String,
    #[serde(default)]
    pub active: bool,
    pub value: CredentialValueDto,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialsExportPayloadDto {
    pub version: u32,
    pub exported_at_ms: i64,
    #[serde(default)]
    pub credentials: Vec<ExportedCredentialRecordDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportCredentialsResponse {
    pub ok: bool,
    pub format: String,
    pub imported_count: usize,
    pub skipped_count: usize,
    #[serde(default)]
    pub imported_ids: Vec<String>,
    #[serde(default)]
    pub skipped_ids: Vec<String>,
    #[serde(default)]
    pub credentials: Vec<CredentialSummaryDto>,
}

/// Explicit opt-in header sent ONLY when the user enabled `allow_cloud_oauth_sync` in Settings.
pub const HEADER_ALLOW_CLOUD_OAUTH_SYNC: &str = "X-Fabushi-Allow-Cloud-OAuth-Sync";

/// Typed async client for all 20 OC-M3 Integrations & Credentials endpoints (`OC-F19`).
#[derive(Clone)]
pub struct IntegrationsClient {
    http: HttpClient,
    token: Option<String>,
    use_v2_aliases: bool,
    allow_cloud_oauth_sync: bool,
    transport: PriorityApiTransport,
}

impl fmt::Debug for IntegrationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntegrationsClient")
            .field("base_url", &self.http.base_url)
            .field("has_token", &self.token.is_some())
            .field("use_v2_aliases", &self.use_v2_aliases)
            .field("allow_cloud_oauth_sync", &self.allow_cloud_oauth_sync)
            .field("dispatcher", self.transport.dispatcher())
            .finish()
    }
}

impl IntegrationsClient {
    pub fn new(http: HttpClient) -> Self {
        Self {
            http,
            token: None,
            use_v2_aliases: false,
            allow_cloud_oauth_sync: false,
            transport: PriorityApiTransport::new(
                Duration::from_secs(DEFAULT_API_TIMEOUT_SECS),
                PriorityLaneDispatcher::default(),
            ),
        }
    }

    pub fn from_url(base_url: impl Into<String>, token: Option<String>) -> Self {
        let mut client = Self::new(HttpClient::new(base_url.into()));
        client.token = token;
        client
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }
    pub fn with_cloud_oauth_sync(mut self, allow: bool) -> Self {
        self.allow_cloud_oauth_sync = allow;
        self
    }
    pub fn with_dispatcher(mut self, dispatcher: PriorityLaneDispatcher) -> Self {
        self.transport = self.transport.with_dispatcher(dispatcher);
        self
    }
    pub fn with_max_concurrent_requests(self, max_concurrent: usize) -> Self {
        self.with_dispatcher(PriorityLaneDispatcher::new(max_concurrent))
    }
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.transport = self.transport.with_timeout(timeout);
        self
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }
    pub fn use_v2_aliases(&self) -> bool {
        self.use_v2_aliases
    }
    pub fn allow_cloud_oauth_sync(&self) -> bool {
        self.allow_cloud_oauth_sync
    }
    pub fn dispatcher(&self) -> &PriorityLaneDispatcher {
        self.transport.dispatcher()
    }

    fn integrations_prefix(&self) -> &'static str {
        if self.use_v2_aliases {
            "/api/integration"
        } else {
            "/api/v1/integrations"
        }
    }

    fn wellknown_path(&self) -> &'static str {
        if self.use_v2_aliases {
            "/api/experimental/integration/wellknown"
        } else {
            "/api/v1/integrations/wellknown"
        }
    }

    fn credentials_prefix(&self) -> &'static str {
        if self.use_v2_aliases {
            "/api/credential"
        } else {
            "/api/v1/credentials"
        }
    }

    async fn send_json<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        lane: WriteLane,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<R, IntegrationsClientError> {
        self.send_json_with_headers(lane, method, path, body, &[])
            .await
    }

    async fn send_json_with_headers<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        lane: WriteLane,
        method: Method,
        path: &str,
        body: Option<&B>,
        extra_headers: &[(&'static str, &'static str)],
    ) -> Result<R, IntegrationsClientError> {
        let spec = RoutedRequestSpec {
            lane,
            method,
            path,
            token: self.token.as_deref(),
            workspace_id: None,
        };
        self.transport
            .execute_json_with_headers(&self.http, spec, body, extra_headers)
            .await
    }

    pub async fn list_integrations(
        &self,
    ) -> Result<ListIntegrationsResponse, IntegrationsClientError> {
        self.send_json(
            WriteLane::Session("integrations:list".into()),
            Method::GET,
            self.integrations_prefix(),
            None::<&()>,
        )
        .await
    }

    pub async fn get_integration(
        &self,
        id: &str,
    ) -> Result<IntegrationViewDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}",
            self.integrations_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:get:{id}")),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn connect_key(
        &self,
        id: &str,
        req: &ConnectKeyRequest,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/key",
            self.integrations_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:connect_key:{id}")),
            Method::POST,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn connect_external(
        &self,
        id: &str,
        req: &ConnectExternalRequest,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/external",
            self.integrations_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:connect_external:{id}")),
            Method::POST,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn start_oauth(
        &self,
        id: &str,
        req: &StartOAuthRequest,
    ) -> Result<StartOAuthResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/oauth",
            self.integrations_prefix(),
            percent_encode_rfc3986(id)
        );
        let extra_headers: &[(&'static str, &'static str)] = if self.allow_cloud_oauth_sync {
            &[(HEADER_ALLOW_CLOUD_OAUTH_SYNC, "1")]
        } else {
            &[]
        };
        self.send_json_with_headers(
            WriteLane::Session(format!("integrations:start_oauth:{id}")),
            Method::POST,
            &path,
            Some(req),
            extra_headers,
        )
        .await
    }

    pub async fn poll_oauth(
        &self,
        id: &str,
        attempt_id: &str,
    ) -> Result<OAuthAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/oauth/{}",
            self.integrations_prefix(),
            percent_encode_rfc3986(id),
            percent_encode_rfc3986(attempt_id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:poll_oauth:{attempt_id}")),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn complete_oauth(
        &self,
        id: &str,
        attempt_id: &str,
        req: &CompleteOAuthRequest,
    ) -> Result<OAuthAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/oauth/{}/complete",
            self.integrations_prefix(),
            percent_encode_rfc3986(id),
            percent_encode_rfc3986(attempt_id)
        );
        self.send_json(
            WriteLane::Control(format!("integrations:complete_oauth:{attempt_id}")),
            Method::POST,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn cancel_oauth(
        &self,
        id: &str,
        attempt_id: &str,
    ) -> Result<OAuthAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/oauth/{}",
            self.integrations_prefix(),
            percent_encode_rfc3986(id),
            percent_encode_rfc3986(attempt_id)
        );
        self.send_json(
            WriteLane::Control(format!("integrations:cancel_oauth:{attempt_id}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn start_command(
        &self,
        id: &str,
        req: &StartCommandRequest,
    ) -> Result<CommandAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/command",
            self.integrations_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:start_command:{id}")),
            Method::POST,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn poll_command(
        &self,
        id: &str,
        attempt_id: &str,
    ) -> Result<CommandAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/command/{}",
            self.integrations_prefix(),
            percent_encode_rfc3986(id),
            percent_encode_rfc3986(attempt_id)
        );
        self.send_json(
            WriteLane::Session(format!("integrations:poll_command:{attempt_id}")),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn cancel_command(
        &self,
        id: &str,
        attempt_id: &str,
    ) -> Result<CommandAttemptStatusResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}/connect/command/{}",
            self.integrations_prefix(),
            percent_encode_rfc3986(id),
            percent_encode_rfc3986(attempt_id)
        );
        self.send_json(
            WriteLane::Control(format!("integrations:cancel_command:{attempt_id}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn register_wellknown(
        &self,
        origin: &str,
    ) -> Result<RegisterWellKnownResponse, IntegrationsClientError> {
        self.register_wellknown_with_options(origin, None).await
    }

    pub async fn register_wellknown_with_options(
        &self,
        origin: &str,
        offline_fallback: Option<bool>,
    ) -> Result<RegisterWellKnownResponse, IntegrationsClientError> {
        let body = RegisterWellKnownRequest {
            origin: origin.to_string(),
            offline_fallback,
        };
        self.send_json(
            WriteLane::Session("integrations:wellknown".into()),
            Method::POST,
            self.wellknown_path(),
            Some(&body),
        )
        .await
    }

    pub async fn list_credentials(
        &self,
        integration_id: Option<&str>,
    ) -> Result<ListCredentialsResponse, IntegrationsClientError> {
        let path = match integration_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(int_id) => format!(
                "{}?integration_id={}",
                self.credentials_prefix(),
                percent_encode_rfc3986(int_id)
            ),
            None => self.credentials_prefix().to_string(),
        };
        self.send_json(
            WriteLane::Session("credentials:list".into()),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn get_credential(
        &self,
        id: &str,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}",
            self.credentials_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("credentials:get:{id}")),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn create_credential(
        &self,
        req: &CreateCredentialRequest,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        self.send_json(
            WriteLane::Session("credentials:create".into()),
            Method::POST,
            self.credentials_prefix(),
            Some(req),
        )
        .await
    }

    pub async fn patch_credential(
        &self,
        id: &str,
        req: &PatchCredentialRequest,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}",
            self.credentials_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Session(format!("credentials:patch:{id}")),
            Method::PATCH,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn delete_credential(
        &self,
        id: &str,
    ) -> Result<DeleteCredentialResponse, IntegrationsClientError> {
        let path = format!(
            "{}/{}",
            self.credentials_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Control(format!("credentials:delete:{id}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn activate_credential(
        &self,
        id: &str,
    ) -> Result<CredentialSummaryDto, IntegrationsClientError> {
        let path = format!(
            "{}/{}/activate",
            self.credentials_prefix(),
            percent_encode_rfc3986(id)
        );
        self.send_json(
            WriteLane::Control(format!("credentials:activate:{id}")),
            Method::POST,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn export_credentials(
        &self,
    ) -> Result<CredentialsExportPayloadDto, IntegrationsClientError> {
        let path = format!("{}/export", self.credentials_prefix());
        self.send_json(
            WriteLane::Session("credentials:export".into()),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn import_credentials(
        &self,
        payload: &Value,
    ) -> Result<ImportCredentialsResponse, IntegrationsClientError> {
        let path = format!("{}/import", self.credentials_prefix());
        self.send_json(
            WriteLane::Session("credentials:import".into()),
            Method::POST,
            &path,
            Some(payload),
        )
        .await
    }
}
