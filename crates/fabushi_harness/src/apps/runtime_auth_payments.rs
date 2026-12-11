//! Fail-closed `auth.*` and `payments.*` host bridge delegation and value-bound `ApproveOnce`
//! enforcement for [`super::runtime::HostBridgeDispatcher`].
//!
//! Security invariants:
//! - Fail-closed when no [`HostAuthPaymentDelegate`] is attached (`CAPABILITY_UNSUPPORTED`).
//! - Deny-by-default manifest capability enforcement (`identity.read`, `identity.profile`,
//!   `identity.email`, `identity.phone`, `payments`, and `chat.sendMessage` for `write_to_pm`).
//! - Mandatory single-use value-bound `ApproveOnce` for `payments.requestPayment`,
//!   `payments.requestSubscription`, and high-risk identity scopes (`email`, `phone`).
//! - Strict parameter allowlists stripping untrusted MiniApp claims (`amount`, `amountMinor`,
//!   `walletBalance`, `approveNode`, `bypassApproval`, `userId`, etc.).

use std::collections::BTreeSet;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use super::installer::InstalledAppRecord;
use super::manifest::{AppPlatform, AppTrustTier};
use super::runtime::HostBridgeDispatcher;
use super::runtime_handlers::require_cap;
use super::runtime_types::*;
use crate::security::approval::{
    ApprovalCheckResult, canonical_args_sha256, sanitize_tool_arguments,
};
use crate::security::capability::CapabilityToken;

/// Canonical OAuth/identity scopes accepted by `auth.requestScope`.
pub const CANONICAL_AUTH_SCOPES: &[&str] = &["openid", "profile", "email", "phone", "write_to_pm"];

/// High-risk identity scopes requiring single-use value-bound `ApproveOnce` confirmation.
pub const HIGH_RISK_AUTH_SCOPES: &[&str] = &["email", "phone"];

const MAX_PAY_TOKEN_BYTES: usize = 4096;
const MAX_PREFERRED_RAIL_BYTES: usize = 32;
const MAX_ORDER_ID_BYTES: usize = 128;
const MAX_CODE_CHALLENGE_BYTES: usize = 256;
const MAX_AUTH_STATE_BYTES: usize = 512;
const MAX_SCOPE_REASON_BYTES: usize = 256;
const MAX_REQUESTED_SCOPES: usize = 16;

/// Structured JSON-RPC error returned by a [`HostAuthPaymentDelegate`] implementation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Error)]
#[serde(rename_all = "camelCase")]
#[error("{kind} ({code}): {message}")]
pub struct HostDelegateError {
    pub code: i32,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl HostDelegateError {
    pub fn new(code: i32, kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            kind: kind.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn auth_cancelled(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_AUTH_CANCELLED, "AUTH_CANCELLED", message)
    }

    pub fn scope_denied(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_SCOPE_DENIED, "SCOPE_DENIED", message)
    }

    pub fn payment_cancelled(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_PAYMENT_CANCELLED, "PAYMENT_CANCELLED", message)
    }

    pub fn payment_failed(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_PAYMENT_FAILED, "PAYMENT_FAILED", message)
    }

    pub fn compliance_blocked(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_COMPLIANCE_BLOCKED, "COMPLIANCE_BLOCKED", message)
    }

    pub fn capability_unsupported(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_CAPABILITY_UNSUPPORTED, "CAPABILITY_UNSUPPORTED", message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_PERMISSION_DENIED, "PERMISSION_DENIED", message)
    }

    pub fn approval_required(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_APPROVAL_REQUIRED, "APPROVAL_REQUIRED", message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", message)
    }

    pub fn offline_unavailable(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_OFFLINE_UNAVAILABLE, "OFFLINE_UNAVAILABLE", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", message)
    }

    pub fn into_bridge_response(self, request_id: &str) -> HostBridgeResponse {
        HostBridgeResponse::err(request_id, self.code, self.kind, self.message, self.details)
    }
}

/// Host-supplied delegate implementing real Fabushi MiniApp Login & Payment operations.
///
/// Desktop (`gpui_telegram_desktop`) and Native Mobile hosts attach a real authenticated
/// implementation backed by `/api/v1/fabushi/apps/{app_id}/auth/*` and
/// `/api/v1/fabushi/apps/payments/*`. When absent, [`HostBridgeDispatcher`] fails closed
/// with `CAPABILITY_UNSUPPORTED`.
#[async_trait]
pub trait HostAuthPaymentDelegate: Send + Sync {
    async fn get_init_data(
        &self,
        app_id: &str,
        trust_tier: AppTrustTier,
    ) -> Result<Value, HostDelegateError>;

