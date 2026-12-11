#![forbid(unsafe_code)]

//! Desktop Native Host Auth & Dual-Rail Payment bridge (`DesktopHostAuthPaymentDelegate`)
//! plus authoritative GPUI modal states (`PendingAuthScopeConsentModal`,
//! `PendingNativePaymentSheet`) for Fabushi MiniApps.
//!
//! Security invariants:
//! - Never exposes host `AuthBearer` tokens to MiniApps.
//! - Never trusts MiniApp-claimed amounts, currencies, merchants, or balances: the Native
//!   Payment Sheet strictly renders authoritative server order details fetched via
//!   `GET /api/v1/fabushi/apps/payments/orders/{order_id}`.
//! - Value-bound `ApproveOnce` grants are bound strictly to `{ payToken, preferredRail? }` or
//!   canonical sorted `{ scopes }` and are issued ONLY upon explicit user confirmation.
//! - Fails closed whenever unauthenticated, offline, cross-app mismatched, or compliance-blocked.

use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fabushi_harness::apps::{
    AppPlatform, AppTrustTier, FABUSHI_HOST_PROTOCOL_V1, HostAuthPaymentDelegate,
    HostDelegateError, canonical_payment_approval_params, canonical_scope_approval_params,
};
use fabushi_subscription::miniapp_payments::require_rail_allowed;
use gpui_telegram_client::{HttpClientError, TelegramClient};
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    MiniAppAuthCodeRequest, MiniAppInitDataMintRequest, MiniAppOrderDetailResponse,
    MiniAppOrderStatus, MiniAppPaymentRail, MiniAppPlatform, MiniAppScopeGrantRequest,
    PayMiniAppOrderRequest, PayMiniAppOrderResponse,
};
use parking_lot::RwLock;
use serde_json::{Value, json};

/// Converts a Layer-1 `fabushi_harness::apps::AppPlatform` into a Layer-0 `MiniAppPlatform`.
pub const fn harness_platform_to_miniapp_platform(platform: AppPlatform) -> MiniAppPlatform {
    match platform {
        AppPlatform::Desktop => MiniAppPlatform::Desktop,
        AppPlatform::Ios => MiniAppPlatform::Ios,
        AppPlatform::Android => MiniAppPlatform::Android,
        AppPlatform::Web | AppPlatform::Extension => MiniAppPlatform::Web,
    }
}

/// Exact integer formatter for minor currency units (zero floats).
pub fn format_minor_currency(amount_minor: i64, currency: &str) -> String {
    let curr = currency.trim().to_ascii_uppercase();
    let sign = if amount_minor < 0 { "-" } else { "" };
    let abs = amount_minor.unsigned_abs();
    match curr.as_str() {
        "XTR" | "STARS" => format!("{sign}{abs} Stars (XTR)"),
        "JPY" | "KRW" => format!("{sign}{abs} {curr}"),
        "CNY" => format!("{sign}¥{}.{:02} CNY", abs / 100, abs % 100),
        "USD" => format!("{sign}${}.{:02} USD", abs / 100, abs % 100),
        "EUR" => format!("{sign}€{}.{:02} EUR", abs / 100, abs % 100),
        "GBP" => format!("{sign}£{}.{:02} GBP", abs / 100, abs % 100),
        "" => format!("{sign}{abs}"),
        other => format!("{sign}{}.{:02} {other}", abs / 100, abs % 100),
    }
}

