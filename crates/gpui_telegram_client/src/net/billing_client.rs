//! Typed async client SDK for Fabushi AI Billing, Multi-Rail Payments, Usage Limits,
//! Budgets, Scoped API Keys, BYOK Providers, and Inference JWKS (`OC-F19`), plus the
//! shared `opencode_core` priority write-lane transport & `WireError` classifier.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gpui_telegram_proto::billing::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, AutoRechargeRule,
    BillingInvoice, BillingPlanId, BillingPortalResponse, BillingSubscriptionInfo, BillingSummary,
    BillingUsageExportRow, BudgetAudienceType, BudgetCoverage, BudgetPer, BudgetPolicy,
    BudgetScope, CheckoutRequest, CheckoutResponse, GoAllowanceWindows, HostedModelDescriptor,
    OrderStatusResponse, PlanCatalogEntry, RedeemCodeRequest, RedeemCodeResponse, ScopedApiKey,
    UsageLimitsInfo, WorkspaceByokProvider,
};
use opencode_core::{PriorityWriteRouter, WireError, WireKind, WriteLane, classify_http_response};
use parking_lot::Mutex;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::oneshot;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use crate::net::integrations_client::{PriorityApiTransport, RoutedRequestSpec};

/// Default maximum concurrent requests dispatched per client.
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 4;
/// Default timeout for Billing / Integrations HTTP calls.
pub const DEFAULT_API_TIMEOUT_SECS: u64 = 30;
/// OpenCode-compatible workspace override header.
pub const HEADER_OPENCODE_ORG_ID: &str = "x-opencode-org-id";

struct DispatcherState {
    in_flight: usize,
    max_concurrent: usize,
    router: PriorityWriteRouter<oneshot::Sender<()>>,
}

/// Bounded-concurrency HTTP request dispatcher backed by [`opencode_core::PriorityWriteRouter`].
///
/// When capacity is saturated, newly enqueued requests wait in `PriorityWriteRouter`;
/// whenever an in-flight slot frees, [`WriteLane::Control`] requests ALWAYS dequeue
/// strictly ahead of [`WriteLane::Session`] requests (FIFO within each lane).
#[derive(Clone)]
pub struct PriorityLaneDispatcher {
    state: Arc<Mutex<DispatcherState>>,
}

impl Default for PriorityLaneDispatcher {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONCURRENT_REQUESTS)
    }
}

impl fmt::Debug for PriorityLaneDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = self.state.lock();
        f.debug_struct("PriorityLaneDispatcher")
            .field("in_flight", &g.in_flight)
            .field("max_concurrent", &g.max_concurrent)
            .field("pending_control", &g.router.control_len())
            .field("pending_session", &g.router.session_len())
            .finish()
    }
}

impl PriorityLaneDispatcher {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(DispatcherState {
                in_flight: 0,
                max_concurrent: max_concurrent.max(1),
                router: PriorityWriteRouter::new(),
            })),
        }
    }

    pub fn max_concurrent(&self) -> usize {
        self.state.lock().max_concurrent
    }

    pub fn in_flight(&self) -> usize {
        self.state.lock().in_flight
    }

    pub fn pending_control(&self) -> usize {
        self.state.lock().router.control_len()
    }

    pub fn pending_session(&self) -> usize {
        self.state.lock().router.session_len()
    }

    /// Acquires an execution slot on `lane`, waiting in `PriorityWriteRouter` if saturated.
    /// Cancellation-safe across drop before or immediately after permit handoff.
    pub(crate) async fn acquire(&self, lane: WriteLane) -> PriorityLanePermit {
        let maybe_rx = {
            let mut guard = self.state.lock();
            if guard.in_flight < guard.max_concurrent && guard.router.is_empty() {
                guard.in_flight += 1;
                None
            } else {
                let (tx, rx) = oneshot::channel();
                guard.router.enqueue(lane, tx);
                Some(rx)
            }
        };
        if let Some(rx) = maybe_rx {
            let mut pending = PendingPermitGuard {
                state: self.state.clone(),
                rx,
                armed: true,
            };
            let _ = (&mut pending.rx).await;
            pending.armed = false;
        }
        PriorityLanePermit {
            state: self.state.clone(),
        }
    }
}