    async fn login(
        &self,
        app_id: &str,
        code_challenge: Option<&str>,
        code_challenge_method: Option<&str>,
        state: Option<&str>,
    ) -> Result<Value, HostDelegateError>;

    async fn request_scope(
        &self,
        app_id: &str,
        scopes: &[String],
        reason: Option<&str>,
    ) -> Result<Value, HostDelegateError>;

    async fn get_scopes(&self, app_id: &str) -> Result<Value, HostDelegateError>;

    async fn request_payment(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError>;

    async fn get_order_status(
        &self,
        app_id: &str,
        order_id: &str,
    ) -> Result<Value, HostDelegateError>;

    async fn request_subscription(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError>;

    /// Queries or refreshes the user's authoritative entitlement lease for `app_id`.
    /// Defaults to fail-closed `CAPABILITY_UNSUPPORTED` when not implemented by the host delegate.
    async fn get_entitlement(
        &self,
        app_id: &str,
        _device_id: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        Err(HostDelegateError::capability_unsupported(format!(
            "host entitlement delegate is not implemented for `{app_id}`"
        )))
    }
}

/// Builds the canonical allowlisted JSON payload hashed for single-use payment `ApproveOnce`.
///
/// Includes ONLY `payToken` and optional lowercased `preferredRail`; untrusted fields
/// (`amount`, `amountMinor`, `walletBalance`, `approveNode`, `bypassApproval`, `userId`, etc.)
/// are excluded by construction.
pub fn canonical_payment_approval_params(
    pay_token: &str,
    preferred_rail: Option<&str>,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("payToken".to_string(), Value::String(pay_token.trim().to_string()));
    if let Some(rail) = preferred_rail.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("preferredRail".to_string(), Value::String(rail.to_ascii_lowercase()));
    }
    Value::Object(map)
}

/// Builds the canonical sorted, deduplicated JSON payload hashed for high-risk `auth.requestScope`
/// `ApproveOnce` confirmation.
pub fn canonical_scope_approval_params(scopes: &[String]) -> Value {
    let normalized: Vec<String> = scopes
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    json!({ "scopes": normalized })
}

impl HostBridgeDispatcher {
    /// Grants a single-use value-bound approval for `payments.requestPayment` or
    /// `payments.requestSubscription`, bound strictly to `{ "payToken", "preferredRail"? }`.
    ///
    /// Called by Desktop / Mobile Native Payment Sheets right when the user clicks Confirm.
    pub fn approve_once_payment(
        &self,
        app_id: &str,
        method: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
    ) -> String {
        let canonical = canonical_payment_approval_params(pay_token, preferred_rail);
        self.approvals
            .grant_once(&format!("fapp:{app_id}"), method, &canonical)
    }

    /// Grants a single-use value-bound approval for `auth.requestScope`, bound strictly to
    /// the sorted canonical set of requested scopes.
    pub fn approve_once_scope(&self, app_id: &str, scopes: &[String]) -> String {
        let canonical = canonical_scope_approval_params(scopes);
        self.approvals
            .grant_once(&format!("fapp:{app_id}"), "auth.requestScope", &canonical)
    }

    pub(super) fn canonicalize_approval_params_for_method(method: &str, params: &Value) -> Value {
        let sanitized = sanitize_tool_arguments(params).value;
        match method {
            "payments.requestPayment" | "payments.requestSubscription" => {
                if let Some(pay_token) = sanitized.get("payToken").and_then(|v| v.as_str()) {
                    let preferred_rail = sanitized.get("preferredRail").and_then(|v| v.as_str());
                    return canonical_payment_approval_params(pay_token, preferred_rail);
                }
                sanitized
            }
            "auth.requestScope" => {
                if let Some(arr) = sanitized.get("scopes").and_then(|v| v.as_array()) {
                    let scopes: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect();
                    if !scopes.is_empty() {
                        return canonical_scope_approval_params(&scopes);
                    }
                }
                sanitized
            }
            _ => sanitized,
        }
    }

    pub(super) async fn handle_auth_get_init_data(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        cap_token: &CapabilityToken,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "identity.read") {
            return err;
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };
        delegate_result_to_response(&req.id, delegate.get_init_data(&req.app_id, rec.trust_tier).await)
    }

