#![forbid(unsafe_code)]

//! `fabushi.host.v1` JSON-RPC bridge request/response/event codecs and capability helpers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::HOST_PROTOCOL_V1;
use crate::ui::UiSchema;

/// Host event emitted when a payment invoice/sheet closes.
pub const EVENT_HOST_INVOICE_CLOSED: &str = "host.invoiceClosed";
/// Host event emitted when an app's granted OAuth/identity scopes change.
pub const EVENT_HOST_AUTH_SCOPE_CHANGED: &str = "host.authScopeChanged";

/// Canonical JSON-RPC error codes locked in `fabushi.host.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostErrorCode {
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    InternalError,
    PermissionDenied,
    ApprovalRequired,
    CapabilityUnsupported,
    NetworkBlocked,
    QuotaExceeded,
    AppQuarantined,
    IntegrityFailed,
    Timeout,
    OfflineUnavailable,
    AuthCancelled,
    ScopeDenied,
    PaymentCancelled,
    PaymentFailed,
    ComplianceBlocked,
}

impl HostErrorCode {
    pub fn code(self) -> i32 {
        match self {
            Self::InvalidRequest => -32600,
            Self::MethodNotFound => -32601,
            Self::InvalidParams => -32602,
            Self::InternalError => -32603,
            Self::PermissionDenied => -32001,
            Self::ApprovalRequired => -32002,
            Self::CapabilityUnsupported => -32003,
            Self::NetworkBlocked => -32004,
            Self::QuotaExceeded => -32005,
            Self::AppQuarantined => -32006,
            Self::IntegrityFailed => -32007,
            Self::Timeout => -32008,
            Self::OfflineUnavailable => -32009,
            Self::AuthCancelled => -32010,
            Self::ScopeDenied => -32011,
            Self::PaymentCancelled => -32012,
            Self::PaymentFailed => -32013,
            Self::ComplianceBlocked => -32014,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::MethodNotFound => "METHOD_NOT_FOUND",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::InternalError => "INTERNAL_ERROR",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::CapabilityUnsupported => "CAPABILITY_UNSUPPORTED",
            Self::NetworkBlocked => "NETWORK_BLOCKED",
            Self::QuotaExceeded => "QUOTA_EXCEEDED",
            Self::AppQuarantined => "APP_QUARANTINED",
            Self::IntegrityFailed => "INTEGRITY_FAILED",
            Self::Timeout => "TIMEOUT",
            Self::OfflineUnavailable => "OFFLINE_UNAVAILABLE",
            Self::AuthCancelled => "AUTH_CANCELLED",
            Self::ScopeDenied => "SCOPE_DENIED",
            Self::PaymentCancelled => "PAYMENT_CANCELLED",
            Self::PaymentFailed => "PAYMENT_FAILED",
            Self::ComplianceBlocked => "COMPLIANCE_BLOCKED",
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            -32600 => Some(Self::InvalidRequest),
            -32601 => Some(Self::MethodNotFound),
            -32602 => Some(Self::InvalidParams),
            -32603 => Some(Self::InternalError),
            -32001 => Some(Self::PermissionDenied),
            -32002 => Some(Self::ApprovalRequired),
            -32003 => Some(Self::CapabilityUnsupported),
            -32004 => Some(Self::NetworkBlocked),
            -32005 => Some(Self::QuotaExceeded),
            -32006 => Some(Self::AppQuarantined),
            -32007 => Some(Self::IntegrityFailed),
            -32008 => Some(Self::Timeout),
            -32009 => Some(Self::OfflineUnavailable),
            -32010 => Some(Self::AuthCancelled),
            -32011 => Some(Self::ScopeDenied),
            -32012 => Some(Self::PaymentCancelled),
            -32013 => Some(Self::PaymentFailed),
            -32014 => Some(Self::ComplianceBlocked),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeRequest {
    pub protocol: String,
    pub id: String,
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeError {
    pub code: i32,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl HostBridgeError {
    pub fn new(code: HostErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.code(),
            kind: code.kind().to_string(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeResponse {
    pub protocol: String,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<HostBridgeError>,
}

impl HostBridgeResponse {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            protocol: HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, error: HostBridgeError) -> Self {
        Self {
            protocol: HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error),
        }
    }

    pub fn into_result(self) -> Result<Value, HostBridgeError> {
        if self.ok {
            Ok(self.result.unwrap_or(Value::Null))
        } else {
            Err(self.error.unwrap_or_else(|| {
                HostBridgeError::new(HostErrorCode::InternalError, "unspecified host error")
            }))
        }
    }
}

/// Canonical event emitted by the host when headless WASM execution mutates shared app storage.
pub const HOST_EVENT_STATE_INVALIDATED: &str = "host.stateInvalidated";

/// Payload delivered with [`HOST_EVENT_STATE_INVALIDATED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StateInvalidatedPayload {
    pub app_id: String,
    #[serde(default)]
    pub mutated_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEvent {
    pub protocol: String,
    pub event: String,
    #[serde(default)]
    pub payload: Value,
}

impl HostEvent {
    pub fn new(event: impl Into<String>, payload: Value) -> Self {
        Self {
            protocol: HOST_PROTOCOL_V1.to_string(),
            event: event.into(),
            payload,
        }
    }

    pub fn state_invalidated(payload: StateInvalidatedPayload) -> Self {
        Self::new(
            HOST_EVENT_STATE_INVALIDATED,
            serde_json::to_value(payload).unwrap_or_else(|_| json!({})),
        )
    }
}

/// Snapshot returned by `host.getCapabilities` for automatic graceful degradation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostCapabilitiesSnapshot {
    #[serde(default)]
    pub protocol: String,
    pub platform: String,
    pub host_api_version: String,
    #[serde(default, alias = "offline")]
    pub offline_mode: bool,
    #[serde(default, alias = "granted")]
    pub granted_capabilities: Vec<String>,
    #[serde(default, alias = "unsupported")]
    pub unsupported_capabilities: Vec<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub ai_tools_enabled: bool,
    #[serde(default)]
    pub takeover_active: bool,
}

impl HostCapabilitiesSnapshot {
    pub fn supports(&self, capability: &str) -> bool {
        self.granted_capabilities.iter().any(|c| c == capability)
    }

    pub fn prefers_offline_storage(&self) -> bool {
        self.offline_mode || !self.supports("net.fetch")
    }
}

/// Ergonomic typed builder for canonical `fabushi.host.v1` JSON-RPC requests.
#[derive(Debug, Clone)]
pub struct HostRpcBuilder {
    app_id: String,
    next_id: u64,
}

impl HostRpcBuilder {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> HostBridgeRequest {
        let id = format!("rpc-{}", self.next_id);
        self.next_id += 1;
        HostBridgeRequest {
            protocol: HOST_PROTOCOL_V1.to_string(),
            id,
            app_id: self.app_id.clone(),
            method: method.to_string(),
            params,
        }
    }

    pub fn get_capabilities(&mut self) -> HostBridgeRequest {
        self.request("host.getCapabilities", json!({}))
    }

    pub fn get_context(&mut self) -> HostBridgeRequest {
        self.request("host.getContext", json!({}))
    }

    pub fn storage_local_get(&mut self, keys: &[&str]) -> HostBridgeRequest {
        self.request("storage.local.get", json!({ "keys": keys }))
    }

    pub fn storage_local_set(&mut self, items: BTreeMap<String, String>) -> HostBridgeRequest {
        self.request("storage.local.set", json!({ "items": items }))
    }

    pub fn storage_sync_get(&mut self, keys: &[&str]) -> HostBridgeRequest {
        self.request("storage.sync.get", json!({ "keys": keys }))
    }

    pub fn storage_sync_set(&mut self, items: BTreeMap<String, String>) -> HostBridgeRequest {
        self.request("storage.sync.set", json!({ "items": items }))
    }

    pub fn vault_get(&mut self, key: &str) -> HostBridgeRequest {
        self.request("vault.get", json!({ "key": key }))
    }

    pub fn vault_set(&mut self, key: &str, value: &str) -> HostBridgeRequest {
        self.request("vault.set", json!({ "key": key, "value": value }))
    }

    pub fn net_fetch(
        &mut self,
        url: &str,
        method: &str,
        headers: Option<BTreeMap<String, String>>,
        body: Option<Value>,
        timeout_ms: Option<u64>,
    ) -> HostBridgeRequest {
        self.request(
            "net.fetch",
            json!({
                "url": url,
                "method": method,
                "headers": headers,
                "body": body,
                "timeoutMs": timeout_ms,
            }),
        )
    }

    pub fn ui_toast(&mut self, message: &str, level: Option<&str>) -> HostBridgeRequest {
        self.request(
            "ui.toast",
            json!({ "message": message, "level": level.unwrap_or("info") }),
        )
    }

    pub fn ui_haptics(&mut self, style: &str) -> HostBridgeRequest {
        self.request("ui.haptics", json!({ "style": style }))
    }

    pub fn chat_send_card(
        &mut self,
        chat_id: Option<i64>,
        ui_schema: &UiSchema,
        text: Option<&str>,
    ) -> HostBridgeRequest {
        self.request(
            "chat.sendCard",
            json!({
                "chatId": chat_id,
                "uiSchema": ui_schema,
                "text": text,
            }),
        )
    }

    pub fn chat_send_data(&mut self, data: &str) -> HostBridgeRequest {
        self.request("chat.sendData", json!({ "data": data }))
    }

    pub fn ai_register_tools(&mut self, tools: Value) -> HostBridgeRequest {
        self.request("ai.registerTools", json!({ "tools": tools }))
    }

    pub fn ai_emit_state(&mut self, state: Value) -> HostBridgeRequest {
        self.request("ai.emitState", json!({ "state": state }))
    }

    pub fn workflow_trigger(&mut self, workflow_id: &str, inputs: Value) -> HostBridgeRequest {
        self.request(
            "workflow.trigger",
            json!({ "workflowId": workflow_id, "inputs": inputs }),
        )
    }

    pub fn auth_get_init_data(&mut self) -> HostBridgeRequest {
        self.request("auth.getInitData", json!({}))
    }

    pub fn auth_login(&mut self, params: &AuthLoginParams) -> HostBridgeRequest {
        let mut map = Map::new();
        if let Some(ref challenge) = params.code_challenge {
            map.insert("codeChallenge".to_string(), json!(challenge));
            let method = params.code_challenge_method.as_deref().unwrap_or("S256");
            map.insert("codeChallengeMethod".to_string(), json!(method));
        } else if let Some(ref method) = params.code_challenge_method {
            map.insert("codeChallengeMethod".to_string(), json!(method));
        }
        if let Some(ref state) = params.state {
            map.insert("state".to_string(), json!(state));
        }
        self.request("auth.login", Value::Object(map))
    }

    pub fn auth_request_scope(
        &mut self,
        scopes: &[&str],
        reason: Option<&str>,
    ) -> HostBridgeRequest {
        let mut map = Map::new();
        map.insert("scopes".to_string(), json!(scopes));
        if let Some(r) = reason {
            map.insert("reason".to_string(), json!(r));
        }
        self.request("auth.requestScope", Value::Object(map))
    }

    pub fn auth_get_scopes(&mut self) -> HostBridgeRequest {
        self.request("auth.getScopes", json!({}))
    }

    pub fn payments_request_payment(
        &mut self,
        pay_token: &str,
        preferred_rail: Option<MiniAppPaymentRail>,
    ) -> HostBridgeRequest {
        let mut map = Map::new();
        map.insert("payToken".to_string(), json!(pay_token));
        if let Some(rail) = preferred_rail {
            map.insert("preferredRail".to_string(), json!(rail.as_str()));
        }
        self.request("payments.requestPayment", Value::Object(map))
    }

    pub fn payments_get_order_status(&mut self, order_id: &str) -> HostBridgeRequest {
        self.request("payments.getOrderStatus", json!({ "orderId": order_id }))
    }

    pub fn payments_request_subscription(
        &mut self,
        pay_token: &str,
        preferred_rail: Option<MiniAppPaymentRail>,
    ) -> HostBridgeRequest {
        let mut map = Map::new();
        map.insert("payToken".to_string(), json!(pay_token));
        if let Some(rail) = preferred_rail {
            map.insert("preferredRail".to_string(), json!(rail.as_str()));
        }
        self.request("payments.requestSubscription", Value::Object(map))
    }

    pub fn payments_get_entitlement(&mut self, device_id: Option<&str>) -> HostBridgeRequest {
        let mut map = Map::new();
        if let Some(dev) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
            map.insert("deviceId".to_string(), json!(dev));
        }
        self.request("payments.getEntitlement", Value::Object(map))
    }
}

/// Canonical MiniApp identity consent scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppAuthScope {
    Openid,
    Profile,
    Email,
    Phone,
    WriteToPm,
}

impl MiniAppAuthScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openid => "openid",
            Self::Profile => "profile",
            Self::Email => "email",
            Self::Phone => "phone",
            Self::WriteToPm => "write_to_pm",
        }
    }
}