/// Validates a safe payment order identifier (`[A-Za-z0-9._-]`, 1..=128 chars, no `..`).
pub fn is_valid_payment_order_id(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Extracts `order_id` from the JWS payload segment of a signed `pay_token` **exclusively** as an
/// HTTP lookup key for `GET /api/v1/fabushi/apps/payments/orders/{order_id}`.
///
/// SECURITY: The unverified JWS payload is NEVER trusted for amount, currency, merchant name, or
/// goods type — those MUST come from the authenticated server response, and the full signed
/// `pay_token` is verified cryptographically by the server on `/pay`.
pub fn extract_order_id_from_pay_token(pay_token: &str) -> Option<String> {
    let trimmed = pay_token.trim();
    let mut parts = trimmed.split('.');
    let header_b64 = parts.next()?;
    let payload_b64 = parts.next()?;
    let sig_b64 = parts.next()?;
    if parts.next().is_some()
        || header_b64.is_empty()
        || payload_b64.is_empty()
        || sig_b64.is_empty()
    {
        return None;
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64.as_bytes()).ok()?;
    let val: Value = serde_json::from_slice(&payload_bytes).ok()?;
    let oid = val
        .get("order_id")
        .or_else(|| val.get("orderId"))
        .and_then(Value::as_str)?
        .trim();
    is_valid_payment_order_id(oid).then(|| oid.to_string())
}

/// Parsed target from `Telegram.WebApp.openInvoice(urlOrToken)` (`web_app_open_invoice`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInvoiceTarget {
    pub pay_token: String,
    pub order_id: String,
    pub preferred_rail: Option<String>,
    pub raw_input: String,
}

fn percent_decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a `web_app_open_invoice` `url` / `slug` / `pay_token` string into a validated
/// [`ParsedInvoiceTarget`]. Rejects untrusted schemes/empty tokens fail-closed and NEVER reads
/// untrusted `amount`/`currency` fields from URL parameters.
pub fn parse_invoice_url_or_token(raw: &str) -> Result<ParsedInvoiceTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 8192 || trimmed.chars().any(char::is_control) {
        return Err("invalid or empty invoice token/URL".to_string());
    }

    // 1. Direct ES256 JWS `pay_token` (`header.payload.signature`).
    if let Some(order_id) = extract_order_id_from_pay_token(trimmed) {
        return Ok(ParsedInvoiceTarget {
            pay_token: trimmed.to_string(),
            order_id,
            preferred_rail: None,
            raw_input: trimmed.to_string(),
        });
    }

    // 2. URL or query form (`https://.../pay?pay_token=...&rail=...` or `fabushi://pay?pay_token=...`).
    let mut pay_token: Option<String> = None;
    let mut explicit_order_id: Option<String> = None;
    let mut preferred_rail: Option<String> = None;

    if let Some((_, query_and_frag)) = trimmed.split_once('?') {
        let query = query_and_frag.split('#').next().unwrap_or(query_and_frag);
        for pair in query.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let key = percent_decode_query_component(k).trim().to_ascii_lowercase();
            let val = percent_decode_query_component(v).trim().to_string();
            if val.is_empty() || val.chars().any(char::is_control) {
                continue;
            }
            match key.as_str() {
                "pay_token" | "paytoken" | "token" => pay_token = Some(val),
                "order_id" | "orderid" => {
                    if is_valid_payment_order_id(&val) {
                        explicit_order_id = Some(val);
                    }
                }
                "rail" | "preferred_rail" | "preferredrail" => {
                    if MiniAppPaymentRail::from_str(&val).is_ok() {
                        preferred_rail = Some(val.to_ascii_lowercase());
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(tok) = pay_token {
        let order_id = extract_order_id_from_pay_token(&tok)
            .or(explicit_order_id)
            .ok_or_else(|| "invoice pay_token does not carry a valid order_id".to_string())?;
        return Ok(ParsedInvoiceTarget {
            pay_token: tok,
            order_id,
            preferred_rail,
            raw_input: trimmed.to_string(),
        });
    }

    Err("invoice URL must contain a signed Fabushi pay_token".to_string())
}

/// Pending Native Auth Scope Consent modal state displayed by the Desktop Host before granting
/// requested identity scopes (`profile`, `email`, `phone`, `write_to_pm`) to a MiniApp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuthScopeConsentModal {
    pub request_id: String,
    pub app_id: String,
    pub app_name: String,
    pub requested_scopes: Vec<String>,
    pub high_risk_scopes: Vec<String>,
    pub reason: Option<String>,
    pub approval_hash: String,
    pub in_flight: bool,
    pub error_message: Option<String>,
}

impl PendingAuthScopeConsentModal {
    /// Builds the canonical `fabushi.host.v1` `auth.requestScope` request JSON for re-dispatch
    /// immediately after the user confirms and `approve_once_scope` is granted.
    pub fn build_canonical_rpc_request_json(&self) -> String {
        let mut params = canonical_scope_approval_params(&self.requested_scopes);
        if let (Some(reason), Some(obj)) = (self.reason.as_deref(), params.as_object_mut()) {
            obj.insert("reason".to_string(), Value::String(reason.to_string()));
        }
        json!({
            "protocol": FABUSHI_HOST_PROTOCOL_V1,
            "id": self.request_id,
            "appId": self.app_id,
            "method": "auth.requestScope",
            "params": params,
        })
        .to_string()
    }
}

/// Originating MiniApp bridge surface that launched the Desktop Native Payment Sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativePaymentOrigin {
    /// Invoked via `fabushi.host.v1` JSON-RPC (`payments.requestPayment` or `payments.requestSubscription`).
    FabushiHostRpc {
        request_id: String,
        method: String,
    },
    /// Invoked via `Telegram.WebApp.openInvoice(...)` (`web_app_open_invoice` -> emits `invoice_closed`).
    TelegramWebAppInvoice {
        raw_url: String,
    },
}

/// Pending Desktop Native Payment Sheet state.
///
/// SECURITY: All displayed merchant, app, title, line items, amount, currency, allowed rails, and
/// buyer Stars balance come **exclusively** from `authoritative_order` returned by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNativePaymentSheet {
    pub origin: NativePaymentOrigin,
    pub app_id: String,
    pub app_name: String,
    pub pay_token: String,
    pub order_id: String,
    pub preferred_rail: Option<String>,
    pub selected_rail: Option<MiniAppPaymentRail>,
    pub is_subscription: bool,
    pub approval_hash: String,
    pub authoritative_order: Option<MiniAppOrderDetailResponse>,
    pub loading_order: bool,
    pub submitting_payment: bool,
    pub fiat_checkout_url: Option<String>,
    pub fiat_qr_code_url: Option<String>,
    pub payment_result: Option<PayMiniAppOrderResponse>,
    pub error_message: Option<String>,
}

