//! Unified OpenCode v2 integration/method/form schemas, PKCE S256 & OAuth state,
//! paste-redirect fallback validation, cancelable loopback HTTP callback server,
//! `OAuthAttemptManager` (with 10m TTL, 30s scrubber, 1m terminal retention, and
//! command-auth subprocess streaming), and OpenCode `auth export/import` + legacy
//! `auth.json` parsing.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use url::Url;

pub const DEFAULT_ATTEMPT_TTL_MS: i64 = 10 * 60 * 1_000; // 10 minutes
pub const SCRUB_INTERVAL_MS: u64 = 30_000; // 30 seconds
pub const TERMINAL_RETENTION_MS: i64 = 60_000; // 1 minute

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectMethodKind {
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
pub enum OAuthMode {
    Auto,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    Credential,
    Env,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFieldType {
    Text,
    Secret,
    Select,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FormPredicate {
    Equals { field: String, value: Value },
    NotEquals { field: String, value: Value },
    In { field: String, values: Vec<Value> },
    Present { field: String },
    All { predicates: Vec<FormPredicate> },
    Any { predicates: Vec<FormPredicate> },
}

impl FormPredicate {
    pub fn evaluate(&self, answers: &BTreeMap<String, Value>) -> bool {
        match self {
            Self::Equals { field, value } => answers.get(field) == Some(value),
            Self::NotEquals { field, value } => answers.get(field) != Some(value),
            Self::In { field, values } => answers
                .get(field)
                .is_some_and(|actual| values.iter().any(|candidate| candidate == actual)),
            Self::Present { field } => answers.get(field).is_some_and(value_is_present),
            Self::All { predicates } => predicates.iter().all(|p| p.evaluate(answers)),
            Self::Any { predicates } => predicates.iter().any(|p| p.evaluate(answers)),
        }
    }
}

fn value_is_present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub field_type: FormFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<FormOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<FormPredicate>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormValidationError {
    #[error("missing required field '{field}'")]
    MissingRequired { field: String },
    #[error("invalid value for field '{field}': {detail}")]
    InvalidValue { field: String, detail: String },
}

/// Validates dynamic form answers against `fields`:
/// - Fills `default_value` for omitted active fields (first seeding defaults of
///   unconditional fields so `when` predicates observe effective values).
/// - Evaluates each field's `when` predicate; inactive fields are omitted from the output.
/// - Enforces `required`, `Select` membership, and `Boolean` typing on active fields.
pub fn validate_form_answers(
    fields: &[FormField],
    answers: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, FormValidationError> {
    let mut effective = answers.clone();
    for field in fields {
        if field.when.is_none()
            && !effective.get(&field.id).is_some_and(value_is_present)
            && let Some(ref def) = field.default_value
        {
            effective.insert(field.id.clone(), def.clone());
        }
    }

    let mut validated = BTreeMap::new();
    for field in fields {
        let active = field
            .when
            .as_ref()
            .is_none_or(|pred| pred.evaluate(&effective));
        if !active {
            continue;
        }

        let val = match effective.get(&field.id) {
            Some(v) if value_is_present(v) => Some(v.clone()),
            _ => field.default_value.clone().filter(value_is_present),
        };

        let Some(value) = val else {
            if field.required {
                return Err(FormValidationError::MissingRequired {
                    field: field.id.clone(),
                });
            }
            continue;
        };

        match field.field_type {
            FormFieldType::Text | FormFieldType::Secret => {
                if !value.is_string() {
                    return Err(FormValidationError::InvalidValue {
                        field: field.id.clone(),
                        detail: "expected string value".to_string(),
                    });
                }
            }
            FormFieldType::Boolean => {
                if !value.is_boolean() {
                    return Err(FormValidationError::InvalidValue {
                        field: field.id.clone(),
                        detail: "expected boolean value".to_string(),
                    });
                }
            }
            FormFieldType::Select => {
                let Some(s) = value.as_str() else {
                    return Err(FormValidationError::InvalidValue {
                        field: field.id.clone(),
                        detail: "expected string option value".to_string(),
                    });
                };
                if !field.options.is_empty() && !field.options.iter().any(|o| o.value == s) {
                    return Err(FormValidationError::InvalidValue {
                        field: field.id.clone(),
                        detail: format!("'{s}' is not one of the allowed options"),
                    });
                }
            }
        }

        effective.insert(field.id.clone(), value.clone());
        validated.insert(field.id.clone(), value);
    }

    Ok(validated)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectMethod {
    pub id: String,
    pub kind: ConnectMethodKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OAuthMode>,
    #[serde(default)]
    pub paste: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FormField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationConnection {
    pub kind: ConnectionKind,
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
pub struct IntegrationInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub popular: bool,
    #[serde(default)]
    pub methods: Vec<ConnectMethod>,
    #[serde(default)]
    pub connections: Vec<IntegrationConnection>,
}

#[derive(Debug, thiserror::Error)]
pub enum OAuthFlowError {
    #[error("entropy generation failed: {0}")]
    Entropy(String),
    #[error("loopback listener bind failed: {0}")]
    LoopbackBind(String),
}

/// RFC 7636 PKCE S256 verifier + challenge pair.
#[derive(Clone, PartialEq, Eq)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub method: &'static str,
}

impl std::fmt::Debug for PkceChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PkceChallenge")
            .field("verifier", &"[REDACTED]")
            .field("challenge", &self.challenge)
            .field("method", &self.method)
            .finish()
    }
}

impl PkceChallenge {
    /// Generates 32+ cryptographically random bytes encoded as base64url no-pad (43 chars)
    /// and its SHA-256 base64url challenge.
    pub fn generate() -> Result<Self, OAuthFlowError> {
        let mut bytes = [0u8; 48];
        getrandom::getrandom(&mut bytes)
            .map_err(|e| OAuthFlowError::Entropy(format!("getrandom PKCE failed: {e}")))?;
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        Ok(Self::from_verifier(verifier))
    }

    pub fn from_verifier(verifier: impl Into<String>) -> Self {
        let verifier = verifier.into();
        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(digest);
        Self {
            verifier,
            challenge,
            method: "S256",
        }
    }
}

/// Generates a 24-byte cryptographically random OAuth `state` parameter (base64url no-pad).
pub fn generate_oauth_state() -> Result<String, OAuthFlowError> {
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| OAuthFlowError::Entropy(format!("getrandom state failed: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Result of validating a pasted OAuth redirect URL via [`OAuthRedirect::validate_pasted`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PastedRedirectOutcome {
    Code(String),
    ImplicitToken {
        access_token: String,
        expires_in: Option<u64>,
        token_type: Option<String>,
    },
    ProviderError {
        error: String,
        description: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasteValidationError {
    #[error("pasted value is not a valid URL: {0}")]
    InvalidUrl(String),
    #[error("redirect URL is missing required 'state' parameter")]
    MissingState,
    #[error("redirect URL 'state' does not match pending OAuth attempt")]
    StateMismatch,
    #[error("redirect URL contains neither 'code', 'access_token', nor 'error'")]
    MissingCodeOrError,
}

/// OpenCode paste-redirect validator for remote / SSH / container OAuth flows.
pub struct OAuthRedirect;

impl OAuthRedirect {
    /// Validates a full pasted redirect URL against `expected_state`.
    /// Inspects query parameters first and falls back to URL fragment parameters
    /// (for implicit grant providers like DigitalOcean).
    pub fn validate_pasted(
        pasted_url: &str,
        expected_state: &str,
    ) -> Result<PastedRedirectOutcome, PasteValidationError> {
        let parsed = Url::parse(pasted_url.trim())
            .map_err(|e| PasteValidationError::InvalidUrl(e.to_string()))?;

        let mut params: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        if let Some(frag) = parsed.fragment() {
            let frag_trimmed = frag.trim_start_matches(['?', '#']);
            for (k, v) in url::form_urlencoded::parse(frag_trimmed.as_bytes()) {
                params.entry(k.into_owned()).or_insert_with(|| v.into_owned());
            }
        }

        let Some(state) = params
            .get("state")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        else {
            return Err(PasteValidationError::MissingState);
        };
        if !constant_time_eq(state.as_bytes(), expected_state.trim().as_bytes()) {
            return Err(PasteValidationError::StateMismatch);
        }

        if let Some(err) = params
            .get("error")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let description = params
                .get("error_description")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Ok(PastedRedirectOutcome::ProviderError {
                error: err.to_string(),
                description,
            });
        }

        if let Some(code) = params
            .get("code")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return Ok(PastedRedirectOutcome::Code(code.to_string()));
        }

        if let Some(access_token) = params
            .get("access_token")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let expires_in = params
                .get("expires_in")
                .and_then(|s| s.trim().parse::<u64>().ok());
            let token_type = params
                .get("token_type")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Ok(PastedRedirectOutcome::ImplicitToken {
                access_token: access_token.to_string(),
                expires_in,
                token_type,
            });
        }

        Err(PasteValidationError::MissingCodeOrError)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Pending,
    Complete,
    Failed,
    Expired,
}

impl AttemptState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Failed | Self::Expired)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptTime {
    pub created: i64,
    pub expires: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptStatus {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub status: AttemptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    pub time: AttemptTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthAttempt {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub url: String,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    pub mode: OAuthMode,
    pub paste: bool,
    pub time: AttemptTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAttempt {
    pub attempt_id: String,
    pub integration_id: String,
    pub method_id: String,
    pub status: AttemptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub time: AttemptTime,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttemptError {
    #[error("attempt '{0}' not found")]
    NotFound(String),
    #[error("attempt '{0}' is no longer pending (status: {1:?})")]
    NotPending(String, AttemptState),
    #[error("invalid pasted redirect URL: {0}")]
    InvalidPaste(#[from] PasteValidationError),
    #[error("authorization code cannot be empty")]
    EmptyCode,
    #[error("attempt does not support manual completion")]
    CompletionUnsupported,
    #[error("command execution error: {0}")]
    CommandError(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackCallbackPayload {
    pub outcome: PastedRedirectOutcome,
    pub client_id: Option<String>,
    pub raw_params: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct LoopbackBindOptions {
    pub preferred_port: Option<u16>,
    pub fallback_port: Option<u16>,
    pub callback_path: String,
    pub cancel_existing_on_busy: bool,
    pub max_retries: usize,
    pub retry_delay_ms: u64,
    pub enable_fragment_bootstrap: bool,
}

impl Default for LoopbackBindOptions {
    fn default() -> Self {
        Self {
            preferred_port: None,
            fallback_port: None,
            callback_path: "/auth/callback".to_string(),
            cancel_existing_on_busy: false,
            max_retries: 1,
            retry_delay_ms: 150,
            enable_fragment_bootstrap: false,
        }
    }
}

pub struct LoopbackServerHandle {
    pub local_addr: SocketAddr,
    pub redirect_uri: String,
    cancel_tx: Option<oneshot::Sender<()>>,
    pub callback_rx: Option<oneshot::Receiver<LoopbackCallbackPayload>>,
}

impl LoopbackServerHandle {
    pub fn cancel(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }

    pub fn take_cancel_sender(&mut self) -> Option<oneshot::Sender<()>> {
        self.cancel_tx.take()
    }
}

struct LoopbackRouterState {
    expected_state: String,
    callback_tx: parking_lot::Mutex<Option<oneshot::Sender<LoopbackCallbackPayload>>>,
    shutdown_tx: parking_lot::Mutex<Option<oneshot::Sender<()>>>,
    enable_fragment_bootstrap: bool,
    callback_path: String,
}

async fn bind_loopback_with_takeover(
    port: u16,
    cancel_existing: bool,
    max_retries: usize,
    retry_delay_ms: u64,
) -> std::io::Result<TcpListener> {
    let addr = format!("127.0.0.1:{port}");
    match TcpListener::bind(&addr).await {
        Ok(listener) => return Ok(listener),
        Err(first_err) if port == 0 || !cancel_existing => return Err(first_err),
        Err(_) => {}
    }

    // Attempt graceful takeover by calling GET http://127.0.0.1:<port>/cancel (2s timeout).
    if let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
    {
        let _ = client
            .get(format!("http://127.0.0.1:{port}/cancel"))
            .send()
            .await;
    }

    let attempts = max_retries.max(1);
    let mut last_err = None;
    for _ in 0..attempts {
        match TcpListener::bind(&addr).await {
            Ok(listener) => return Ok(listener),
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(retry_delay_ms)).await;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("port {port} in use"))
    }))
}

/// Starts a real cancelable HTTP loopback callback server on `127.0.0.1`.
/// Supports ephemeral port binding (`None` / `0`), fixed port with `/cancel` takeover +
/// fallback port (for Codex `1455 -> 1457`), clean HTML confirmation page, and immediate
/// teardown when cancelled.
pub async fn start_loopback_listener(
    expected_state: String,
    options: LoopbackBindOptions,
) -> Result<LoopbackServerHandle, OAuthFlowError> {
    let primary_port = options.preferred_port.unwrap_or(0);
    let listener = match bind_loopback_with_takeover(
        primary_port,
        options.cancel_existing_on_busy,
        options.max_retries,
        options.retry_delay_ms,
    )
    .await
    {
        Ok(l) => l,
        Err(primary_err) => {
            if let Some(fb) = options.fallback_port {
                bind_loopback_with_takeover(
                    fb,
                    options.cancel_existing_on_busy,
                    options.max_retries,
                    options.retry_delay_ms,
                )
                .await
                .map_err(|fb_err| {
                    OAuthFlowError::LoopbackBind(format!(
                        "ports {primary_port} ({primary_err}) and {fb} ({fb_err}) unavailable; \
                         switch to headless device code or paste-redirect fallback"
                    ))
                })?
            } else {
                return Err(OAuthFlowError::LoopbackBind(format!(
                    "failed binding 127.0.0.1:{primary_port}: {primary_err}"
                )));
            }
        }
    };

    let local_addr = listener
        .local_addr()
        .map_err(|e| OAuthFlowError::LoopbackBind(e.to_string()))?;
    let callback_path = if options.callback_path.starts_with('/') {
        options.callback_path.clone()
    } else {
        format!("/{}", options.callback_path)
    };
    let redirect_uri = format!("http://127.0.0.1:{}{}", local_addr.port(), callback_path);

    let (callback_tx, callback_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (external_cancel_tx, external_cancel_rx) = oneshot::channel::<()>();

    let router_state = Arc::new(LoopbackRouterState {
        expected_state,
        callback_tx: parking_lot::Mutex::new(Some(callback_tx)),
        shutdown_tx: parking_lot::Mutex::new(Some(shutdown_tx)),
        enable_fragment_bootstrap: options.enable_fragment_bootstrap,
        callback_path: callback_path.clone(),
    });

    let app = Router::new()
        .route(&callback_path, get(handle_loopback_callback))
        .route("/cancel", get(handle_loopback_cancel))
        .with_state(router_state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                tokio::select! {
                    _ = shutdown_rx => {}
                    _ = external_cancel_rx => {}
                }
            })
            .await;
    });

    Ok(LoopbackServerHandle {
        local_addr,
        redirect_uri,
        cancel_tx: Some(external_cancel_tx),
        callback_rx: Some(callback_rx),
    })
}

async fn handle_loopback_cancel(
    State(state): State<Arc<LoopbackRouterState>>,
) -> (StatusCode, Html<&'static str>) {
    if let Some(tx) = state.shutdown_tx.lock().take() {
        let _ = tx.send(());
    }
    (
        StatusCode::OK,
        Html("<!doctype html><html><body><p>OAuth listener cancelled.</p></body></html>"),
    )
}

async fn handle_loopback_callback(
    State(state): State<Arc<LoopbackRouterState>>,
    Query(params): Query<BTreeMap<String, String>>,
) -> (StatusCode, Html<String>) {
    if params.is_empty() && state.enable_fragment_bootstrap {
        let html = format!(
            "<!doctype html><html><body><p>Completing sign-in...</p><script>\
             if(window.location.hash){{var q=window.location.hash.slice(1);\
             window.location.replace('{}?'+q);}}\
             </script></body></html>",
            state.callback_path
        );
        return (StatusCode::OK, Html(html));
    }

    let Some(got_state) = params.get("state").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Html("<!doctype html><html><body><h3>Missing state parameter.</h3></body></html>".to_string()),
        );
    };

    if !constant_time_eq(got_state.as_bytes(), state.expected_state.as_bytes()) {
        return (
            StatusCode::BAD_REQUEST,
            Html("<!doctype html><html><body><h3>OAuth state mismatch.</h3></body></html>".to_string()),
        );
    }

    let outcome = if let Some(err) = params.get("error").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        PastedRedirectOutcome::ProviderError {
            error: err.to_string(),
            description: params
                .get("error_description")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    } else if let Some(code) = params.get("code").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        PastedRedirectOutcome::Code(code.to_string())
    } else if let Some(tok) = params
        .get("access_token")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        PastedRedirectOutcome::ImplicitToken {
            access_token: tok.to_string(),
            expires_in: params.get("expires_in").and_then(|s| s.trim().parse().ok()),
            token_type: params
                .get("token_type")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Html("<!doctype html><html><body><h3>Missing authorization code or error.</h3></body></html>".to_string()),
        );
    };

    let client_id = params
        .get("client_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let is_provider_err = matches!(outcome, PastedRedirectOutcome::ProviderError { .. });

    if let Some(tx) = state.callback_tx.lock().take() {
        let _ = tx.send(LoopbackCallbackPayload {
            outcome,
            client_id,
            raw_params: params,
        });
    }
    if let Some(tx) = state.shutdown_tx.lock().take() {
        let _ = tx.send(());
    }

    if is_provider_err {
        (
            StatusCode::OK,
            Html(
                "<!doctype html><html><body><h2>Authorization declined</h2>\
                 <p>You may close this window and return to the application.</p></body></html>"
                    .to_string(),
            ),
        )
    } else {
        (
            StatusCode::OK,
            Html(
                "<!doctype html><html><body><h2>Sign-in complete</h2>\
                 <p>Authorization received. You may close this window and return to the application.</p>\
                 </body></html>"
                    .to_string(),
            ),
        )
    }
}

#[derive(Debug, Clone)]
pub struct OAuthAttemptRegistration {
    pub attempt_id: Option<String>,
    pub user_id: Option<u64>,
    pub integration_id: String,
    pub method_id: String,
    pub url: String,
    pub instructions: String,
    pub user_code: Option<String>,
    pub mode: OAuthMode,
    pub paste: bool,
    pub expected_state: String,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub metadata: BTreeMap<String, Value>,
    pub ttl_ms: Option<i64>,
}

struct StoredOAuthAttempt {
    public: OAuthAttempt,
    user_id: Option<u64>,
    status: AttemptState,
    message: Option<String>,
    credential_id: Option<String>,
    expected_state: String,
    pkce_verifier: Option<String>,
    redirect_uri: Option<String>,
    listener_cancel: Option<oneshot::Sender<()>>,
    completed_outcome: Option<PastedRedirectOutcome>,
    callback_client_id: Option<String>,
    terminal_at_ms: Option<i64>,
    metadata: BTreeMap<String, Value>,
}

impl StoredOAuthAttempt {
    fn to_status(&self) -> AttemptStatus {
        AttemptStatus {
            attempt_id: self.public.attempt_id.clone(),
            integration_id: self.public.integration_id.clone(),
            method_id: self.public.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            credential_id: self.credential_id.clone(),
            time: self.public.time,
        }
    }

    fn teardown_listener(&mut self) {
        if let Some(tx) = self.listener_cancel.take() {
            let _ = tx.send(());
        }
    }
}

struct StoredCommandAttempt {
    attempt_id: String,
    integration_id: String,
    method_id: String,
    status: AttemptState,
    message: Option<String>,
    credential_id: Option<String>,
    time: AttemptTime,
    cancel_tx: Option<oneshot::Sender<()>>,
    captured_secret: Option<String>,
    terminal_at_ms: Option<i64>,
}

impl StoredCommandAttempt {
    fn to_public(&self) -> CommandAttempt {
        CommandAttempt {
            attempt_id: self.attempt_id.clone(),
            integration_id: self.integration_id.clone(),
            method_id: self.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            time: self.time,
        }
    }

    fn to_status(&self) -> AttemptStatus {
        AttemptStatus {
            attempt_id: self.attempt_id.clone(),
            integration_id: self.integration_id.clone(),
            method_id: self.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            credential_id: self.credential_id.clone(),
            time: self.time,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OAuthAttemptContextSnapshot {
    pub attempt_id: String,
    pub user_id: Option<u64>,
    pub integration_id: String,
    pub method_id: String,
    pub expected_state: String,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub completed_outcome: Option<PastedRedirectOutcome>,
    pub callback_client_id: Option<String>,
    pub metadata: BTreeMap<String, Value>,
    pub status: AttemptStatus,
}

#[derive(Debug, Clone)]
pub struct CompleteAttemptResult {
    pub status: AttemptStatus,
    pub outcome: PastedRedirectOutcome,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub metadata: BTreeMap<String, Value>,
}

/// Manages pending & recently terminated OAuth and Command connect attempts with
/// 10-minute default TTL, cancelable loopback listeners, 30-second scrubbing,
/// and 1-minute terminal retention.
#[derive(Clone, Default)]
pub struct OAuthAttemptManager {
    oauth_attempts: Arc<RwLock<HashMap<String, StoredOAuthAttempt>>>,
    command_attempts: Arc<RwLock<HashMap<String, StoredCommandAttempt>>>,
}

impl OAuthAttemptManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_oauth_attempt(
        &self,
        reg: OAuthAttemptRegistration,
        now_ms: i64,
        listener_cancel: Option<oneshot::Sender<()>>,
    ) -> OAuthAttempt {
        let attempt_id = reg
            .attempt_id
            .unwrap_or_else(|| format!("att_{}", uuid::Uuid::new_v4().simple()));
        let ttl = reg.ttl_ms.unwrap_or(DEFAULT_ATTEMPT_TTL_MS).max(1_000);
        let time = AttemptTime {
            created: now_ms,
            expires: now_ms.saturating_add(ttl),
        };
        let public = OAuthAttempt {
            attempt_id: attempt_id.clone(),
            integration_id: reg.integration_id,
            method_id: reg.method_id,
            url: reg.url,
            instructions: reg.instructions,
            user_code: reg.user_code,
            mode: reg.mode,
            paste: reg.paste,
            time,
        };
        let stored = StoredOAuthAttempt {
            public: public.clone(),
            user_id: reg.user_id,
            status: AttemptState::Pending,
            message: None,
            credential_id: None,
            expected_state: reg.expected_state,
            pkce_verifier: reg.pkce_verifier,
            redirect_uri: reg.redirect_uri,
            listener_cancel,
            completed_outcome: None,
            callback_client_id: None,
            terminal_at_ms: None,
            metadata: reg.metadata,
        };
        self.oauth_attempts.write().insert(attempt_id, stored);
        public
    }

    /// Registers an OAuth attempt wired to a live [`LoopbackServerHandle`]. When the browser
    /// hits the loopback callback URL, the attempt transitions automatically to `Complete`
    /// (on code/token) or `Failed` (on provider error).
    pub fn register_loopback_oauth_attempt(
        &self,
        mut reg: OAuthAttemptRegistration,
        mut server: LoopbackServerHandle,
        now_ms: i64,
    ) -> OAuthAttempt {
        if reg.redirect_uri.is_none() {
            reg.redirect_uri = Some(server.redirect_uri.clone());
        }
        let cancel_tx = server.take_cancel_sender();
        let callback_rx = server.callback_rx.take();
        let attempt = self.register_oauth_attempt(reg, now_ms, cancel_tx);

        if let Some(rx) = callback_rx {
            let mgr = self.clone();
            let attempt_id = attempt.attempt_id.clone();
            tokio::spawn(async move {
                if let Ok(payload) = rx.await {
                    let settled_at = Utc::now().timestamp_millis();
                    let mut map = mgr.oauth_attempts.write();
                    if let Some(entry) = map.get_mut(&attempt_id)
                        && entry.status == AttemptState::Pending
                    {
                        entry.callback_client_id = payload.client_id;
                        match payload.outcome {
                            PastedRedirectOutcome::ProviderError {
                                ref error,
                                ref description,
                            } => {
                                entry.status = AttemptState::Failed;
                                entry.message = Some(match description {
                                    Some(d) => format!("{error}: {d}"),
                                    None => error.clone(),
                                });
                            }
                            _ => {
                                entry.status = AttemptState::Complete;
                                entry.message = Some("Authorization received".to_string());
                            }
                        }
                        entry.completed_outcome = Some(payload.outcome);
                        entry.terminal_at_ms = Some(settled_at);
                        entry.teardown_listener();
                    }
                }
            });
        }

        attempt
    }

    pub fn oauth_attempt_status(&self, attempt_id: &str) -> Option<AttemptStatus> {
        self.oauth_attempts
            .read()
            .get(attempt_id)
            .map(StoredOAuthAttempt::to_status)
    }

    pub fn oauth_attempt_context(&self, attempt_id: &str) -> Option<OAuthAttemptContextSnapshot> {
        self.oauth_attempts.read().get(attempt_id).map(|entry| {
            OAuthAttemptContextSnapshot {
                attempt_id: entry.public.attempt_id.clone(),
                user_id: entry.user_id,
                integration_id: entry.public.integration_id.clone(),
                method_id: entry.public.method_id.clone(),
                expected_state: entry.expected_state.clone(),
                pkce_verifier: entry.pkce_verifier.clone(),
                redirect_uri: entry.redirect_uri.clone(),
                completed_outcome: entry.completed_outcome.clone(),
                callback_client_id: entry.callback_client_id.clone(),
                metadata: entry.metadata.clone(),
                status: entry.to_status(),
            }
        })
    }

    /// Completes a pending OAuth attempt using a pasted redirect URL (`mode: Auto, paste: true`)
    /// or manual authorization code (`mode: Code`).
    ///
    /// Crucial invariant: when `OAuthRedirect::validate_pasted` fails (e.g. wrong `state` or
    /// non-URL text), returns `Err(AttemptError::InvalidPaste(_))` and leaves the attempt
    /// strictly `Pending` with its loopback listener intact!
    pub fn complete_oauth_attempt_with_paste_or_code(
        &self,
        attempt_id: &str,
        input: &str,
        now_ms: i64,
    ) -> Result<CompleteAttemptResult, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;

        if entry.status != AttemptState::Pending {
            return Err(AttemptError::NotPending(
                attempt_id.to_string(),
                entry.status,
            ));
        }
        if now_ms >= entry.public.time.expires {
            entry.status = AttemptState::Expired;
            entry.message = Some("OAuth attempt expired".to_string());
            entry.terminal_at_ms = Some(now_ms);
            entry.teardown_listener();
            return Err(AttemptError::NotPending(
                attempt_id.to_string(),
                AttemptState::Expired,
            ));
        }

        let trimmed = input.trim();
        let outcome = match entry.public.mode {
            OAuthMode::Auto => {
                if !entry.public.paste {
                    return Err(AttemptError::CompletionUnsupported);
                }
                // Validation error returns early WITHOUT mutating attempt state or listener!
                OAuthRedirect::validate_pasted(trimmed, &entry.expected_state)?
            }
            OAuthMode::Code => {
                if trimmed.is_empty() {
                    return Err(AttemptError::EmptyCode);
                }
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    if entry.expected_state.is_empty() {
                        let parsed = Url::parse(trimmed)
                            .map_err(|e| PasteValidationError::InvalidUrl(e.to_string()))?;
                        let code = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "code")
                            .map(|(_, v)| v.into_owned())
                            .filter(|s| !s.trim().is_empty())
                            .ok_or(PasteValidationError::MissingCodeOrError)?;
                        PastedRedirectOutcome::Code(code)
                    } else {
                        OAuthRedirect::validate_pasted(trimmed, &entry.expected_state)?
                    }
                } else {
                    PastedRedirectOutcome::Code(trimmed.to_string())
                }
            }
        };

        // Extract optional client_id from pasted URL (ChatGPT reconnect verification).
        if let Ok(parsed) = Url::parse(trimmed)
            && let Some((_, cid)) = parsed.query_pairs().find(|(k, _)| k == "client_id")
            && !cid.trim().is_empty()
        {
            entry.callback_client_id = Some(cid.into_owned());
        }

        match &outcome {
            PastedRedirectOutcome::ProviderError { error, description } => {
                entry.status = AttemptState::Failed;
                entry.message = Some(match description {
                    Some(d) => format!("{error}: {d}"),
                    None => error.clone(),
                });
            }
            PastedRedirectOutcome::Code(_) | PastedRedirectOutcome::ImplicitToken { .. } => {
                entry.status = AttemptState::Complete;
                entry.message = Some("Authorization completed".to_string());
            }
        }

        entry.completed_outcome = Some(outcome.clone());
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();

        Ok(CompleteAttemptResult {
            status: entry.to_status(),
            outcome,
            pkce_verifier: entry.pkce_verifier.clone(),
            redirect_uri: entry.redirect_uri.clone(),
            metadata: entry.metadata.clone(),
        })
    }

    pub fn mark_oauth_attempt_complete(
        &self,
        attempt_id: &str,
        credential_id: Option<String>,
        message: Option<String>,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.status = AttemptState::Complete;
        entry.credential_id = credential_id;
        entry.message = message.or_else(|| Some("Connected".to_string()));
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();
        Ok(entry.to_status())
    }

    pub fn fail_oauth_attempt(
        &self,
        attempt_id: &str,
        message: impl Into<String>,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.status = AttemptState::Failed;
        entry.message = Some(message.into());
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();
        Ok(entry.to_status())
    }

    pub fn cancel_oauth_attempt(
        &self,
        attempt_id: &str,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.teardown_listener();
        if entry.status == AttemptState::Pending {
            entry.status = AttemptState::Failed;
            entry.message = Some("Cancelled".to_string());
            entry.terminal_at_ms = Some(now_ms);
        }
        Ok(entry.to_status())
    }
}

impl OAuthAttemptManager {
    /// Spawns a real OS subprocess for `ConnectMethodKind::Command`:
    /// - `Stdio::null()` stdin
    /// - Streams stderr lines incrementally into `status.message`
    /// - Captures trimmed stdout on exit 0 as the resulting secret key
    /// - Immediately kills the child process on [`Self::cancel_command_attempt`] or expiration
    pub fn start_command_attempt(
        &self,
        integration_id: impl Into<String>,
        method_id: impl Into<String>,
        command: &[String],
        env_overrides: &BTreeMap<String, String>,
        now_ms: i64,
        ttl_ms: Option<i64>,
    ) -> Result<CommandAttempt, AttemptError> {
        let Some((program, args)) = command.split_first() else {
            return Err(AttemptError::CommandError(
                "auth command cannot be empty".to_string(),
            ));
        };
        if program.trim().is_empty() {
            return Err(AttemptError::CommandError(
                "auth command program cannot be empty".to_string(),
            ));
        }

        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in env_overrides {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| AttemptError::CommandError(format!("failed spawning '{program}': {e}")))?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let attempt_id = format!("cmd_{}", uuid::Uuid::new_v4().simple());
        let ttl = ttl_ms.unwrap_or(DEFAULT_ATTEMPT_TTL_MS).max(1_000);
        let time = AttemptTime {
            created: now_ms,
            expires: now_ms.saturating_add(ttl),
        };
        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();

        let stored = StoredCommandAttempt {
            attempt_id: attempt_id.clone(),
            integration_id: integration_id.into(),
            method_id: method_id.into(),
            status: AttemptState::Pending,
            message: Some("Running authentication command...".to_string()),
            credential_id: None,
            time,
            cancel_tx: Some(cancel_tx),
            captured_secret: None,
            terminal_at_ms: None,
        };
        let public = stored.to_public();
        self.command_attempts
            .write()
            .insert(attempt_id.clone(), stored);

        let mgr = self.clone();
        let aid = attempt_id.clone();
        tokio::spawn(async move {
            let mgr_err = mgr.clone();
            let aid_err = aid.clone();
            let stderr_task = tokio::spawn(async move {
                let mut last_line = None;
                if let Some(err_stream) = stderr_pipe {
                    let mut lines = BufReader::new(err_stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let trimmed = line.trim().to_string();
                        if !trimmed.is_empty() {
                            last_line = Some(trimmed.clone());
                            if let Some(entry) = mgr_err.command_attempts.write().get_mut(&aid_err)
                                && entry.status == AttemptState::Pending
                            {
                                entry.message = Some(trimmed);
                            }
                        }
                    }
                }
                last_line
            });

            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut out_stream) = stdout_pipe {
                    let _ = out_stream.read_to_end(&mut buf).await;
                }
                String::from_utf8_lossy(&buf).trim().to_string()
            });

            let outcome = tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    Err("Command attempt cancelled".to_string())
                }
                status_res = child.wait() => {
                    match status_res {
                        Ok(exit) if exit.success() => {
                            let secret = stdout_task.await.unwrap_or_default();
                            if secret.is_empty() {
                                Err("Authentication command exited 0 but emitted empty stdout".to_string())
                            } else {
                                Ok(secret)
                            }
                        }
                        Ok(exit) => {
                            let err_msg = stderr_task.await.ok().flatten();
                            Err(match err_msg {
                                Some(m) => format!("Command exited with {exit}: {m}"),
                                None => format!("Command exited with {exit}"),
                            })
                        }
                        Err(e) => Err(format!("Failed waiting on auth command: {e}")),
                    }
                }
            };

            let finished_at = Utc::now().timestamp_millis();
            let mut map = mgr.command_attempts.write();
            if let Some(entry) = map.get_mut(&aid) {
                entry.cancel_tx.take();
                if entry.status == AttemptState::Pending {
                    match outcome {
                        Ok(secret) => {
                            entry.status = AttemptState::Complete;
                            entry.captured_secret = Some(secret);
                            entry.message = Some("Authentication command completed".to_string());
                        }
                        Err(msg) => {
                            entry.status = AttemptState::Failed;
                            entry.message = Some(msg);
                        }
                    }
                    entry.terminal_at_ms = Some(finished_at);
                }
            }
        });

        Ok(public)
    }

    pub fn command_attempt_status(&self, attempt_id: &str) -> Option<AttemptStatus> {
        self.command_attempts
            .read()
            .get(attempt_id)
            .map(StoredCommandAttempt::to_status)
    }

    pub fn command_attempt_output(&self, attempt_id: &str) -> Option<String> {
        self.command_attempts
            .read()
            .get(attempt_id)
            .and_then(|entry| entry.captured_secret.clone())
    }

    pub fn cancel_command_attempt(
        &self,
        attempt_id: &str,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.command_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        if let Some(tx) = entry.cancel_tx.take() {
            let _ = tx.send(());
        }
        if entry.status == AttemptState::Pending {
            entry.status = AttemptState::Failed;
            entry.message = Some("Cancelled".to_string());
            entry.terminal_at_ms = Some(now_ms);
        }
        Ok(entry.to_status())
    }

    /// Deterministic scrubber:
    /// 1. Transitions expired `Pending` attempts (`now_ms >= expires`) to `Expired`,
    ///    tearing down loopback listeners / killing child commands immediately.
    /// 2. Evicts terminal attempts (`Complete` / `Failed` / `Expired`) whose
    ///    `now_ms - terminal_at_ms >= TERMINAL_RETENTION_MS` (1 minute).
    pub fn scrub_at(&self, now_ms: i64) -> (usize, usize) {
        let mut expired_count = 0usize;
        let mut evicted_count = 0usize;

        {
            let mut map = self.oauth_attempts.write();
            let mut to_remove = Vec::new();
            for (id, entry) in map.iter_mut() {
                if entry.status == AttemptState::Pending && now_ms >= entry.public.time.expires {
                    entry.status = AttemptState::Expired;
                    entry.message = Some("OAuth attempt expired".to_string());
                    entry.terminal_at_ms = Some(now_ms);
                    entry.teardown_listener();
                    expired_count += 1;
                } else if entry.status.is_terminal() {
                    let term_at = entry.terminal_at_ms.unwrap_or(entry.public.time.expires);
                    if now_ms.saturating_sub(term_at) >= TERMINAL_RETENTION_MS {
                        to_remove.push(id.clone());
                    }
                }
            }
            for id in to_remove {
                map.remove(&id);
                evicted_count += 1;
            }
        }

        {
            let mut map = self.command_attempts.write();
            let mut to_remove = Vec::new();
            for (id, entry) in map.iter_mut() {
                if entry.status == AttemptState::Pending && now_ms >= entry.time.expires {
                    entry.status = AttemptState::Expired;
                    entry.message = Some("Command attempt expired".to_string());
                    entry.terminal_at_ms = Some(now_ms);
                    if let Some(tx) = entry.cancel_tx.take() {
                        let _ = tx.send(());
                    }
                    expired_count += 1;
                } else if entry.status.is_terminal() {
                    let term_at = entry.terminal_at_ms.unwrap_or(entry.time.expires);
                    if now_ms.saturating_sub(term_at) >= TERMINAL_RETENTION_MS {
                        to_remove.push(id.clone());
                    }
                }
            }
            for id in to_remove {
                map.remove(&id);
                evicted_count += 1;
            }
        }

        (expired_count, evicted_count)
    }

    /// Spawns a background 30-second scrubber task (`SCRUB_INTERVAL_MS`).
    pub fn spawn_scrubber(&self) -> tokio::task::JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(SCRUB_INTERVAL_MS));
            loop {
                interval.tick().await;
                mgr.scrub_at(Utc::now().timestamp_millis());
            }
        })
    }
}

