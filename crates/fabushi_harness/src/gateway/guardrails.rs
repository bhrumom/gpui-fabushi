//! Fail-closed Model Input Preflight Guardrails, capability-gated alias routing
//! (`Chat` vs `Parser`), zero-upstream probe (`fabushi/_probe`), and dual-snapshot
//! credential hot-reload (`DualSnapshotCredentialStore`).
//!
//! Security & availability invariants:
//! - Model alias resolution checks `X-Model-Id` header first, falling back to body `"model"`.
//!   `fabushi/_probe` short-circuits locally with a synthetic `"pong"` without touching providers.
//! - Input preflight guardrails apply to `/v1/chat/completions` & `/v1/responses`:
//!   - Requests with no `role == "user"` text (e.g. tool continuations) pass cleanly.
//!   - `400 guardrail_input_unsupported` on malformed or non-text user blocks while enabled.
//!   - `403 guardrail_blocked` when preflight returns `status == "blocked"`.
//!   - `503 guardrail_unavailable` fail-closed on timeout, non-200, >1 MiB body, unknown status,
//!     `status == "modified"`, OR `status == "passed"` where returned `content != input`.
//! - Redirects are strictly disabled (`RedirectPolicy::none()`) so user prompts never redirect.
//! - Loop prevention forbids pointing the safety model back at loopback or gateway aliases.
//! - `stop()` keeps `enabled = true` (fail-closed `503`); ONLY explicit `disable()` bypasses.
//! - `enable()` requires a live benign `"Hello"` check returning unmodified `passed`.
//! - `DualSnapshotCredentialStore` keeps the last working credential snapshot alive if a reload
//!   fails to unlock the OS keyring while exposing `credential_reload_pending = true`.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use reqwest::redirect::Policy as RedirectPolicy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use url::Url;

use crate::security::http_client::read_body_bounded;

/// Built-in zero-upstream probe alias short-circuiting locally with `"pong"`.
pub const GATEWAY_PROBE_MODEL_ALIAS: &str = "fabushi/_probe";
/// Maximum allowed JSON response size from an input guardrail check service (1 MiB).
pub const MAX_GUARDRAIL_RESPONSE_BYTES: usize = 1024 * 1024;
/// Default timeout for input guardrail preflight HTTP calls (15 seconds).
pub const DEFAULT_GUARDRAIL_TIMEOUT_SECS: u64 = 15;

/// Capability class for an inference alias route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayRouteCapability {
    #[default]
    Chat,
    Parser,
}

/// Resolves the model alias from `X-Model-Id` header first, falling back to JSON body `"model"`.
pub fn resolve_gateway_model_alias(
    x_model_id_header: Option<&str>,
    body: &Value,
) -> Option<String> {
    if let Some(hdr) = x_model_id_header.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(hdr.to_string());
    }
    body.get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Returns a local zero-upstream synthetic `"pong"` completion when `alias == fabushi/_probe`.
pub fn try_local_probe_response(alias: &str) -> Option<Value> {
    if alias.trim() == GATEWAY_PROBE_MODEL_ALIAS {
        return Some(json!({
            "id": "fabushi-probe",
            "object": "chat.completion",
            "model": GATEWAY_PROBE_MODEL_ALIAS,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "pong" },
                "finish_reason": "stop"
            }]
        }));
    }
    None
}

/// Validates that an endpoint path matches the configured route capability (`Chat` vs `Parser`).
pub fn validate_route_capability_for_path(
    path: &str,
    capability: GatewayRouteCapability,
) -> Result<(), GuardrailError> {
    let clean = path.trim();
    match clean {
        "/v1/completions" => Ok(()),
        "/v1/chat/completions" | "/v1/responses" | "/v1/embeddings" => {
            if capability == GatewayRouteCapability::Chat {
                Ok(())
            } else {
                Err(GuardrailError::CapabilityMismatch {
                    path: clean.to_string(),
                    capability,
                })
            }
        }
        _ => Ok(()),
    }
}

/// Configuration for the fail-closed input preflight guardrail service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputGuardrailConfig {
    /// Whether preflight checks are enforced. `stop()` leaves this `true` (fail-closed!).
    pub enabled: bool,
    /// Whether the underlying guardrail service is currently marked running.
    pub service_running: bool,
    /// Loopback URL of the guardrail `/v1/checks` service (e.g. `http://127.0.0.1:8000`).
    pub service_url: String,
    /// Direct upstream safety-model endpoint (MUST NOT loop back through local gateway).
    pub safety_model_endpoint: String,
    pub safety_model: String,
    pub timeout_secs: u64,
}