struct PendingPermitGuard {
    state: Arc<Mutex<DispatcherState>>,
    rx: oneshot::Receiver<()>,
    armed: bool,
}

impl Drop for PendingPermitGuard {
    fn drop(&mut self) {
        if self.armed {
            self.rx.close();
            if self.rx.try_recv().is_ok() {
                release_slot(&self.state);
            }
        }
    }
}

pub(crate) struct PriorityLanePermit {
    state: Arc<Mutex<DispatcherState>>,
}

impl Drop for PriorityLanePermit {
    fn drop(&mut self) {
        release_slot(&self.state);
    }
}

fn release_slot(state: &Arc<Mutex<DispatcherState>>) {
    let mut guard = state.lock();
    loop {
        if let Some(next) = guard.router.pop_next() {
            if next.payload.send(()).is_ok() {
                return;
            }
        } else {
            guard.in_flight = guard.in_flight.saturating_sub(1);
            return;
        }
    }
}

/// Wire-classified error returned by [`BillingClient`] and [`crate::net::integrations_client::IntegrationsClient`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{wire}")]
pub struct ApiWireError {
    pub wire: WireError,
    pub api_code: Option<String>,
    pub status: Option<u16>,
}

/// Error alias for [`BillingClient`] operations.
pub type BillingClientError = ApiWireError;

impl ApiWireError {
    pub fn new(wire: WireError, api_code: Option<String>, status: Option<u16>) -> Self {
        Self {
            wire,
            api_code,
            status,
        }
    }
    pub fn kind(&self) -> &WireKind {
        &self.wire.kind
    }
    pub fn api_code(&self) -> Option<&str> {
        self.api_code.as_deref()
    }
    pub fn status(&self) -> Option<u16> {
        self.status
    }
    pub fn message(&self) -> &str {
        &self.wire.message
    }
    pub fn is_code(&self, expected: &str) -> bool {
        self.api_code.as_deref() == Some(expected)
    }
    pub const fn is_transient(&self) -> bool {
        self.wire.transient()
    }
    pub const fn is_intercepted(&self) -> bool {
        self.wire.intercepted()
    }
    pub const fn failed_for_sure(&self) -> bool {
        self.wire.failed_for_sure()
    }
    pub const fn retry_after_ms(&self) -> Option<u64> {
        self.wire.retry_after_ms
    }
}

impl From<ApiWireError> for HttpClientError {
    fn from(err: ApiWireError) -> Self {
        match (err.status, err.api_code.as_deref()) {
            (Some(401), _) => HttpClientError::Unauthorized(err.wire.message),
            (Some(409), _) => HttpClientError::Conflict(err.wire.message),
            (Some(status), _) => HttpClientError::Api {
                status,
                message: err.wire.message,
            },
            (None, Some("proxy_error")) => HttpClientError::Proxy(err.wire.message),
            (None, _) => HttpClientError::Api {
                status: 503,
                message: err.wire.message,
            },
        }
    }
}

pub(crate) fn parse_retry_after_ms(raw: &str, now_ms: i64) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.saturating_mul(1_000));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.timestamp_millis().saturating_sub(now_ms).max(0) as u64);
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(trimmed, "%a, %d %b %Y %H:%M:%S GMT") {
        return Some(
            naive
                .and_utc()
                .timestamp_millis()
                .saturating_sub(now_ms)
                .max(0) as u64,
        );
    }
    None
}