/// Supported dual-rail payment providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MiniAppPaymentRail {
    Stars,
    Alipay,
    Wechat,
    Stripe,
}

impl MiniAppPaymentRail {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stars => "stars",
            Self::Alipay => "alipay",
            Self::Wechat => "wechat",
            Self::Stripe => "stripe",
        }
    }
}

/// Goods classification used for App Store / Google Play compliance routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MiniAppGoodsType {
    Digital,
    Physical,
    Service,
}

impl MiniAppGoodsType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Digital => "digital",
            Self::Physical => "physical",
            Self::Service => "service",
        }
    }
}

/// Canonical order lifecycle state for MiniApp checkout orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppOrderStatus {
    Created,
    PendingPay,
    PreCheckout,
    Paid,
    Refunding,
    Refunded,
    PartiallyRefunded,
    Closed,
    Expired,
}

impl MiniAppOrderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::PendingPay => "pending_pay",
            Self::PreCheckout => "pre_checkout",
            Self::Paid => "paid",
            Self::Refunding => "refunding",
            Self::Refunded => "refunded",
            Self::PartiallyRefunded => "partially_refunded",
            Self::Closed => "closed",
            Self::Expired => "expired",
        }
    }
}

/// Parameters for `auth.login` supporting optional PKCE (`S256`) and CSRF `state`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthLoginParams {
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "code_challenge")]
    pub code_challenge: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "code_challenge_method"
    )]
    pub code_challenge_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Result returned by `auth.getInitData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthInitDataResult {
    #[serde(alias = "init_data")]
    pub init_data: String,
    #[serde(alias = "id_token")]
    pub id_token: String,
    #[serde(alias = "open_id", alias = "openid")]
    pub open_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "union_id",
        alias = "unionid"
    )]
    pub union_id: Option<String>,
    #[serde(alias = "app_id")]
    pub app_id: String,
    #[serde(alias = "auth_date")]
    pub auth_date: i64,
    #[serde(alias = "expires_at")]
    pub expires_at: i64,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// Result returned by `auth.login` containing a single-use authorization code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthLoginResult {
    pub code: String,
    #[serde(alias = "expires_in")]
    pub expires_in: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(alias = "app_id")]
    pub app_id: String,
}

/// Parameters for `auth.requestScope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthRequestScopeParams {
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result returned by `auth.requestScope` and `auth.getScopes`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthScopesResult {
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "app_id")]
    pub app_id: Option<String>,
    #[serde(default, alias = "granted_scopes", alias = "scopes")]
    pub granted_scopes: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "denied_scopes"
    )]
    pub denied_scopes: Vec<String>,
}