impl PendingNativePaymentSheet {
    /// Creates a new loading sheet awaiting the authoritative server `MiniAppOrderDetailResponse`.
    pub fn new_loading(
        origin: NativePaymentOrigin,
        app_id: String,
        app_name: String,
        pay_token: String,
        order_id: String,
        preferred_rail: Option<String>,
        is_subscription: bool,
        approval_hash: String,
    ) -> Self {
        Self {
            origin,
            app_id,
            app_name,
            pay_token,
            order_id,
            preferred_rail,
            selected_rail: None,
            is_subscription,
            approval_hash,
            authoritative_order: None,
            loading_order: true,
            submitting_payment: false,
            fiat_checkout_url: None,
            fiat_qr_code_url: None,
            payment_result: None,
            error_message: None,
        }
    }

    /// Returns the Layer-1 RPC method name (`payments.requestPayment` or `payments.requestSubscription`).
    pub fn rpc_method(&self) -> &str {
        match &self.origin {
            NativePaymentOrigin::FabushiHostRpc { method, .. } => method.as_str(),
            NativePaymentOrigin::TelegramWebAppInvoice { .. } => {
                if self.is_subscription {
                    "payments.requestSubscription"
                } else {
                    "payments.requestPayment"
                }
            }
        }
    }

    /// Returns the raw invoice URL when opened through `Telegram.WebApp.openInvoice`.
    pub fn raw_invoice_url(&self) -> Option<&str> {
        match &self.origin {
            NativePaymentOrigin::TelegramWebAppInvoice { raw_url } => Some(raw_url.as_str()),
            NativePaymentOrigin::FabushiHostRpc { .. } => None,
        }
    }