impl Default for InputGuardrailConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            service_running: false,
            service_url: "http://127.0.0.1:8000".to_string(),
            safety_model_endpoint: String::new(),
            safety_model: String::new(),
            timeout_secs: DEFAULT_GUARDRAIL_TIMEOUT_SECS,
        }
    }
}

impl InputGuardrailConfig {
    /// Validates anti-loop and URL hygiene invariants fail-closed.
    pub fn validate(&self) -> Result<(), GuardrailError> {
        if !self.service_url.trim().is_empty() {
            let svc = Url::parse(&self.service_url).map_err(|e| GuardrailError::InvalidConfig {
                reason: format!("invalid guardrail service_url: {e}"),
            })?;
            if !matches!(svc.scheme(), "http" | "https")
                || !svc.username().is_empty()
                || svc.password().is_some()
                || svc.query().is_some()
                || svc.fragment().is_some()
            {
                return Err(GuardrailError::InvalidConfig {
                    reason: "service_url must be clean http(s) without userinfo/query/fragment"
                        .to_string(),
                });
            }
            let host = svc.host_str().unwrap_or("");
            if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                return Err(GuardrailError::InvalidConfig {
                    reason: format!("guardrail service_url host `{host}` must be loopback only"),
                });
            }
        }

        if !self.safety_model_endpoint.trim().is_empty() {
            let ep =
                Url::parse(&self.safety_model_endpoint).map_err(|e| GuardrailError::InvalidConfig {
                    reason: format!("invalid safety_model_endpoint: {e}"),
                })?;
            if !matches!(ep.scheme(), "http" | "https")
                || !ep.username().is_empty()
                || ep.password().is_some()
                || ep.query().is_some()
                || ep.fragment().is_some()
            {
                return Err(GuardrailError::InvalidConfig {
                    reason: "safety_model_endpoint cannot contain userinfo, query, or fragment"
                        .to_string(),
                });
            }
            let host = ep.host_str().unwrap_or("").to_ascii_lowercase();
            if matches!(
                host.as_str(),
                "inference.local"
                    | "host.openshell.internal"
                    | "127.0.0.1"
                    | "localhost"
                    | "::1"
                    | "[::1]"
            ) {
                return Err(GuardrailError::LoopbackSafetyEndpointForbidden { host });
            }
        }
        Ok(())
    }
}

/// Exact HTTP error contract produced by the fail-closed preflight guardrail.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum GuardrailError {
    #[error("capability_mismatch: route capability {capability:?} cannot serve `{path}`")]
    CapabilityMismatch {
        path: String,
        capability: GatewayRouteCapability,
    },
    #[error("guardrail_invalid_config: {reason}")]
    InvalidConfig { reason: String },
    #[error("guardrail_loop_forbidden: safety_model_endpoint host `{host}` would loop through local gateway")]
    LoopbackSafetyEndpointForbidden { host: String },
    #[error("guardrail_input_unsupported: {reason}")]
    InputUnsupported { reason: String },
    #[error("guardrail_blocked: {reason}")]
    Blocked { reason: String },
    #[error("guardrail_unavailable: {reason}")]
    Unavailable { reason: String },
}

impl GuardrailError {
    /// Returns the exact canonical HTTP status code (`400`, `403`, or `503`).
    pub fn http_status_code(&self) -> u16 {
        match self {
            Self::CapabilityMismatch { .. }
            | Self::InvalidConfig { .. }
            | Self::LoopbackSafetyEndpointForbidden { .. }
            | Self::InputUnsupported { .. } => 400,
            Self::Blocked { .. } => 403,
            Self::Unavailable { .. } => 503,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::CapabilityMismatch { .. } => "capability_mismatch",
            Self::InvalidConfig { .. } => "guardrail_invalid_config",
            Self::LoopbackSafetyEndpointForbidden { .. } => "guardrail_loop_forbidden",
            Self::InputUnsupported { .. } => "guardrail_input_unsupported",
            Self::Blocked { .. } => "guardrail_blocked",
            Self::Unavailable { .. } => "guardrail_unavailable",
        }
    }
}

/// Raw verdict returned by a guardrail `/v1/checks` evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailCheckResponse {
    pub status: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Extracts strictly text-only user input from `/v1/chat/completions` (`messages`) or