    pub(super) async fn handle_auth_login(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
        params: &Value,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "identity.read") {
            return err;
        }
        if self.is_offline_mode() {
            return offline_unavailable_response(req);
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };
        let parsed = match parse_auth_login_params(params) {
            Ok(p) => p,
            Err(msg) => return invalid_params_response(req, msg),
        };
        let res = delegate
            .login(
                &req.app_id,
                parsed.code_challenge.as_deref(),
                parsed.code_challenge_method.as_deref(),
                parsed.state.as_deref(),
            )
            .await;
        delegate_result_to_response(&req.id, res)
    }

    pub(super) async fn handle_auth_request_scope(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
        params: &Value,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "identity.read") {
            return err;
        }
        let (normalized_scopes, reason) = match parse_request_scope_params(params) {
            Ok(parsed) => parsed,
            Err(msg) => return invalid_params_response(req, msg),
        };
        // Deny-by-default: EVERY requested scope MUST be canonical and backed by a manifest grant.
        for scope in &normalized_scopes {
            if let Err(err_resp) = require_scope_capability(req, cap_token, scope) {
                return err_resp;
            }
        }
        if self.is_offline_mode() {
            return offline_unavailable_response(req);
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };

        let high_risk_scopes: Vec<&str> = normalized_scopes
            .iter()
            .map(String::as_str)
            .filter(|s| HIGH_RISK_AUTH_SCOPES.contains(s))
            .collect();
        if !high_risk_scopes.is_empty() {
            let canonical = canonical_scope_approval_params(&normalized_scopes);
            let check = self.approvals.check_and_consume(
                &format!("fapp:{}", req.app_id),
                "auth.requestScope",
                &canonical,
                None,
            );
            if !matches!(check, ApprovalCheckResult::ApprovedOnceConsumed { .. }) {
                let approval_hash = approval_hash_from_check(&check, &canonical);
                let high_risk_caps: Vec<&'static str> = high_risk_scopes
                    .iter()
                    .filter_map(|s| match *s {
                        "email" => Some("identity.email"),
                        "phone" => Some("identity.phone"),
                        _ => None,
                    })
                    .collect();
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_APPROVAL_REQUIRED,
                    "APPROVAL_REQUIRED",
                    format!(
                        "explicit single-use user approval required for high-risk scope(s) `{}`",
                        high_risk_scopes.join(",")
                    ),
                    Some(json!({
                        "capability": high_risk_caps.first().copied().unwrap_or("identity.email"),
                        "capabilities": high_risk_caps,
                        "method": "auth.requestScope",
                        "scope": high_risk_scopes.join(","),
                        "scopes": normalized_scopes,
                        "highRiskScopes": high_risk_scopes,
                        "approvalHash": approval_hash,
                    })),
                );
            }
        }

        let res = delegate
            .request_scope(&req.app_id, &normalized_scopes, reason.as_deref())
            .await;
        delegate_result_to_response(&req.id, res)
    }

    pub(super) async fn handle_auth_get_scopes(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "identity.read") {
            return err;
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };
        delegate_result_to_response(&req.id, delegate.get_scopes(&req.app_id).await)
    }

    pub(super) async fn handle_payment_request(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
        params: &Value,
        is_subscription: bool,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "payments") {
            return err;
        }
        if self.is_offline_mode() {
            return offline_unavailable_response(req);
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };
        // Strict allowlist: ONLY `payToken` and optional `preferredRail` are accepted.
        let (pay_token, preferred_rail) = match parse_payment_params(params) {
            Ok(parsed) => parsed,
            Err(msg) => return invalid_params_response(req, msg),
        };
        let canonical = canonical_payment_approval_params(&pay_token, preferred_rail.as_deref());
        let check = self.approvals.check_and_consume(
            &format!("fapp:{}", req.app_id),
            &req.method,
            &canonical,
            None,
        );
        if !matches!(check, ApprovalCheckResult::ApprovedOnceConsumed { .. }) {
            let approval_hash = approval_hash_from_check(&check, &canonical);
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_APPROVAL_REQUIRED,
                "APPROVAL_REQUIRED",
                format!(
                    "explicit single-use Native Payment Sheet confirmation required for `{}`",
                    req.method
                ),
                Some(json!({
                    "capability": "payments",
                    "method": req.method,
                    "approvalHash": approval_hash,
                    "payToken": pay_token,
                    "preferredRail": preferred_rail,
                })),
            );
        }

        let res = if is_subscription {
            delegate
                .request_subscription(&req.app_id, &pay_token, preferred_rail.as_deref(), self.platform)
                .await
        } else {
            delegate
                .request_payment(&req.app_id, &pay_token, preferred_rail.as_deref(), self.platform)
                .await
        };
        delegate_result_to_response(&req.id, res)
    }

    pub(super) async fn handle_payment_get_order_status(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
        params: &Value,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, "payments") {
            return err;
        }
        if self.is_offline_mode() {
            return offline_unavailable_response(req);
        }
        let Some(delegate) = self.get_auth_payment_delegate() else {
            return delegate_unavailable_response(req);
        };
        let order_id = match parse_order_id_param(params) {
            Ok(id) => id,
            Err(msg) => return invalid_params_response(req, msg),
        };
        delegate_result_to_response(&req.id, delegate.get_order_status(&req.app_id, &order_id).await)
    }
}

