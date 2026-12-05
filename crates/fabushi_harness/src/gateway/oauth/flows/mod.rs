//! Unified OpenCode v2 integration/method/form schemas, PKCE S256 & OAuth state,
//! paste-redirect fallback validation, cancelable loopback HTTP callback server,
//! `OAuthAttemptManager` (with 10m TTL, 30s scrubber, 1m terminal retention, and
//! command-auth subprocess streaming), and OpenCode `auth export/import` + legacy
//! `auth.json` parsing.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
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
                params
                    .entry(k.into_owned())
                    .or_insert_with(|| v.into_owned());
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

mod part_2;
use part_2::StoredCommandAttempt;
pub use part_2::*;
mod part_3;
pub use part_3::*;