    /// Returns compliant allowed payment rails filtered through Layer-0 policy for Desktop.
    pub fn compliant_allowed_rails(&self) -> Vec<MiniAppPaymentRail> {
        let Some(ref order) = self.authoritative_order else {
            return Vec::new();
        };
        order
            .allowed_rails
            .iter()
            .copied()
            .filter(|rail| {
                require_rail_allowed(
                    MiniAppPlatform::Desktop,
                    order.goods_type,
                    &order.currency,
                    *rail,
                )
                .is_ok()
            })
            .collect()
    }

    /// Applies the authoritative server order detail (overwriting display name & filtering rails).
    pub fn apply_authoritative_order(
        &mut self,
        detail: MiniAppOrderDetailResponse,
    ) -> Result<(), String> {
        if !self.app_id.trim().is_empty()
            && !detail.app_id.trim().is_empty()
            && !self.app_id.eq_ignore_ascii_case(detail.app_id.trim())
        {
            self.loading_order = false;
            let msg = format!(
                "Order app mismatch: container `{}` cannot pay order belonging to `{}`",
                self.app_id, detail.app_id
            );
            self.error_message = Some(msg.clone());
            return Err(msg);
        }
        if !detail.app_name.trim().is_empty() {
            self.app_name = detail.app_name.clone();
        }
        if self.app_id.trim().is_empty() && !detail.app_id.trim().is_empty() {
            self.app_id = detail.app_id.clone();
        }
        self.is_subscription = self.is_subscription || detail.is_subscription;
        self.authoritative_order = Some(detail);
        self.loading_order = false;

        let allowed = self.compliant_allowed_rails();
        let preferred = self
            .preferred_rail
            .as_deref()
            .and_then(|s| MiniAppPaymentRail::from_str(s).ok());
        self.selected_rail = match preferred {
            Some(r) if allowed.contains(&r) => Some(r),
            _ => allowed.first().copied(),
        };
        if self.selected_rail.is_none() {
            self.error_message = Some(
                "No compliant payment method is available for this order on Desktop.".to_string(),
            );
        } else {
            self.error_message = None;
        }
        Ok(())
    }

    /// Selects a payment rail from the authoritative allowed rails.
    pub fn select_rail(&mut self, rail: MiniAppPaymentRail) -> Result<(), String> {
        let allowed = self.compliant_allowed_rails();
        if !allowed.contains(&rail) {
            return Err(format!(
                "Payment rail `{}` is not allowed for this order",
                rail.as_str()
            ));
        }
        self.selected_rail = Some(rail);
        self.error_message = None;
        Ok(())
    }

    /// Returns `true` when the user has enough Stars for a Stars checkout (or when using fiat).
    pub fn has_sufficient_stars_if_selected(&self) -> bool {
        let Some(ref order) = self.authoritative_order else {
            return false;
        };
        if self.selected_rail != Some(MiniAppPaymentRail::Stars) {
            return true;
        }
        match order.buyer_stars_balance {
            Some(bal) => bal >= order.amount_minor,
            None => true,
        }
    }

    /// Returns `true` iff the Confirm Pay button may be enabled (authoritative order loaded,
    /// compliant rail selected, not already paid/terminal, sufficient Stars balance, not submitting).
    pub fn can_confirm(&self) -> bool {
        if self.loading_order
            || self.submitting_payment
            || self.fiat_checkout_url.is_some()
            || self.fiat_qr_code_url.is_some()
        {
            return false;
        }
        let Some(ref order) = self.authoritative_order else {
            return false;
        };
        if order.status.is_terminal() || order.status == MiniAppOrderStatus::Paid {
            return false;
        }
        self.selected_rail.is_some() && self.has_sufficient_stars_if_selected()
    }

    /// Formats the server-authoritative amount + currency using pure integer arithmetic.
    pub fn format_authoritative_amount(&self) -> String {
        match self.authoritative_order.as_ref() {
            Some(order) => format_minor_currency(order.amount_minor, &order.currency),
            None => "—".to_string(),
        }
    }