pub(crate) fn extract_server_error_fields(body: &str) -> (Option<String>, Option<String>) {
    let Ok(val) = serde_json::from_str::<Value>(body.trim()) else {
        return (None, None);
    };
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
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
        .or_else(|| val.get("description").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    (code, message)
}

pub(crate) fn map_reqwest_error(err: reqwest::Error) -> ApiWireError {
    if err.is_timeout() {
        ApiWireError::new(
            WireError::new(WireKind::TimedOut, format!("HTTP request timed out: {err}")),
            Some("timeout".to_string()),
            None,
        )
    } else if err.is_connect() {
        ApiWireError::new(
            WireError::new(
                WireKind::Unreachable,
                format!("HTTP endpoint unreachable: {err}"),
            ),
            Some("unreachable".to_string()),
            None,
        )
    } else {
        ApiWireError::new(
            WireError::new(WireKind::Dropped, format!("HTTP transport error: {err}")),
            Some("transport_dropped".to_string()),
            None,
        )
    }
}

pub(crate) fn classify_and_build_error(
    status: u16,
    content_type: Option<&str>,
    body: &str,
    location: Option<&str>,
    retry_after_ms: Option<u64>,
) -> Option<ApiWireError> {
    let mut wire = classify_http_response(status, content_type, body, location)?;
    if let Some(ms) = retry_after_ms {
        wire = wire.with_retry_after(ms);
    }
    let (api_code, parsed_msg) = extract_server_error_fields(body);
    if matches!(wire.kind, WireKind::HttpStatus(_))
        && let Some(msg) = parsed_msg
    {
        wire.message = match &api_code {
            Some(code) => format!("HTTP {status} ({code}): {msg}"),
            None => format!("HTTP {status}: {msg}"),
        };
    }
    Some(ApiWireError::new(wire, api_code, Some(status)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingModelCatalogEntry {
    pub model_id: String,
    pub vendor: String,
    pub display_name: String,
    #[serde(default)]
    pub is_free: bool,
    #[serde(default)]
    pub included_in_go: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_monthly_cap_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_plus_monthly_cap_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_team_monthly_cap_micros: Option<i64>,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    pub cache_read_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_1h_per_million_micros: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillingPlansCatalogResponse {
    #[serde(default)]
    pub plans: Vec<PlanCatalogEntry>,
    #[serde(default)]
    pub models: Vec<BillingModelCatalogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyIapRequest {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_transaction_info: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jws: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyIapResponse {
    pub ok: bool,
    #[serde(default)]
    pub deduplicated: bool,
    pub provider: String,
    pub transaction_id: String,
    pub product_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoice: Option<BillingInvoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaySubscriptionWithCreditRequest {
    pub plan_id: BillingPlanId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayWithCreditResponse {
    pub ok: bool,
    pub subscription: BillingSubscriptionInfo,
    pub credit_balance_micros: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelSubscriptionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immediate: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelSubscriptionResponse {
    pub ok: bool,
    pub subscription: BillingSubscriptionInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraUsageRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraUsageResponse {
    pub ok: bool,
    pub workspace_id: String,
    pub extra_usage_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRechargeResponse {
    pub ok: bool,
    pub workspace_id: String,
    pub auto_recharge: AutoRechargeRule,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoUsageResponse {
    pub usage: GoAllowanceWindows,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageExportJsonResponse {
    pub workspace_id: String,
    pub days: u32,
    #[serde(default)]
    pub rows: Vec<BillingUsageExportRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetsListResponse {
    pub workspace_id: String,
    #[serde(default)]
    pub budgets: Vec<BudgetPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBudgetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub audience_type: BudgetAudienceType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audience_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<BudgetScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per: Option<BudgetPer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<BudgetCoverage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vendors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price_floor_micros: Option<i64>,
    pub monthly_limit_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchBudgetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_type: Option<BudgetAudienceType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_targets: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<BudgetScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per: Option<BudgetPer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<BudgetCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price_floor_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_limit_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteBudgetResponse {
    pub ok: bool,
    pub policy_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeysListResponse {
    pub workspace_id: String,
    #[serde(default)]
    pub api_keys: Vec<ScopedApiKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_kind: Option<ApiKeyAccountKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_level: Option<ApiKeyPermissionLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<ApiKeyResourceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeApiKeyResponse {
    pub ok: bool,
    pub key_id: String,
    pub revoked_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByokProvidersListResponse {
    pub workspace_id: String,
    #[serde(default)]
    pub providers: Vec<WorkspaceByokProvider>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByokCustomCostRequest {
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    pub cache_read_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_1h_per_million_micros: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertByokProviderRequest {
    pub slug: String,
    pub provider_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_secret: Option<String>,
    #[serde(default)]
    pub send_identity: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_cost: Option<ByokCustomCostRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl fmt::Debug for UpsertByokProviderRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertByokProviderRequest")
            .field("slug", &self.slug)
            .field("provider_kind", &self.provider_kind)
            .field("base_url", &self.base_url)
            .field("has_api_key_secret", &self.api_key_secret.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteByokProviderResponse {
    pub ok: bool,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkEcPublicKeyDto {
    pub kty: String,
    pub crv: String,
    pub alg: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub kid: String,
    pub x: String,
    pub y: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocumentDto {
    #[serde(default)]
    pub keys: Vec<JwkEcPublicKeyDto>,
}

/// Typed async client for all Fabushi AI Billing & Inference JWKS endpoints (`OC-F19`).
#[derive(Clone)]
pub struct BillingClient {
    http: HttpClient,
    token: Option<String>,
    workspace_id: Option<String>,
    transport: PriorityApiTransport,
}

impl fmt::Debug for BillingClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BillingClient")
            .field("base_url", &self.http.base_url)
            .field("has_token", &self.token.is_some())
            .field("workspace_id", &self.workspace_id)
            .field("dispatcher", self.transport.dispatcher())
            .finish()
    }
}

impl BillingClient {
    pub fn new(http: HttpClient) -> Self {
        Self {
            http,
            token: None,
            workspace_id: None,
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
    pub fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }
    pub fn dispatcher(&self) -> &PriorityLaneDispatcher {
        self.transport.dispatcher()
    }

    async fn send_json<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        lane: WriteLane,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<R, BillingClientError> {
        let spec = RoutedRequestSpec {
            lane,
            method,
            path,
            token: self.token.as_deref(),
            workspace_id: self.workspace_id.as_deref(),
        };
        self.transport.execute_json(&self.http, spec, body).await
    }

    pub async fn get_plans(&self) -> Result<BillingPlansCatalogResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:plans".into()),
            Method::GET,
            "/api/v1/billing/plans",
            None::<&()>,
        )
        .await
    }

    pub async fn get_summary(&self) -> Result<BillingSummary, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:summary".into()),
            Method::GET,
            "/api/v1/billing/summary",
            None::<&()>,
        )
        .await
    }

    pub async fn checkout_subscription(
        &self,
        req: &CheckoutRequest,
    ) -> Result<CheckoutResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:checkout_subscription".into()),
            Method::POST,
            "/api/v1/billing/checkout/subscription",
            Some(req),
        )
        .await
    }

    pub async fn checkout_credits(
        &self,
        req: &CheckoutRequest,
    ) -> Result<CheckoutResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:checkout_credits".into()),
            Method::POST,
            "/api/v1/billing/checkout/credits",
            Some(req),
        )
        .await
    }

    pub async fn create_billing_portal(&self) -> Result<BillingPortalResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:portal".into()),
            Method::POST,
            "/api/v1/billing/portal",
            None::<&()>,
        )
        .await
    }

    pub async fn pay_subscription_with_credit(
        &self,
        req: &PaySubscriptionWithCreditRequest,
    ) -> Result<PayWithCreditResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:pay_with_credit".into()),
            Method::POST,
            "/api/v1/billing/subscription/pay-with-credit",
            Some(req),
        )
        .await
    }

    pub async fn cancel_subscription(
        &self,
        immediate: Option<bool>,
    ) -> Result<CancelSubscriptionResponse, BillingClientError> {
        let body = CancelSubscriptionRequest { immediate };
        self.send_json(
            WriteLane::Control("billing:cancel_subscription".into()),
            Method::POST,
            "/api/v1/billing/subscription/cancel",
            Some(&body),
        )
        .await
    }

    pub async fn set_extra_usage(
        &self,
        enabled: bool,
    ) -> Result<ExtraUsageResponse, BillingClientError> {
        let body = ExtraUsageRequest { enabled };
        self.send_json(
            WriteLane::Control("billing:extra_usage".into()),
            Method::POST,
            "/api/v1/billing/extra-usage",
            Some(&body),
        )
        .await
    }

    pub async fn update_auto_recharge(
        &self,
        rule: &AutoRechargeRule,
    ) -> Result<AutoRechargeResponse, BillingClientError> {
        self.send_json(
            WriteLane::Control("billing:auto_recharge".into()),
            Method::PUT,
            "/api/v1/billing/auto-recharge",
            Some(rule),
        )
        .await
    }

    pub async fn redeem_code(
        &self,
        req: &RedeemCodeRequest,
    ) -> Result<RedeemCodeResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:redeem".into()),
            Method::POST,
            "/api/v1/billing/redeem",
            Some(req),
        )
        .await
    }

    pub async fn get_usage_limits(&self) -> Result<UsageLimitsInfo, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:usage_limits".into()),
            Method::GET,
            "/api/v1/billing/usage/limits",
            None::<&()>,
        )
        .await
    }

    pub async fn get_experimental_usage_limits(
        &self,
    ) -> Result<UsageLimitsInfo, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:experimental_usage_limits".into()),
            Method::GET,
            "/api/experimental/usage/limits",
            None::<&()>,
        )
        .await
    }

    pub async fn get_go_usage(&self) -> Result<GoUsageResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:go_usage".into()),
            Method::GET,
            "/api/v1/inference/go/v1/usage",
            None::<&()>,
        )
        .await
    }

    pub async fn export_usage_csv(&self, days: u32) -> Result<String, BillingClientError> {
        let path = format!("/api/v1/billing/usage/export?days={days}&format=csv");
        let spec = RoutedRequestSpec {
            lane: WriteLane::Session("billing:usage_export_csv".into()),
            method: Method::GET,
            path: &path,
            token: self.token.as_deref(),
            workspace_id: self.workspace_id.as_deref(),
        };
        let (_status, csv) = self
            .transport
            .execute_text(&self.http, spec, "text/csv", None)
            .await?;
        Ok(csv)
    }

    pub async fn list_budgets(&self) -> Result<BudgetsListResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:budgets_list".into()),
            Method::GET,
            "/api/v1/billing/budgets",
            None::<&()>,
        )
        .await
    }

    pub async fn create_budget(
        &self,
        req: &CreateBudgetRequest,
    ) -> Result<BudgetPolicy, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:budgets_create".into()),
            Method::POST,
            "/api/v1/billing/budgets",
            Some(req),
        )
        .await
    }

    pub async fn patch_budget(
        &self,
        policy_id: &str,
        req: &PatchBudgetRequest,
    ) -> Result<BudgetPolicy, BillingClientError> {
        let path = format!(
            "/api/v1/billing/budgets/{}",
            percent_encode_rfc3986(policy_id)
        );
        self.send_json(
            WriteLane::Session("billing:budgets_patch".into()),
            Method::PATCH,
            &path,
            Some(req),
        )
        .await
    }

    pub async fn delete_budget(
        &self,
        policy_id: &str,
    ) -> Result<DeleteBudgetResponse, BillingClientError> {
        let path = format!(
            "/api/v1/billing/budgets/{}",
            percent_encode_rfc3986(policy_id)
        );
        self.send_json(
            WriteLane::Control(format!("billing:delete_budget:{policy_id}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn list_api_keys(&self) -> Result<ApiKeysListResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:api_keys_list".into()),
            Method::GET,
            "/api/v1/billing/api-keys",
            None::<&()>,
        )
        .await
    }

    pub async fn create_api_key(
        &self,
        req: &CreateApiKeyRequest,
    ) -> Result<ScopedApiKey, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:api_keys_create".into()),
            Method::POST,
            "/api/v1/billing/api-keys",
            Some(req),
        )
        .await
    }

    pub async fn revoke_api_key(
        &self,
        key_id: &str,
    ) -> Result<RevokeApiKeyResponse, BillingClientError> {
        let path = format!(
            "/api/v1/billing/api-keys/{}",
            percent_encode_rfc3986(key_id)
        );
        self.send_json(
            WriteLane::Control(format!("billing:revoke_api_key:{key_id}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn list_byok_providers(
        &self,
    ) -> Result<ByokProvidersListResponse, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:byok_list".into()),
            Method::GET,
            "/api/v1/billing/byok-providers",
            None::<&()>,
        )
        .await
    }

    pub async fn upsert_byok_provider(
        &self,
        req: &UpsertByokProviderRequest,
    ) -> Result<WorkspaceByokProvider, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:byok_upsert".into()),
            Method::POST,
            "/api/v1/billing/byok-providers",
            Some(req),
        )
        .await
    }

    pub async fn delete_byok_provider(
        &self,
        slug: &str,
    ) -> Result<DeleteByokProviderResponse, BillingClientError> {
        let path = format!(
            "/api/v1/billing/byok-providers/{}",
            percent_encode_rfc3986(slug)
        );
        self.send_json(
            WriteLane::Control(format!("billing:delete_byok:{slug}")),
            Method::DELETE,
            &path,
            None::<&()>,
        )
        .await
    }

    pub async fn get_inference_jwks(&self) -> Result<JwksDocumentDto, BillingClientError> {
        self.send_json(
            WriteLane::Session("billing:jwks".into()),
            Method::GET,
            "/api/v1/inference/.well-known/jwks.json",
            None::<&()>,
        )
        .await
    }

    /// Polls live payment settlement status for an order (`GET /api/v1/billing/orders/{order_id}`),
    /// used by the in-app Alipay / WeChat QR payment modal and post-checkout verification.
    pub async fn get_order_status(
        &self,
        order_id: &str,
    ) -> Result<OrderStatusResponse, BillingClientError> {
        let path = format!(
            "/api/v1/billing/orders/{}",
            percent_encode_rfc3986(order_id.trim())
        );
        self.send_json(
            WriteLane::Session(format!("billing:order_status:{order_id}")),
            Method::GET,
            &path,
            None::<&()>,
        )
        .await
    }

    /// Fetches the dynamic OpenAI-compatible hosted inference model catalog (`GET /api/v1/inference/models`),
    /// returning normalized [`HostedModelDescriptor`] entries plus `hosted_gateway_ready` and `plan_tier`.
    pub async fn list_hosted_models(&self) -> Result<HostedModelsResponse, BillingClientError> {
        let raw: RawInferenceModelsResponse = self
            .send_json(
                WriteLane::Session("inference:models".into()),
                Method::GET,
                "/api/v1/inference/models",
                None::<&()>,
            )
            .await?;
        Ok(raw.into_normalized())
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RawInferenceModelEntry {
    #[serde(default, alias = "model_id")]
    id: String,
    #[serde(default, alias = "vendor")]
    owned_by: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    is_free: bool,
    #[serde(default)]
    included_in_go: bool,
    #[serde(default)]
    available: Option<bool>,
    #[serde(default)]
    input_per_million_micros: i64,
    #[serde(default)]
    output_per_million_micros: i64,
    #[serde(default)]
    go_monthly_cap_micros: Option<i64>,
    #[serde(default)]
    context_window: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct RawInferenceModelsResponse {
    #[serde(default)]
    object: String,
    #[serde(default)]
    data: Vec<RawInferenceModelEntry>,
    #[serde(default)]
    hosted_gateway_ready: Option<bool>,
    #[serde(default)]
    plan_tier: Option<BillingPlanId>,
}

impl RawInferenceModelsResponse {
    fn into_normalized(self) -> HostedModelsResponse {
        let mut any_available = false;
        let models: Vec<HostedModelDescriptor> = self
            .data
            .into_iter()
            .filter_map(|row| {
                let model_id = row.id.trim().to_string();
                if model_id.is_empty() {
                    return None;
                }
                let tier = row
                    .tier
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| {
                        if row.is_free {
                            "free".to_string()
                        } else if row.included_in_go {
                            "go".to_string()
                        } else {
                            "frontier".to_string()
                        }
                    });
                let available = row.available.unwrap_or(true);
                if available {
                    any_available = true;
                }
                let vendor = if row.owned_by.trim().is_empty() {
                    "fabushi".to_string()
                } else {
                    row.owned_by.trim().to_string()
                };
                let display_name = row
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| model_id.clone());
                Some(HostedModelDescriptor {
                    model_id,
                    vendor,
                    display_name,
                    tier,
                    is_free: row.is_free,
                    included_in_go: row.included_in_go,
                    available,
                    input_per_million_micros: row.input_per_million_micros,
                    output_per_million_micros: row.output_per_million_micros,
                    go_monthly_cap_micros: row.go_monthly_cap_micros,
                    context_window: row.context_window,
                })
            })
            .collect();
        HostedModelsResponse {
            object: if self.object.is_empty() {
                "list".to_string()
            } else {
                self.object
            },
            hosted_gateway_ready: self.hosted_gateway_ready.unwrap_or(any_available),
            plan_tier: self.plan_tier,
            models,
        }
    }
}