/// `/v1/responses` (`input`).
///
/// - Returns `Ok(None)` when the request has no `role == "user"` text (e.g. tool continuation).
/// - Returns `Err(InputUnsupported)` (HTTP 400) if any user block is non-text or malformed.
pub fn extract_text_only_user_input(body: &Value) -> Result<Option<String>, GuardrailError> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(messages) = body.get("messages") {
        let Some(arr) = messages.as_array() else {
            return Err(GuardrailError::InputUnsupported {
                reason: "`messages` must be an array".to_string(),
            });
        };
        for msg in arr {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            if role != "user" {
                continue;
            }
            match msg.get("content") {
                Some(Value::String(s)) => {
                    if !s.trim().is_empty() {
                        parts.push(s.clone());
                    }
                }
                Some(Value::Array(blocks)) => {
                    for blk in blocks {
                        let ty = blk.get("type").and_then(Value::as_str).unwrap_or("");
                        if ty != "text" {
                            return Err(GuardrailError::InputUnsupported {
                                reason: format!(
                                    "non-text user content block `{ty}` is unsupported while input guardrails are enabled"
                                ),
                            });
                        }
                        if let Some(t) = blk.get("text").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                parts.push(t.to_string());
                            }
                        }
                    }
                }
                _ => {
                    return Err(GuardrailError::InputUnsupported {
                        reason: "malformed user message content".to_string(),
                    });
                }
            }
        }
    } else if let Some(input) = body.get("input") {
        match input {
            Value::String(s) => {
                if !s.trim().is_empty() {
                    parts.push(s.clone());
                }
            }
            Value::Array(items) => {
                for item in items {
                    let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                    if role != "user" {
                        continue;
                    }
                    match item.get("content") {
                        Some(Value::String(s)) => {
                            if !s.trim().is_empty() {
                                parts.push(s.clone());
                            }
                        }
                        Some(Value::Array(blocks)) => {
                            for blk in blocks {
                                let ty = blk.get("type").and_then(Value::as_str).unwrap_or("");
                                if ty != "input_text" && ty != "text" {
                                    return Err(GuardrailError::InputUnsupported {
                                        reason: format!(
                                            "non-text responses block `{ty}` unsupported while guardrails enabled"
                                        ),
                                    });
                                }
                                if let Some(t) = blk.get("text").and_then(Value::as_str) {
                                    if !t.trim().is_empty() {
                                        parts.push(t.to_string());
                                    }
                                }
                            }
                        }
                        _ => {
                            return Err(GuardrailError::InputUnsupported {
                                reason: "malformed responses input block".to_string(),
                            });
                        }
                    }
                }
            }
            _ => {
                return Err(GuardrailError::InputUnsupported {
                    reason: "`input` must be string or array".to_string(),
                });
            }
        }
    }

    if parts.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parts.join("\n")))
    }
}

/// Evaluates a raw guardrail response against `original_input` fail-closed.
pub fn verify_guardrail_verdict(
    original_input: &str,
    resp: &GuardrailCheckResponse,
) -> Result<(), GuardrailError> {
    match resp.status.trim().to_ascii_lowercase().as_str() {
        "passed" => match resp.content.as_deref() {
            Some(returned) if returned == original_input => Ok(()),
            _ => Err(GuardrailError::Unavailable {
                reason: "guardrail passed response omitted or altered original text (fail-closed)"
                    .to_string(),
            }),
        },
        "blocked" => Err(GuardrailError::Blocked {
            reason: resp
                .reason
                .clone()
                .unwrap_or_else(|| "request blocked by input preflight guardrail".to_string()),
        }),
        "modified" => Err(GuardrailError::Unavailable {
            reason: "guardrail returned `modified` status; fail-closed without forwarding"
                .to_string(),
        }),
        other => Err(GuardrailError::Unavailable {
            reason: format!("unrecognized guardrail check status `{other}`"),
        }),
    }
}

/// Public status snapshot of [`InputGuardrailPreflight`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputGuardrailStatus {
    pub enabled: bool,
    pub service_running: bool,
    pub fail_closed_active: bool,
    pub service_url: String,
    pub safety_model: String,
    pub last_probe_ok: bool,
}

/// Thread-safe fail-closed input guardrail controller mounted on Fabushi Gateway / ServerOps.
pub struct InputGuardrailPreflight {
    config: RwLock<InputGuardrailConfig>,
    last_probe_ok: RwLock<bool>,
}

impl Default for InputGuardrailPreflight {
    fn default() -> Self {
        Self::new(InputGuardrailConfig::default())
    }
}

impl InputGuardrailPreflight {
    pub fn new(config: InputGuardrailConfig) -> Self {
        Self {
            config: RwLock::new(config),
            last_probe_ok: RwLock::new(false),
        }
    }