    /// Applies the server's `/pay` response, sanitizing any external fiat checkout URL through
    /// `browser_policy::is_public_http_url`.
    pub fn apply_pay_response(&mut self, resp: PayMiniAppOrderResponse) {
        self.submitting_payment = false;
        self.fiat_checkout_url = resp
            .checkout_url
            .as_deref()
            .map(str::trim)
            .filter(|u| {
                (u.starts_with("https://") || u.starts_with("http://"))
                    && browser_policy::is_public_http_url(u)
            })
            .map(str::to_string);
        self.fiat_qr_code_url = resp
            .qr_code_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty() && !u.chars().any(char::is_control))
            .map(str::to_string);
        if let Some(ref mut order) = self.authoritative_order {
            order.status = resp.status;
            order.selected_rail = Some(resp.rail);
            if let Some(bal) = resp.buyer_stars_balance_after {
                order.buyer_stars_balance = Some(bal);
            }
            if resp.receipt_id.is_some() {
                order.receipt_id = resp.receipt_id.clone();
            }
            if resp.paid_at_ms.is_some() {
                order.paid_at_ms = resp.paid_at_ms;
            }
        }
        self.payment_result = Some(resp);
    }

    /// Builds the sanitized `fabushi.host.v1` JSON-RPC request containing ONLY `{ payToken, preferredRail? }`
    /// for value-bound `ApproveOnce` re-dispatch.
    pub fn build_canonical_rpc_request_json(&self) -> Option<String> {
        let NativePaymentOrigin::FabushiHostRpc { request_id, method } = &self.origin else {
            return None;
        };
        let rail_str = self.selected_rail.map(|r| r.as_str());
        let params = canonical_payment_approval_params(&self.pay_token, rail_str);
        Some(
            json!({
                "protocol": FABUSHI_HOST_PROTOCOL_V1,
                "id": request_id,
                "appId": self.app_id,
                "method": method,
                "params": params,
            })
            .to_string(),
        )
    }
}

/// Real Desktop implementation of Layer-1 [`HostAuthPaymentDelegate`] backed by [`TelegramClient`].
///
/// Fails closed when no client or authenticated session token is present, enforces cross-app
/// `app_id` binding and Layer-0 compliance rail validation, and never leaks host `AuthBearer`
/// credentials to MiniApps.
pub struct DesktopHostAuthPaymentDelegate {
    client: RwLock<Option<Arc<TelegramClient>>>,
    entitlement_store: RwLock<Option<Arc<fabushi_harness::apps::FabushiEntitlementStore>>>,
}

impl std::fmt::Debug for DesktopHostAuthPaymentDelegate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopHostAuthPaymentDelegate")
            .field("has_client", &self.client.read().is_some())
            .field("authenticated", &self.has_authenticated_session())
            .field(
                "has_entitlement_store",
                &self.entitlement_store.read().is_some(),
            )
            .finish()
    }
}

impl DesktopHostAuthPaymentDelegate {
    pub fn new(client: Option<Arc<TelegramClient>>) -> Self {
        Self {
            client: RwLock::new(client),
            entitlement_store: RwLock::new(None),
        }
    }

    pub fn set_client(&self, client: Option<Arc<TelegramClient>>) {
        *self.client.write() = client;
    }

    pub fn set_entitlement_store(
        &self,
        store: Option<Arc<fabushi_harness::apps::FabushiEntitlementStore>>,
    ) {
        *self.entitlement_store.write() = store;
    }

    pub fn client(&self) -> Option<Arc<TelegramClient>> {
        self.client.read().clone()
    }

    pub fn has_authenticated_session(&self) -> bool {
        self.client
            .read()
            .as_ref()
            .and_then(|c| c.token())
            .is_some_and(|t| !t.trim().is_empty())
    }

    fn require_authenticated_client(&self) -> Result<Arc<TelegramClient>, HostDelegateError> {
        let client = self.client.read().clone().ok_or_else(|| {
            HostDelegateError::capability_unsupported(
                "Desktop host client is not attached (fail-closed)",
            )
        })?;
        let has_tok = client
            .token()
            .is_some_and(|t| !t.trim().is_empty());
        if !has_tok {
            return Err(HostDelegateError::permission_denied(
                "User is not signed in to Fabushi; sign in before using MiniApp auth or payments",
            ));
        }
        Ok(client)
    }