/// Normalized response from `GET /api/v1/inference/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedModelsResponse {
    pub object: String,
    pub models: Vec<HostedModelDescriptor>,
    #[serde(default)]
    pub hosted_gateway_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<BillingPlanId>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::billing::BillingPaymentRail;

    #[test]
    fn raw_inference_models_normalizes_openai_and_canonical_shapes() {
        let openai_json = r#"{
            "object": "list",
            "hosted_gateway_ready": true,
            "plan_tier": "go",
            "data": [
                {
                    "id": "deepseek-v3.2",
                    "object": "model",
                    "owned_by": "deepseek",
                    "display_name": "DeepSeek V3.2",
                    "tier": "go",
                    "is_free": false,
                    "included_in_go": true,
                    "available": true,
                    "input_per_million_micros": 280000,
                    "output_per_million_micros": 1100000,
                    "go_monthly_cap_micros": 15000000,
                    "context_window": 128000
                },
                {
                    "model_id": "fabushi-free-coder",
                    "vendor": "fabushi",
                    "display_name": "Fabushi Free Coder",
                    "is_free": true,
                    "included_in_go": false,
                    "available": false,
                    "input_per_million_micros": 0,
                    "output_per_million_micros": 0
                }
            ]
        }"#;
        let parsed: RawInferenceModelsResponse =
            serde_json::from_str(openai_json).expect("parse inference models");
        let norm = parsed.into_normalized();
        assert_eq!(norm.object, "list");
        assert!(norm.hosted_gateway_ready);
        assert_eq!(norm.plan_tier, Some(BillingPlanId::Go));
        assert_eq!(norm.models.len(), 2);
        assert_eq!(norm.models[0].model_id, "deepseek-v3.2");
        assert_eq!(norm.models[0].vendor, "deepseek");
        assert_eq!(norm.models[0].tier, "go");
        assert!(norm.models[0].available);
        assert_eq!(norm.models[0].context_window, 128_000);
        assert_eq!(norm.models[1].model_id, "fabushi-free-coder");
        assert_eq!(norm.models[1].tier, "free");
        assert!(!norm.models[1].available);
    }

    #[test]
    fn order_status_response_roundtrips_json() {
        let json = r#"{
            "order_id": "ord_qr_001",
            "invoice_id": "inv_001",
            "status": "paid",
            "rail": "alipay",
            "currency": "CNY",
            "total_micros": 68000000,
            "credited_usd_micros": 10000000,
            "plan_id": "go",
            "paid_at_ms": 1733500000000,
            "expires_at_ms": 1733500900000
        }"#;
        let resp: OrderStatusResponse = serde_json::from_str(json).expect("parse order status");
        assert_eq!(resp.order_id, "ord_qr_001");
        assert_eq!(resp.status, "paid");
        assert_eq!(resp.rail, BillingPaymentRail::Alipay);
        assert_eq!(resp.currency, "CNY");
        assert_eq!(resp.credited_usd_micros, Some(10_000_000));
        assert_eq!(resp.plan_id, Some(BillingPlanId::Go));
    }
}