/// Parameters for `payments.requestPayment` and `payments.requestSubscription`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPaymentParams {
    #[serde(alias = "pay_token")]
    pub pay_token: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "preferred_rail"
    )]
    pub preferred_rail: Option<MiniAppPaymentRail>,
}

/// Result returned by `payments.requestPayment` and `payments.requestSubscription`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentOrderResult {
    #[serde(alias = "order_id")]
    pub order_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail: Option<String>,
    pub currency: String,
    #[serde(alias = "amount_minor")]
    pub amount_minor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "paid_at_ms")]
    pub paid_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "receipt_id")]
    pub receipt_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "checkout_url"
    )]
    pub checkout_url: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "qr_code_url"
    )]
    pub qr_code_url: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "client_secret"
    )]
    pub client_secret: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "order_string"
    )]
    pub order_string: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "subscription_id"
    )]
    pub subscription_id: Option<String>,
}

/// Authoritative server order status returned by `payments.getOrderStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentOrderStatusResult {
    #[serde(alias = "order_id")]
    pub order_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "app_id")]
    pub app_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "merchant_id"
    )]
    pub merchant_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "merchant_name"
    )]
    pub merchant_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "app_name")]
    pub app_name: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "goods_type")]
    pub goods_type: Option<String>,
    pub currency: String,
    #[serde(alias = "amount_minor")]
    pub amount_minor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "allowed_rails"
    )]
    pub allowed_rails: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "buyer_stars_balance"
    )]
    pub buyer_stars_balance: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "paid_at_ms")]
    pub paid_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "receipt_id")]
    pub receipt_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "refunded_minor"
    )]
    pub refunded_minor: Option<i64>,
}

/// Payload for `host.invoiceClosed` host events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceClosedEventPayload {
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "order_id")]
    pub order_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "receipt_id")]
    pub receipt_id: Option<String>,
}

/// Payload for `host.authScopeChanged` host events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthScopeChangedEventPayload {
    #[serde(alias = "app_id")]
    pub app_id: String,
    #[serde(default, alias = "granted_scopes")]
    pub granted_scopes: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "revoked_scopes"
    )]
    pub revoked_scopes: Vec<String>,
}