    async fn execute_payment_impl(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
        is_subscription: bool,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let order_id = extract_order_id_from_pay_token(pay_token).ok_or_else(|| {
            HostDelegateError::invalid_params(
                "invalid payToken: unable to resolve authoritative order_id",
            )
        })?;
        let proto_platform = harness_platform_to_miniapp_platform(platform);
        let order = client
            .get_miniapp_payment_order(&order_id, Some(proto_platform))
            .await
            .map_err(|e| map_http_error(e, true))?;

        if !order.app_id.eq_ignore_ascii_case(app_id) {
            return Err(HostDelegateError::permission_denied(format!(
                "payToken order `{order_id}` belongs to `{}` rather than `{app_id}`",
                order.app_id
            )));
        }
        if is_subscription && !order.is_subscription {
            return Err(HostDelegateError::invalid_params(format!(
                "order `{order_id}` is not a subscription order"
            )));
        }
        if order.status.is_terminal() {
            return Err(HostDelegateError::payment_failed(format!(
                "order `{order_id}` is already in terminal state `{}`",
                order.status.as_str()
            )));
        }

        let rail = resolve_checkout_rail(&order, proto_platform, preferred_rail)?;
        let req = PayMiniAppOrderRequest {
            pay_token: pay_token.trim().to_string(),
            rail,
            platform: proto_platform,
            idempotency_key: Some(format!("desktop:{order_id}:{}", rail.as_str())),
            return_url: None,
        };
        let paid = client
            .pay_miniapp_order(&order_id, &req)
            .await
            .map_err(|e| map_http_error(e, true))?;
        Ok(pay_response_to_bridge_json(&paid))
    }
}

fn resolve_checkout_rail(
    order: &MiniAppOrderDetailResponse,
    platform: MiniAppPlatform,
    preferred_rail: Option<&str>,
) -> Result<MiniAppPaymentRail, HostDelegateError> {
    if let Some(raw_rail) = preferred_rail.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = MiniAppPaymentRail::from_str(raw_rail).map_err(|_| {
            HostDelegateError::invalid_params(format!("unsupported preferredRail `{raw_rail}`"))
        })?;
        require_rail_allowed(platform, order.goods_type, &order.currency, parsed)
            .map_err(|err| HostDelegateError::compliance_blocked(err.to_string()))?;
        if !order.allowed_rails.contains(&parsed) {
            return Err(HostDelegateError::compliance_blocked(format!(
                "payment rail `{}` is not permitted for order `{}` on `{}`",
                parsed.as_str(),
                order.order_id,
                platform.as_str()
            )));
        }
        return Ok(parsed);
    }

    for &candidate in &order.allowed_rails {
        if require_rail_allowed(platform, order.goods_type, &order.currency, candidate).is_ok() {
            return Ok(candidate);
        }
    }
    Err(HostDelegateError::compliance_blocked(format!(
        "no compliant payment rail available for `{}` ({} {}) on `{}`",
        order.order_id,
        order.goods_type.as_str(),
        order.currency,
        platform.as_str()
    )))
}

fn map_http_error(err: HttpClientError, is_payment: bool) -> HostDelegateError {
    match err {
        HttpClientError::Unauthorized(msg) => HostDelegateError::permission_denied(msg),
        HttpClientError::Conflict(msg) => {
            if is_payment {
                HostDelegateError::payment_failed(msg)
            } else {
                HostDelegateError::internal(msg)
            }
        }
        HttpClientError::Api { status, message } => {
            let lower = message.to_ascii_lowercase();
            if status == 451
                || ((status == 403 || status == 422)
                    && (lower.contains("compliance")
                        || lower.contains("rail")
                        || lower.contains("digital")))
            {
                HostDelegateError::compliance_blocked(message)
            } else if status == 400 {
                HostDelegateError::invalid_params(message)
            } else if status == 403 {
                HostDelegateError::permission_denied(message)
            } else if is_payment {
                HostDelegateError::payment_failed(message)
            } else {
                HostDelegateError::internal(message)
            }
        }
        other => {
            if is_payment {
                HostDelegateError::payment_failed(other.to_string())
            } else {
                HostDelegateError::internal(other.to_string())
            }
        }
    }
}