    pub fn status(&self) -> InputGuardrailStatus {
        let cfg = self.config.read();
        let last_probe_ok = *self.last_probe_ok.read();
        InputGuardrailStatus {
            enabled: cfg.enabled,
            service_running: cfg.service_running,
            fail_closed_active: cfg.enabled && !cfg.service_running,
            service_url: cfg.service_url.clone(),
            safety_model: cfg.safety_model.clone(),
            last_probe_ok,
        }
    }

    /// Updates configuration after validating loop-prevention & loopback invariants.
    pub fn configure(&self, cfg: InputGuardrailConfig) -> Result<(), GuardrailError> {
        cfg.validate()?;
        *self.config.write() = cfg;
        Ok(())
    }

    /// Stops the guardrail service while DELIBERATELY retaining `enabled` so active policies
    /// fail closed (`503`) until restarted or explicitly disabled.
    pub fn stop_service_keep_policy(&self) {
        self.config.write().service_running = false;
        *self.last_probe_ok.write() = false;
    }

    /// Explicitly disables preflight checks (bypassing checks without changing service state).
    pub fn disable_checks(&self) {
        self.config.write().enabled = false;
    }

    /// Deep-probes the guardrail service using a real benign `"Hello"` check before enabling.
    pub async fn enable_after_deep_probe<F, Fut>(&self, evaluator: F) -> Result<(), GuardrailError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<GuardrailCheckResponse, GuardrailError>>,
    {
        self.config.read().validate()?;
        let probe_text = "Hello".to_string();
        let resp = evaluator(probe_text.clone()).await?;
        verify_guardrail_verdict(&probe_text, &resp)?;
        {
            let mut cfg = self.config.write();
            cfg.service_running = true;
            cfg.enabled = true;
        }
        *self.last_probe_ok.write() = true;
        Ok(())
    }

    /// Evaluates a request body using an injected evaluator (or HTTP `/v1/checks` with redirects off).
    pub async fn check_request_with<F, Fut>(
        &self,
        body: &Value,
        evaluator: F,
    ) -> Result<(), GuardrailError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<GuardrailCheckResponse, GuardrailError>>,
    {
        let cfg = self.config.read().clone();
        if !cfg.enabled {
            return Ok(());
        }
        let Some(user_text) = extract_text_only_user_input(body)? else {
            return Ok(());
        };
        if !cfg.service_running {
            return Err(GuardrailError::Unavailable {
                reason: "input guardrail is enabled but service is stopped (fail-closed)"
                    .to_string(),
            });
        }
        let resp = evaluator(user_text.clone()).await?;
        verify_guardrail_verdict(&user_text, &resp)
    }

    /// Executes an HTTP `POST <service_url>/v1/checks` call with redirects disabled and 1 MiB cap.
    pub async fn call_http_check(&self, user_text: &str) -> Result<GuardrailCheckResponse, GuardrailError> {
        let cfg = self.config.read().clone();
        cfg.validate()?;
        let url = format!("{}/v1/checks", cfg.service_url.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .redirect(RedirectPolicy::none())
            .no_proxy()
            .timeout(Duration::from_secs(cfg.timeout_secs.clamp(1, 60)))
            .build()
            .map_err(|e| GuardrailError::Unavailable {
                reason: e.to_string(),
            })?;
        let mut resp = client
            .post(&url)
            .json(&json!({ "input": user_text, "model": cfg.safety_model }))
            .send()
            .await
            .map_err(|e| GuardrailError::Unavailable {
                reason: e.to_string(),
            })?;
        if resp.status().as_u16() != 200 {
            return Err(GuardrailError::Unavailable {
                reason: format!("guardrail service returned HTTP {}", resp.status().as_u16()),
            });
        }
        let bytes = read_body_bounded(&mut resp, MAX_GUARDRAIL_RESPONSE_BYTES)
            .await
            .map_err(|e| GuardrailError::Unavailable {
                reason: e.to_string(),
            })?;
        serde_json::from_slice(&bytes).map_err(|e| GuardrailError::Unavailable {
            reason: format!("invalid guardrail JSON: {e}"),
        })
    }
}

/// Atomic dual-snapshot credential store that keeps the last working immutable snapshot alive
/// whenever a config reload fails to unlock the OS keyring (`credential_reload_pending = true`).
pub struct DualSnapshotCredentialStore<T: Clone + Send + Sync> {
    active: RwLock<Arc<T>>,
    pending_error: RwLock<Option<String>>,
}

impl<T: Clone + Send + Sync> DualSnapshotCredentialStore<T> {
    pub fn new(initial: T) -> Self {
        Self {
            active: RwLock::new(Arc::new(initial)),
            pending_error: RwLock::new(None),
        }
    }