/// Normalized secret credential payload for OpenCode `auth export/import` and storage.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CredentialValue {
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

impl std::fmt::Debug for CredentialValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OAuth {
                expires_at_ms,
                client_id,
                scopes,
                account_id,
                email,
                dpop_key_pkcs8_b64,
                ..
            } => f
                .debug_struct("CredentialValue::OAuth")
                .field("access_token", &"[REDACTED]")
                .field("refresh_token", &"[REDACTED]")
                .field("expires_at_ms", expires_at_ms)
                .field("client_id", client_id)
                .field("scopes", scopes)
                .field("account_id", account_id)
                .field("email", email)
                .field("has_dpop_key", &dpop_key_pkcs8_b64.is_some())
                .finish(),
            Self::Key { .. } => f
                .debug_struct("CredentialValue::Key")
                .field("api_key", &"[REDACTED]")
                .finish(),
            Self::External {
                method_id,
                settings,
            } => f
                .debug_struct("CredentialValue::External")
                .field("method_id", method_id)
                .field("settings", settings)
                .finish(),
        }
    }
}

impl CredentialValue {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::OAuth { .. } => "oauth",
            Self::Key { .. } => "key",
            Self::External { .. } => "external",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedCredentialRecord {
    pub credential_id: String,
    pub integration_id: String,
    pub label: String,
    pub method_id: String,
    #[serde(default)]
    pub active: bool,
    pub value: CredentialValue,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialsExportPayload {
    pub version: u32,
    pub exported_at_ms: i64,
    #[serde(default)]
    pub credentials: Vec<ExportedCredentialRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegacyImportedCredential {
    pub integration_id: String,
    pub label: String,
    pub method_id: String,
    pub value: CredentialValue,
    pub metadata: BTreeMap<String, Value>,
}

fn json_non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Parses legacy OpenCode `~/.local/share/opencode/auth.json` objects of the form:
/// `{"<provider_id>": { "type": "api" | "oauth" | "wellknown", ... }}`
/// into normalized [`LegacyImportedCredential`] records.
pub fn parse_legacy_opencode_auth_json(raw: &str) -> Result<Vec<LegacyImportedCredential>, String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid legacy auth.json: {e}"))?;
    let Some(obj) = root.as_object() else {
        return Err("legacy auth.json root must be a JSON object".to_string());
    };

    let mut out = Vec::new();
    for (provider_id, entry) in obj {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let entry_type = map
            .get("type")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

        match entry_type.as_str() {
            "api" | "key" => {
                let Some(key) = json_non_empty_str(map.get("key"))
                    .or_else(|| json_non_empty_str(map.get("apiKey")))
                    .or_else(|| json_non_empty_str(map.get("api_key")))
                else {
                    continue;
                };
                out.push(LegacyImportedCredential {
                    integration_id: provider_id.clone(),
                    label: format!("{provider_id} (imported)"),
                    method_id: "key".to_string(),
                    value: CredentialValue::Key { api_key: key },
                    metadata: BTreeMap::new(),
                });
            }
            "oauth" => {
                let Some(access) = json_non_empty_str(map.get("access"))
                    .or_else(|| json_non_empty_str(map.get("access_token")))
                    .or_else(|| json_non_empty_str(map.get("accessToken")))
                else {
                    continue;
                };
                let refresh = json_non_empty_str(map.get("refresh"))
                    .or_else(|| json_non_empty_str(map.get("refresh_token")))
                    .or_else(|| json_non_empty_str(map.get("refreshToken")));
                let expires_at_ms = map
                    .get("expires")
                    .or_else(|| map.get("expiresAt"))
                    .or_else(|| map.get("expires_at_ms"))
                    .and_then(Value::as_i64)
                    .map(|raw_exp| {
                        // Normalize epoch seconds vs milliseconds
                        if raw_exp > 0 && raw_exp < 10_000_000_000 {
                            raw_exp.saturating_mul(1_000)
                        } else {
                            raw_exp
                        }
                    });
                let account_id = json_non_empty_str(map.get("accountId"))
                    .or_else(|| json_non_empty_str(map.get("account_id")));
                let email = json_non_empty_str(map.get("email"));
                let client_id = json_non_empty_str(map.get("clientId"))
                    .or_else(|| json_non_empty_str(map.get("client_id")));
                let mut metadata = BTreeMap::new();
                if let Some(ent) = json_non_empty_str(map.get("enterpriseUrl")) {
                    metadata.insert("enterpriseUrl".to_string(), Value::String(ent));
                }
                let label = email
                    .clone()
                    .or_else(|| account_id.clone())
                    .unwrap_or_else(|| format!("{provider_id} OAuth (imported)"));
                out.push(LegacyImportedCredential {
                    integration_id: provider_id.clone(),
                    label,
                    method_id: "oauth".to_string(),
                    value: CredentialValue::OAuth {
                        access_token: access,
                        refresh_token: refresh,
                        expires_at_ms,
                        client_id,
                        scopes: Vec::new(),
                        account_id,
                        email,
                        dpop_key_pkcs8_b64: None,
                    },
                    metadata,
                });
            }
            "wellknown" => {
                let Some(token) = json_non_empty_str(map.get("token"))
                    .or_else(|| json_non_empty_str(map.get("key")))
                else {
                    continue;
                };
                let mut metadata = BTreeMap::new();
                if let Some(env_name) = json_non_empty_str(map.get("key"))
                    && map.get("token").is_some()
                {
                    metadata.insert("env".to_string(), Value::String(env_name));
                }
                metadata.insert("origin".to_string(), Value::String(provider_id.clone()));
                out.push(LegacyImportedCredential {
                    integration_id: provider_id.clone(),
                    label: format!("{provider_id} (well-known)"),
                    method_id: "command".to_string(),
                    value: CredentialValue::Key { api_key: token },
                    metadata,
                });
            }
            _ => {}
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conditional_form_predicates_and_validation_work() {
        let fields = vec![
            FormField {
                id: "deploymentType".to_string(),
                label: "Deployment".to_string(),
                description: None,
                field_type: FormFieldType::Select,
                required: true,
                hidden: false,
                default_value: Some(json!("github.com")),
                placeholder: None,
                options: vec![
                    FormOption {
                        value: "github.com".to_string(),
                        label: "GitHub.com".to_string(),
                    },
                    FormOption {
                        value: "enterprise".to_string(),
                        label: "GitHub Enterprise".to_string(),
                    },
                ],
                when: None,
            },
            FormField {
                id: "enterpriseUrl".to_string(),
                label: "Enterprise URL".to_string(),
                description: None,
                field_type: FormFieldType::Text,
                required: true,
                hidden: false,
                default_value: None,
                placeholder: Some("https://github.company.com".to_string()),
                options: vec![],
                when: Some(FormPredicate::Equals {
                    field: "deploymentType".to_string(),
                    value: json!("enterprise"),
                }),
            },
        ];

        // Default deploymentType = "github.com" -> enterpriseUrl is inactive and NOT required
        let validated_public = validate_form_answers(&fields, &BTreeMap::new()).unwrap();
        assert_eq!(
            validated_public.get("deploymentType"),
            Some(&json!("github.com"))
        );
        assert!(!validated_public.contains_key("enterpriseUrl"));

        // Selecting enterprise requires enterpriseUrl
        let mut ent = BTreeMap::new();
        ent.insert("deploymentType".to_string(), json!("enterprise"));
        let err = validate_form_answers(&fields, &ent).unwrap_err();
        assert_eq!(
            err,
            FormValidationError::MissingRequired {
                field: "enterpriseUrl".to_string()
            }
        );

        ent.insert(
            "enterpriseUrl".to_string(),
            json!("https://ghe.internal.example"),
        );
        let validated_ent = validate_form_answers(&fields, &ent).unwrap();
        assert_eq!(
            validated_ent.get("enterpriseUrl"),
            Some(&json!("https://ghe.internal.example"))
        );

        // Compound All / Any / In / NotEquals / Present evaluation
        let pred = FormPredicate::All {
            predicates: vec![
                FormPredicate::In {
                    field: "deploymentType".to_string(),
                    values: vec![json!("enterprise"), json!("self_hosted")],
                },
                FormPredicate::Present {
                    field: "enterpriseUrl".to_string(),
                },
                FormPredicate::NotEquals {
                    field: "deploymentType".to_string(),
                    value: json!("github.com"),
                },
            ],
        };
        assert!(pred.evaluate(&validated_ent));
        assert!(!pred.evaluate(&validated_public));
    }

    #[test]
    fn pkce_s256_and_paste_redirect_validation() {
        let pkce = PkceChallenge::generate().unwrap();
        assert_eq!(pkce.method, "S256");
        assert!(pkce.verifier.len() >= 43);
        assert_eq!(pkce.challenge.len(), 43);
        let state = generate_oauth_state().unwrap();
        assert_eq!(state.len(), 32);

        // Wrong state -> StateMismatch
        let mismatch = OAuthRedirect::validate_pasted(
            "http://127.0.0.1:43210/auth/callback?code=abc&state=wrong",
            &state,
        );
        assert_eq!(mismatch, Err(PasteValidationError::StateMismatch));

        // Non-URL -> InvalidUrl
        assert!(matches!(
            OAuthRedirect::validate_pasted("not a url", &state),
            Err(PasteValidationError::InvalidUrl(_))
        ));

        // Valid code
        let ok = OAuthRedirect::validate_pasted(
            &format!("http://127.0.0.1:43210/auth/callback?code=auth_code_99&state={state}"),
            &state,
        )
        .unwrap();
        assert_eq!(ok, PastedRedirectOutcome::Code("auth_code_99".to_string()));

        // Implicit fragment token
        let frag = OAuthRedirect::validate_pasted(
            &format!("http://localhost:1456/callback#access_token=do_tok&expires_in=3600&token_type=Bearer&state={state}"),
            &state,
        )
        .unwrap();
        assert_eq!(
            frag,
            PastedRedirectOutcome::ImplicitToken {
                access_token: "do_tok".to_string(),
                expires_in: Some(3600),
                token_type: Some("Bearer".to_string()),
            }
        );

        // Provider error with valid state
        let perr = OAuthRedirect::validate_pasted(
            &format!("http://127.0.0.1:43210/auth/callback?error=access_denied&error_description=denied&state={state}"),
            &state,
        )
        .unwrap();
        assert_eq!(
            perr,
            PastedRedirectOutcome::ProviderError {
                error: "access_denied".to_string(),
                description: Some("denied".to_string()),
            }
        );
    }

    #[tokio::test]
    async fn loopback_listener_paste_non_abort_and_cancel_teardown_work() {
        let mgr = OAuthAttemptManager::new();
        let state = generate_oauth_state().unwrap();
        let server = start_loopback_listener(state.clone(), LoopbackBindOptions::default())
            .await
            .unwrap();
        let redirect_uri = server.redirect_uri.clone();
        let port = server.local_addr.port();
        let now = 1_750_000_000_000i64;

        let att = mgr.register_loopback_oauth_attempt(
            OAuthAttemptRegistration {
                attempt_id: None,
                user_id: Some(7),
                integration_id: "chatgpt".to_string(),
                method_id: "chatgpt-token-sharing".to_string(),
                url: "https://auth.openai.com/oauth/authorize".to_string(),
                instructions: "Sign in".to_string(),
                user_code: None,
                mode: OAuthMode::Auto,
                paste: true,
                expected_state: state.clone(),
                pkce_verifier: Some("verif".to_string()),
                redirect_uri: Some(redirect_uri.clone()),
                metadata: BTreeMap::new(),
                ttl_ms: None,
            },
            server,
            now,
        );

        // Wrong state paste MUST NOT abort or mutate pending attempt!
        let bad_paste = mgr.complete_oauth_attempt_with_paste_or_code(
            &att.attempt_id,
            &format!("{redirect_uri}?code=xyz&state=wrong"),
            now + 100,
        );
        assert!(matches!(
            bad_paste,
            Err(AttemptError::InvalidPaste(PasteValidationError::StateMismatch))
        ));
        assert_eq!(
            mgr.oauth_attempt_status(&att.attempt_id).unwrap().status,
            AttemptState::Pending
        );

        // Now hit loopback callback with real HTTP client
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("{redirect_uri}?code=live_code_77&state={state}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);

        // Wait briefly for spawned task to settle attempt
        for _ in 0..20 {
            if mgr.oauth_attempt_status(&att.attempt_id).unwrap().status == AttemptState::Complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let ctx = mgr.oauth_attempt_context(&att.attempt_id).unwrap();
        assert_eq!(ctx.status.status, AttemptState::Complete);
        assert_eq!(
            ctx.completed_outcome,
            Some(PastedRedirectOutcome::Code("live_code_77".to_string()))
        );

        // Second attempt: verify immediate cancel tears down listener cleanly
        let state2 = generate_oauth_state().unwrap();
        let srv2 = start_loopback_listener(state2.clone(), LoopbackBindOptions::default())
            .await
            .unwrap();
        let uri2 = srv2.redirect_uri.clone();
        let att2 = mgr.register_loopback_oauth_attempt(
            OAuthAttemptRegistration {
                attempt_id: None,
                user_id: Some(7),
                integration_id: "google-ai-plan".to_string(),
                method_id: "google".to_string(),
                url: "https://accounts.google.com".to_string(),
                instructions: "Sign in".to_string(),
                user_code: None,
                mode: OAuthMode::Auto,
                paste: true,
                expected_state: state2,
                pkce_verifier: None,
                redirect_uri: Some(uri2.clone()),
                metadata: BTreeMap::new(),
                ttl_ms: Some(DEFAULT_ATTEMPT_TTL_MS),
            },
            srv2,
            now,
        );
        let cancelled = mgr.cancel_oauth_attempt(&att2.attempt_id, now + 500).unwrap();
        assert_eq!(cancelled.status, AttemptState::Failed);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(client.get(&uri2).send().await.is_err());

        // Scrubber expires pending attempts at TTL and evicts terminal attempts after 1m
        let att3 = mgr.register_oauth_attempt(
            OAuthAttemptRegistration {
                attempt_id: None,
                user_id: None,
                integration_id: "xai".to_string(),
                method_id: "device".to_string(),
                url: "https://auth.x.ai".to_string(),
                instructions: "Enter code".to_string(),
                user_code: Some("ABCD-1234".to_string()),
                mode: OAuthMode::Auto,
                paste: false,
                expected_state: "s3".to_string(),
                pkce_verifier: None,
                redirect_uri: None,
                metadata: BTreeMap::new(),
                ttl_ms: Some(10_000),
            },
            now,
            None,
        );
        assert!(port > 0);
        let (expired, _) = mgr.scrub_at(now + 10_000);
        assert_eq!(expired, 1);
        assert_eq!(
            mgr.oauth_attempt_status(&att3.attempt_id).unwrap().status,
            AttemptState::Expired
        );
        let (_, evicted) = mgr.scrub_at(now + 10_000 + TERMINAL_RETENTION_MS);
        assert!(evicted >= 1);
        assert!(mgr.oauth_attempt_status(&att3.attempt_id).is_none());
    }

    #[tokio::test]
    async fn command_attempt_streams_stderr_captures_stdout_and_cancels() {
        let mgr = OAuthAttemptManager::new();
        let now = Utc::now().timestamp_millis();
        let cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            "echo 'authenticating...' 1>&2; echo 'secret_token_42'".to_string(),
        ];
        let started = mgr
            .start_command_attempt("https://corp.example", "command", &cmd, &BTreeMap::new(), now, None)
            .unwrap();

        for _ in 0..40 {
            if mgr
                .command_attempt_status(&started.attempt_id)
                .is_some_and(|s| s.status == AttemptState::Complete)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            mgr.command_attempt_status(&started.attempt_id).unwrap().status,
            AttemptState::Complete
        );
        assert_eq!(
            mgr.command_attempt_output(&started.attempt_id).as_deref(),
            Some("secret_token_42")
        );

        // Long-running command cancelled immediately
        let sleep_cmd = vec!["sh".to_string(), "-c".to_string(), "sleep 30".to_string()];
        let slow = mgr
            .start_command_attempt("https://corp.example", "command", &sleep_cmd, &BTreeMap::new(), now, None)
            .unwrap();
        let cancelled = mgr
            .cancel_command_attempt(&slow.attempt_id, now + 50)
            .unwrap();
        assert_eq!(cancelled.status, AttemptState::Failed);
    }

    #[test]
    fn parse_legacy_opencode_auth_json_handles_api_oauth_and_wellknown() {
        let raw = json!({
            "anthropic": { "type": "api", "key": "sk-ant-legacy-123" },
            "openai": {
                "type": "oauth",
                "access": "eyJ.acc.sig",
                "refresh": "rt_legacy_openai",
                "expires": 1893456000,
                "accountId": "acct_99",
                "email": "dev@example.com"
            },
            "https://ai.corp.internal": {
                "type": "wellknown",
                "key": "CORP_AI_TOKEN",
                "token": "corp_secret_xyz"
            }
        })
        .to_string();

        let imported = parse_legacy_opencode_auth_json(&raw).unwrap();
        assert_eq!(imported.len(), 3);
        assert!(imported.iter().any(|c| {
            c.integration_id == "anthropic"
                && matches!(&c.value, CredentialValue::Key { api_key } if api_key == "sk-ant-legacy-123")
        }));
        assert!(imported.iter().any(|c| {
            c.integration_id == "openai"
                && matches!(
                    &c.value,
                    CredentialValue::OAuth {
                        access_token,
                        refresh_token: Some(rt),
                        expires_at_ms: Some(1893456000000),
                        account_id: Some(acct),
                        ..
                    } if access_token == "eyJ.acc.sig" && rt == "rt_legacy_openai" && acct == "acct_99"
                )
        }));
        assert!(imported.iter().any(|c| {
            c.integration_id == "https://ai.corp.internal"
                && c.method_id == "command"
                && matches!(&c.value, CredentialValue::Key { api_key } if api_key == "corp_secret_xyz")
        }));
    }
}