/// Converts a server [`PayMiniAppOrderResponse`] into the canonical camelCase `fabushi.host.v1` JSON payload.
pub fn pay_response_to_bridge_json(paid: &PayMiniAppOrderResponse) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("orderId".to_string(), json!(paid.order_id));
    obj.insert("status".to_string(), json!(paid.status.as_str()));
    obj.insert("rail".to_string(), json!(paid.rail.as_str()));
    obj.insert("currency".to_string(), json!(paid.currency));
    obj.insert("amountMinor".to_string(), json!(paid.amount_minor));
    if let Some(ts) = paid.paid_at_ms {
        obj.insert("paidAtMs".to_string(), json!(ts));
    }
    if let Some(ref receipt) = paid.receipt_id {
        obj.insert("receiptId".to_string(), json!(receipt));
    }
    if let Some(ref url) = paid.checkout_url {
        if browser_policy::is_public_http_url(url) {
            obj.insert("checkoutUrl".to_string(), json!(url));
        }
    }
    if let Some(ref qr) = paid.qr_code_url {
        obj.insert("qrCodeUrl".to_string(), json!(qr));
    }
    if let Some(ref secret) = paid.client_secret {
        obj.insert("clientSecret".to_string(), json!(secret));
    }
    if let Some(ref order_str) = paid.order_string {
        obj.insert("orderString".to_string(), json!(order_str));
    }
    if let Some(bal) = paid.buyer_stars_balance_after {
        obj.insert("buyerStarsBalanceAfter".to_string(), json!(bal));
    }
    Value::Object(obj)
}

#[async_trait]
impl HostAuthPaymentDelegate for DesktopHostAuthPaymentDelegate {
    async fn get_init_data(
        &self,
        app_id: &str,
        _trust_tier: AppTrustTier,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let resp = client
            .mint_miniapp_init_data(
                app_id,
                &MiniAppInitDataMintRequest {
                    platform: Some(MiniAppPlatform::Desktop),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| map_http_error(e, false))?;
        let mut obj = serde_json::Map::new();
        obj.insert("initData".to_string(), json!(resp.init_data));
        obj.insert("idToken".to_string(), json!(resp.id_token));
        obj.insert("openId".to_string(), json!(resp.open_id));
        if let Some(uid) = resp.union_id {
            obj.insert("unionId".to_string(), json!(uid));
        }
        obj.insert("appId".to_string(), json!(resp.app_id));
        obj.insert("authDate".to_string(), json!(resp.auth_date));
        obj.insert("expiresAt".to_string(), json!(resp.expires_at));
        obj.insert("scopes".to_string(), json!(resp.scopes));
        Ok(Value::Object(obj))
    }

    async fn login(
        &self,
        app_id: &str,
        code_challenge: Option<&str>,
        code_challenge_method: Option<&str>,
        state: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let resp = client
            .create_miniapp_auth_code(
                app_id,
                &MiniAppAuthCodeRequest {
                    scopes: Vec::new(),
                    state: state.map(str::to_string),
                    nonce: None,
                    code_challenge: code_challenge.map(str::to_string),
                    code_challenge_method: code_challenge_method.map(str::to_string),
                    redirect_uri: None,
                },
            )
            .await
            .map_err(|e| map_http_error(e, false))?;
        let mut obj = serde_json::Map::new();
        obj.insert("code".to_string(), json!(resp.code));
        obj.insert("expiresIn".to_string(), json!(resp.expires_in));
        if let Some(st) = resp.state {
            obj.insert("state".to_string(), json!(st));
        }
        obj.insert("appId".to_string(), json!(resp.app_id));
        Ok(Value::Object(obj))
    }

    async fn request_scope(
        &self,
        app_id: &str,
        scopes: &[String],
        reason: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let resp = client
            .update_miniapp_scopes(
                app_id,
                &MiniAppScopeGrantRequest {
                    scopes: scopes.to_vec(),
                    revoke: false,
                    reason: reason.map(str::to_string),
                },
            )
            .await
            .map_err(|e| map_http_error(e, false))?;
        Ok(json!({
            "appId": resp.app_id,
            "grantedScopes": resp.granted_scopes,
            "updatedAtMs": resp.updated_at_ms,
        }))
    }

    async fn get_scopes(&self, app_id: &str) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let resp = client
            .get_miniapp_scopes(app_id)
            .await
            .map_err(|e| map_http_error(e, false))?;
        Ok(json!({
            "appId": resp.app_id,
            "grantedScopes": resp.granted_scopes,
            "updatedAtMs": resp.updated_at_ms,
        }))
    }