struct ParsedLoginParams {
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
}

fn parse_auth_login_params(params: &Value) -> Result<ParsedLoginParams, String> {
    let map = match params {
        Value::Null => {
            return Ok(ParsedLoginParams {
                code_challenge: None,
                code_challenge_method: None,
                state: None,
            });
        }
        Value::Object(m) => m,
        _ => return Err("`auth.login` params must be a JSON object or null".to_string()),
    };

    let code_challenge = parse_opt_token(map.get("codeChallenge"), "codeChallenge", MAX_CODE_CHALLENGE_BYTES)?;
    let code_challenge_method = match map.get("codeChallengeMethod") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw.trim() == "S256" => Some("S256".to_string()),
        Some(Value::String(_)) => return Err("`codeChallengeMethod` must be `S256`".to_string()),
        Some(_) => return Err("`codeChallengeMethod` must be a string".to_string()),
    };
    if code_challenge_method.is_some() && code_challenge.is_none() {
        return Err("`codeChallengeMethod` requires `codeChallenge`".to_string());
    }
    let state = match map.get("state") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_AUTH_STATE_BYTES || trimmed.chars().any(char::is_control) {
                return Err("`state` must be a non-empty string (<= 512 bytes)".to_string());
            }
            Some(trimmed.to_string())
        }
        Some(_) => return Err("`state` must be a string".to_string()),
    };
    Ok(ParsedLoginParams { code_challenge, code_challenge_method, state })
}

fn parse_opt_token(raw: Option<&Value>, field: &str, max_len: usize) -> Result<Option<String>, String> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.len() > max_len
                || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(format!("`{field}` must be a non-empty token (<= {max_len} bytes) without whitespace"));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(format!("`{field}` must be a string")),
    }
}

fn parse_request_scope_params(params: &Value) -> Result<(Vec<String>, Option<String>), String> {
    let Some(obj) = params.as_object() else {
        return Err("`auth.requestScope` params must be a JSON object".to_string());
    };
    let Some(raw_scopes) = obj.get("scopes").and_then(|v| v.as_array()) else {
        return Err("`scopes` must be a non-empty array of scope strings".to_string());
    };
    if raw_scopes.is_empty() || raw_scopes.len() > MAX_REQUESTED_SCOPES {
        return Err(format!("`scopes` must contain between 1 and {MAX_REQUESTED_SCOPES} scope names"));
    }
    let mut normalized = BTreeSet::new();
    for item in raw_scopes {
        let Some(s) = item.as_str() else {
            return Err("every entry in `scopes` must be a string".to_string());
        };
        let clean = s.trim().to_ascii_lowercase();
        if clean.is_empty() || clean.len() > 64 || clean.chars().any(char::is_control) {
            return Err(format!("invalid scope entry `{s}`"));
        }
        normalized.insert(clean);
    }
    let reason = match obj.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.len() > MAX_SCOPE_REASON_BYTES || trimmed.chars().any(char::is_control) {
                return Err("`reason` must be a plain string (<= 256 bytes)".to_string());
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err("`reason` must be a string".to_string()),
    };
    Ok((normalized.into_iter().collect(), reason))
}