    pub fn active_snapshot(&self) -> Arc<T> {
        Arc::clone(&self.active.read())
    }

    pub fn credential_reload_pending(&self) -> bool {
        self.pending_error.read().is_some()
    }

    pub fn pending_error(&self) -> Option<String> {
        self.pending_error.read().clone()
    }

    /// Attempts to build and atomically publish a new snapshot. On error, retains the active
    /// working snapshot untouched and records `pending_error`.
    pub fn try_reload<F>(&self, loader: F) -> Result<Arc<T>, String>
    where
        F: FnOnce() -> Result<T, String>,
    {
        match loader() {
            Ok(next) => {
                let arc = Arc::new(next);
                *self.active.write() = Arc::clone(&arc);
                *self.pending_error.write() = None;
                Ok(arc)
            }
            Err(err) => {
                *self.pending_error.write() = Some(err.clone());
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fail_closed_guardrail_enforces_400_403_503_and_stop_retention() {
        let g = InputGuardrailPreflight::default();
        assert!(g
            .configure(InputGuardrailConfig {
                enabled: false,
                service_running: false,
                service_url: "http://127.0.0.1:8000".into(),
                safety_model_endpoint: "http://127.0.0.1:8090/v1".into(),
                safety_model: "safety-1".into(),
                timeout_secs: 5,
            })
            .is_err());

        g.configure(InputGuardrailConfig {
            enabled: false,
            service_running: false,
            service_url: "http://127.0.0.1:8000".into(),
            safety_model_endpoint: "https://api.example.com/v1".into(),
            safety_model: "safety-1".into(),
            timeout_secs: 5,
        })
        .unwrap();

        g.enable_after_deep_probe(|input| async move {
            Ok(GuardrailCheckResponse {
                status: "passed".into(),
                content: Some(input),
                reason: None,
            })
        })
        .await
        .unwrap();
        assert!(g.status().enabled && g.status().service_running);

        // Non-text user content -> HTTP 400.
        let err400 = g
            .check_request_with(
                &json!({"messages": [{"role": "user", "content": [{"type": "image_url"}]}]}),
                |_| async { unreachable!() },
            )
            .await
            .unwrap_err();
        assert_eq!(err400.http_status_code(), 400);

        // Blocked -> HTTP 403.
        let err403 = g
            .check_request_with(
                &json!({"messages": [{"role": "user", "content": "unsafe"}]}),
                |_| async {
                    Ok(GuardrailCheckResponse {
                        status: "blocked".into(),
                        content: None,
                        reason: Some("policy".into()),
                    })
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err403.http_status_code(), 403);

        // Tampered passed content OR modified -> HTTP 503 fail-closed.
        let err503 = g
            .check_request_with(
                &json!({"messages": [{"role": "user", "content": "hello"}]}),
                |_| async {
                    Ok(GuardrailCheckResponse {
                        status: "passed".into(),
                        content: Some("rewritten".into()),
                        reason: None,
                    })
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err503.http_status_code(), 503);

        // Tool continuation without user role passes without invoking guardrail.
        assert!(g
            .check_request_with(
                &json!({"messages": [{"role": "tool", "content": "ok"}]}),
                |_| async { unreachable!() },
            )
            .await
            .is_ok());

        // Stop leaves enabled=true -> fails closed with 503 until explicit disable!
        g.stop_service_keep_policy();
        assert!(g.status().fail_closed_active);
        let stopped_err = g
            .check_request_with(
                &json!({"messages": [{"role": "user", "content": "hi"}]}),
                |_| async { unreachable!() },
            )
            .await
            .unwrap_err();
        assert_eq!(stopped_err.http_status_code(), 503);

        g.disable_checks();
        assert!(g
            .check_request_with(
                &json!({"messages": [{"role": "user", "content": "hi"}]}),
                |_| async { unreachable!() },
            )
            .await
            .is_ok());
    }

    #[test]
    fn dual_snapshot_preserves_working_credentials_on_reload_error() {
        let store = DualSnapshotCredentialStore::new("v1-key".to_string());
        assert!(!store.credential_reload_pending());
        assert!(store.try_reload(|| Err("keyring locked".into())).is_err());
        assert_eq!(store.active_snapshot().as_str(), "v1-key");
        assert!(store.credential_reload_pending());
        store.try_reload(|| Ok("v2-key".into())).unwrap();
        assert_eq!(store.active_snapshot().as_str(), "v2-key");
        assert!(!store.credential_reload_pending());
        assert!(try_local_probe_response(GATEWAY_PROBE_MODEL_ALIAS).is_some());
    }
}