    async fn request_payment(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError> {
        self.execute_payment_impl(app_id, pay_token, preferred_rail, platform, false)
            .await
    }

    async fn get_order_status(
        &self,
        app_id: &str,
        order_id: &str,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let detail = client
            .get_miniapp_payment_order(order_id, Some(MiniAppPlatform::Desktop))
            .await
            .map_err(|e| map_http_error(e, true))?;
        if !detail.app_id.eq_ignore_ascii_case(app_id) {
            return Err(HostDelegateError::permission_denied(format!(
                "order `{order_id}` belongs to `{}` rather than `{app_id}`",
                detail.app_id
            )));
        }
        Ok(json!({
            "orderId": detail.order_id,
            "appId": detail.app_id,
            "appName": detail.app_name,
            "merchantId": detail.merchant_id,
            "merchantName": detail.merchant_name,
            "outTradeNo": detail.out_trade_no,
            "title": detail.title,
            "description": detail.description,
            "status": detail.status.as_str(),
            "amountMinor": detail.amount_minor,
            "currency": detail.currency,
            "goodsType": detail.goods_type.as_str(),
            "allowedRails": detail.allowed_rails.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
            "selectedRail": detail.selected_rail.map(|r| r.as_str()),
            "buyerStarsBalance": detail.buyer_stars_balance,
            "refundedMinor": detail.refunded_minor,
            "receiptId": detail.receipt_id,
            "isSubscription": detail.is_subscription,
            "expiresAtMs": detail.expires_at_ms,
            "paidAtMs": detail.paid_at_ms,
            "createdAtMs": detail.created_at_ms,
        }))
    }

    async fn request_subscription(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError> {
        self.execute_payment_impl(app_id, pay_token, preferred_rail, platform, true)
            .await
    }

    async fn get_entitlement(
        &self,
        app_id: &str,
        device_id: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        let client = self.require_authenticated_client()?;
        let req = gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementIssueRequest {
            device_id: device_id.map(str::to_string),
            app_version: None,
        };
        let resp = client
            .issue_miniapp_entitlement(app_id, &req)
            .await
            .map_err(|e| map_http_error(e, true))?;
        let store_opt = self.entitlement_store.read().clone();
        if let Some(store) = store_opt {
            if resp.entitled {
                if let Ok(jwks_val) = client.fetch_miniapp_jwks().await {
                    if let Ok(jwks) = serde_json::from_value(jwks_val) {
                        let _ = store.upsert_jwks(jwks);
                    }
                }
            } else {
                let _ = store.revoke_local_lease(app_id);
            }
        }
        Ok(json!({
            "appId": resp.app_id,
            "entitled": resp.entitled,
            "entitlementKind": resp.entitlement_kind.as_str(),
            "openId": resp.open_id,
            "planId": resp.plan_id,
            "orderId": resp.order_id,
            "deviceId": resp.device_id,
            "entitlementToken": resp.entitlement_token,
            "issuedAt": resp.issued_at,
            "expiresAt": resp.expires_at,
            "subscriptionExpiresAt": resp.subscription_expires_at,
            "pricingModel": resp.pricing_model,
            "offlineVerified": false,
        }))
    }
}