fn require_scope_capability(
    req: &HostBridgeRequest,
    cap_token: &CapabilityToken,
    scope: &str,
) -> Result<(), HostBridgeResponse> {
    let (allowed, required_cap) = match scope {
        "openid" => (cap_token.is_toolset_allowed("identity.read"), "identity.read"),
        "profile" => (cap_token.is_toolset_allowed("identity.profile"), "identity.profile"),
        "email" => (cap_token.is_toolset_allowed("identity.email"), "identity.email"),
        "phone" => (cap_token.is_toolset_allowed("identity.phone"), "identity.phone"),
        "write_to_pm" => (
            cap_token.is_toolset_allowed("chat.sendMessage")
                || cap_token.is_toolset_allowed("identity.read"),
            "chat.sendMessage",
        ),
        _ => {
            return Err(HostBridgeResponse::err(
                &req.id,
                RPC_ERR_PERMISSION_DENIED,
                "PERMISSION_DENIED",
                format!("scope `{scope}` is not a recognized canonical MiniApp auth scope"),
                Some(json!({ "scope": scope, "canonicalScopes": CANONICAL_AUTH_SCOPES })),
            ));
        }
    };
    if allowed {
        Ok(())
    } else {
        Err(HostBridgeResponse::err(
            &req.id,
            RPC_ERR_PERMISSION_DENIED,
            "PERMISSION_DENIED",
            format!(
                "app `{}` cannot request scope `{scope}` without manifest capability `{required_cap}`",
                req.app_id
            ),
            Some(json!({ "scope": scope, "requiredCapability": required_cap })),
        ))
    }
}

fn parse_payment_params(params: &Value) -> Result<(String, Option<String>), String> {
    let Some(obj) = params.as_object() else {
        return Err("payment request params must be a JSON object".to_string());
    };
    let Some(pay_token) = parse_opt_token(obj.get("payToken"), "payToken", MAX_PAY_TOKEN_BYTES)? else {
        return Err("`payToken` string is required".to_string());
    };
    let preferred_rail = match obj.get("preferredRail") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.len() > MAX_PREFERRED_RAIL_BYTES
                || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(format!("invalid `preferredRail` value `{raw}`"));
            }
            Some(trimmed.to_ascii_lowercase())
        }
        Some(_) => return Err("`preferredRail` must be a string".to_string()),
    };
    Ok((pay_token, preferred_rail))
}

fn parse_order_id_param(params: &Value) -> Result<String, String> {
    let Some(raw_id) = params.get("orderId").and_then(|v| v.as_str()) else {
        return Err("`orderId` string is required".to_string());
    };
    let order_id = raw_id.trim();
    if order_id.is_empty()
        || order_id.len() > MAX_ORDER_ID_BYTES
        || order_id.contains("..")
        || !order_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("`orderId` must be a non-empty identifier (<= 128 chars, `[A-Za-z0-9_.-]`)".to_string());
    }
    Ok(order_id.to_string())
}

fn approval_hash_from_check(check: &ApprovalCheckResult, canonical_params: &Value) -> String {
    match check {
        ApprovalCheckResult::RequiresApproval { args_sha256, .. }
        | ApprovalCheckResult::ApprovedSessionExact { args_sha256 }
        | ApprovalCheckResult::ApprovedOnceConsumed { args_sha256 } => args_sha256.clone(),
        _ => canonical_args_sha256(canonical_params),
    }
}

fn delegate_result_to_response(
    request_id: &str,
    res: Result<Value, HostDelegateError>,
) -> HostBridgeResponse {
    match res {
        Ok(result) => HostBridgeResponse::ok(request_id, result),
        Err(err) => err.into_bridge_response(request_id),
    }
}

fn invalid_params_response(req: &HostBridgeRequest, message: String) -> HostBridgeResponse {
    HostBridgeResponse::err(&req.id, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", message, None)
}

fn delegate_unavailable_response(req: &HostBridgeRequest) -> HostBridgeResponse {
    HostBridgeResponse::err(
        &req.id,
        RPC_ERR_CAPABILITY_UNSUPPORTED,
        "CAPABILITY_UNSUPPORTED",
        format!("host auth/payment delegate is not configured for `{}` (fail-closed)", req.method),
        Some(json!({ "method": req.method })),
    )
}

fn offline_unavailable_response(req: &HostBridgeRequest) -> HostBridgeResponse {
    HostBridgeResponse::err(
        &req.id,
        RPC_ERR_OFFLINE_UNAVAILABLE,
        "OFFLINE_UNAVAILABLE",
        format!("host is currently offline; `{}` is unavailable", req.method),
        Some(json!({ "method": req.method })),
    )
}
