use crate::gateway::presets::ProtocolKind;
use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Local AI CLI / desktop subscription families supported by Magpie discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionKind {
    GoogleVertex,
    CodexChatGpt,
    ClaudeCode,
    GitHubCopilot,
    GeminiCodeAssist,
    Antigravity,
    GrokSuperGrok,
    FabushiCloud,
    OpenCodeGo,
}

impl SubscriptionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::GoogleVertex => "google_vertex",
            Self::CodexChatGpt => "codex_chatgpt",
            Self::ClaudeCode => "claude_code",
            Self::GitHubCopilot => "github_copilot",
            Self::GeminiCodeAssist => "gemini_code_assist",
            Self::Antigravity => "antigravity",
            Self::GrokSuperGrok => "grok_supergrok",
            Self::FabushiCloud => "fabushi_cloud",
            Self::OpenCodeGo => "opencode_go",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::GoogleVertex => "Google Vertex AI ADC",
            Self::CodexChatGpt => "Codex / ChatGPT Plus & Pro",
            Self::ClaudeCode => "Claude Code Subscription",
            Self::GitHubCopilot => "GitHub Copilot",
            Self::GeminiCodeAssist => "Gemini Code Assist",
            Self::Antigravity => "Antigravity OAuth",
            Self::GrokSuperGrok => "Grok / SuperGrok",
            Self::FabushiCloud => "Fabushi Cloud",
            Self::OpenCodeGo => "OpenCode Go / Console",
        }
    }
}

/// Default model used for ChatGPT OAuth Codex subscriptions (`chatgpt.com/backend-api/codex`).
/// OpenAI's ChatGPT Codex backend rejects `codex-mini-latest` with HTTP 400 (`model_not_found`),
/// so subscription defaults and fallbacks must use a ChatGPT-supported Codex model.
pub const DEFAULT_CODEX_CHATGPT_MODEL: &str = "gpt-6.1-sol";

/// Returns `true` when `base_url` targets the ChatGPT OAuth Codex backend rather than the OpenAI
/// API-key `/v1` endpoint or a local loopback proxy.
pub fn is_chatgpt_codex_base_url(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    lower.contains("/backend-api/codex") && !is_loopback_server_url(&lower)
}

/// Returns `true` for legacy OpenAI API models that the ChatGPT Codex OAuth backend explicitly
/// rejects (`HTTP 400: The '...' model is not supported when using Codex with a ChatGPT account`).
pub fn is_unsupported_chatgpt_codex_model(model: &str) -> bool {
    matches!(
        model.trim().to_ascii_lowercase().as_str(),
        "codex-mini-latest" | "gpt-4o" | "gpt-4o-mini"
    )
}

pub(super) fn build_oauth_recovery_plan(
    candidates: &[crate::gateway::ProxyRouteCandidate],
) -> Vec<(
    crate::gateway::ProxyRouteCandidate,
    crate::gateway::IpPreference,
    bool,
)> {
    use crate::gateway::{IpPreference, ProxyRouteCandidate};
    let default_pref = crate::gateway::default_ip_preference();
    let (primary_direct_pref, alt_direct_pref) = match default_pref {
        IpPreference::Ipv6First | IpPreference::Ipv6Only => {
            (IpPreference::Ipv6Only, IpPreference::Ipv4Only)
        }
        IpPreference::Ipv4First | IpPreference::Ipv4Only | IpPreference::System => {
            (IpPreference::Ipv4Only, IpPreference::Ipv6Only)
        }
    };
    let mut plan = Vec::new();
    let mut saw_direct = false;
    for cand in candidates.iter().take(4) {
        match cand {
            ProxyRouteCandidate::Direct => {
                saw_direct = true;
                plan.push((cand.clone(), primary_direct_pref, false));
            }
            ProxyRouteCandidate::Proxy(_) => {
                plan.push((cand.clone(), IpPreference::Ipv4First, false));
            }
        }
    }
    if saw_direct {
        plan.push((ProxyRouteCandidate::Direct, alt_direct_pref, true));
    }
    plan
}

pub fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "authorization"
        || lower == "proxy-authorization"
        || lower == "x-api-key"
        || lower == "x-goog-api-key"
        || lower == "api-key"
        || lower == "x-access-key"
        || lower == "x-auth"
        || lower == "x-authorization"
        || lower.starts_with("x-auth-")
        || lower.starts_with("x-auth_")
        || lower.contains("api-key")
        || lower.contains("api_key")
        || lower.contains("access-key")
        || lower.contains("access_key")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("credential")
        || lower.contains("cookie")
}

pub fn redact_header_value(name: &str, value: &str) -> String {
    if is_sensitive_header_name(name) {
        let trimmed = value.trim();
        if trimmed
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        {
            "Bearer ***".to_string()
        } else {
            "***".to_string()
        }
    } else {
        value.to_string()
    }
}

fn serialize_redacted_headers<S>(
    headers: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let redacted: BTreeMap<&String, String> = headers
        .iter()
        .map(|(k, v)| (k, redact_header_value(k, v)))
        .collect();
    redacted.serialize(serializer)
}

/// Discovered local subscription credential summary (read-only metadata; secrets omitted from JSON).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionAccount {
    pub id: String,
    pub kind: SubscriptionKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub protocol: ProtocolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(skip_serializing, default)]
    pub access_token: Option<String>,
    #[serde(default, serialize_with = "serialize_redacted_headers")]
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for SubscriptionAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted_headers: BTreeMap<&String, String> = self
            .headers
            .iter()
            .map(|(k, v)| (k, redact_header_value(k, v)))
            .collect();
        let redacted_token = self.access_token.as_ref().map(|_| "***");
        f.debug_struct("SubscriptionAccount")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("email", &self.email)
            .field("account_id", &self.account_id)
            .field("plan", &self.plan)
            .field("active", &self.active)
            .field("base_url", &self.base_url)
            .field("protocol", &self.protocol)
            .field("default_model", &self.default_model)
            .field("source_path", &self.source_path)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("access_token", &redacted_token)
            .field("headers", &redacted_headers)
            .finish()
    }
}

/// Snapshot of local subscription accounts discovered on this host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionRegistry {
    #[serde(default)]
    pub accounts: Vec<SubscriptionAccount>,
    #[serde(default)]
    pub scanned_at_ms: i64,
}

impl SubscriptionRegistry {
    pub fn has_active_subscription(&self) -> bool {
        self.accounts.iter().any(|a| a.active)
    }

    pub fn find(&self, id: &str) -> Option<&SubscriptionAccount> {
        self.accounts.iter().find(|a| a.id == id)
    }
}

/// Parsed Google Vertex AI Application Default Credentials (ADC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VertexAdcCredentials {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Parse `application_default_credentials.json` contents into `VertexAdcCredentials`.
pub fn parse_vertex_adc_credentials(raw: &str) -> Option<VertexAdcCredentials> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let client_id = non_empty_str(val.get("client_id"))?;
    let client_secret = non_empty_str(val.get("client_secret"))?;
    let refresh_token = non_empty_str(val.get("refresh_token"))?;
    let quota_project_id = non_empty_str(val.get("quota_project_id"));
    let account = non_empty_str(val.get("account"));
    Some(VertexAdcCredentials {
        client_id,
        client_secret,
        refresh_token,
        quota_project_id,
        account,
    })
}

/// Fallback parser for gcloud `config_default` INI files.
/// Extracts `(project, account)` under the `[core]` section.
pub fn parse_gcloud_config_default(raw: &str) -> (Option<String>, Option<String>) {
    let mut project = None;
    let mut account = None;
    let mut current_section = String::new();
    for raw_line in raw.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_string();
            if val.is_empty() {
                continue;
            }
            if current_section == "core" {
                if key == "project" {
                    project = Some(val);
                } else if key == "account" {
                    account = Some(val);
                }
            }
        }
    }
    (project, account)
}

/// Scan for Google Vertex AI Application Default Credentials in `home` or `env_path`.
pub fn scan_vertex_adc(home: &Path, env_path: Option<&Path>) -> Option<SubscriptionAccount> {
    let default_unix_path = home
        .join(".config")
        .join("gcloud")
        .join("application_default_credentials.json");
    let windows_appdata_path = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| {
            PathBuf::from(v)
                .join("gcloud")
                .join("application_default_credentials.json")
        });
    let cred_path = if let Some(p) = env_path {
        if p.is_file() {
            p.to_path_buf()
        } else if default_unix_path.is_file() {
            default_unix_path
        } else if let Some(wp) = windows_appdata_path.filter(|p| p.is_file()) {
            wp
        } else {
            default_unix_path
        }
    } else if default_unix_path.is_file() {
        default_unix_path
    } else if let Some(wp) = windows_appdata_path.filter(|p| p.is_file()) {
        wp
    } else {
        default_unix_path
    };

    let raw = std::fs::read_to_string(&cred_path).ok()?;
    let mut creds = parse_vertex_adc_credentials(&raw)?;

    // Fallback: check ~/.config/gcloud/configurations/config_default
    if creds.quota_project_id.is_none() || creds.account.is_none() {
        let config_default_path = home
            .join(".config")
            .join("gcloud")
            .join("configurations")
            .join("config_default");
        if let Ok(cfg_raw) = std::fs::read_to_string(&config_default_path) {
            let (fb_proj, fb_acct) = parse_gcloud_config_default(&cfg_raw);
            if creds.quota_project_id.is_none() {
                creds.quota_project_id = fb_proj;
            }
            if creds.account.is_none() {
                creds.account = fb_acct;
            }
        }
    }

    let id_suffix = creds
        .account
        .as_deref()
        .or(creds.quota_project_id.as_deref())
        .unwrap_or("adc");
    let label = match (&creds.account, &creds.quota_project_id) {
        (Some(acct), Some(proj)) => format!("Google Vertex AI ({acct} · {proj})"),
        (Some(acct), None) => format!("Google Vertex AI ({acct})"),
        (None, Some(proj)) => format!("Google Vertex AI ({proj})"),
        (None, None) => "Google Vertex AI ADC".to_string(),
    };

    let mut headers = BTreeMap::new();
    if let Some(ref proj) = creds.quota_project_id {
        headers.insert("x-goog-user-project".to_string(), proj.clone());
    }

    Some(SubscriptionAccount {
        id: format!("google_vertex:{id_suffix}"),
        kind: SubscriptionKind::GoogleVertex,
        label,
        email: creds.account.clone(),
        account_id: creds.quota_project_id.clone(),
        plan: Some("vertex_adc".to_string()),
        active: !creds.refresh_token.is_empty(),
        base_url: Some("https://aiplatform.googleapis.com/v1".to_string()),
        protocol: ProtocolKind::GeminiGenerateContent,
        default_model: Some("gemini-2.5-flash".to_string()),
        source_path: cred_path.display().to_string(),
        expires_at_ms: None,
        access_token: None,
        headers,
    })
}

// --- Google Vertex AI OAuth2 Token Refresh & Cache ---

pub const DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS: i64 = 5 * 60 * 1_000; // 5 minutes
pub const GOOGLE_OAUTH2_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const OPENAI_OAUTH2_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const DEFAULT_CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// Redact secrets and truncate raw OAuth error response bodies before surfacing in errors/logs.
pub fn redact_oauth_error_body(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "empty error response".to_string();
    }
    let summary = if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let err_code = non_empty_str(val.get("error"));
        let err_desc = non_empty_str(val.get("error_description"))
            .or_else(|| non_empty_str(val.get("error").and_then(|e| e.get("message"))))
            .or_else(|| non_empty_str(val.get("message")));
        match (err_code, err_desc) {
            (Some(c), Some(d)) => format!("{c}: {d}"),
            (Some(c), None) => c,
            (None, Some(d)) => d,
            (None, None) => "[redacted non-standard OAuth JSON error]".to_string(),
        }
    } else {
        trimmed.to_string()
    };

    let masker =
        crate::gateway::masking::MaskingEngine::new(crate::gateway::masking::MaskingConfig {
            enabled: true,
            mask_secrets: true,
            mask_personal: false,
            ..Default::default()
        });
    let masked = masker.mask_text(&summary).masked_text;
    let max_chars = 200;
    if masked.chars().count() > max_chars {
        let truncated: String = masked.chars().take(max_chars).collect();
        format!("{truncated}...")
    } else {
        masked
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TokenRefreshError {
    #[error("HTTP error: {}", crate::gateway::format_reqwest_error_chain(.0))]
    Http(#[from] reqwest::Error),
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("OAuth error ({status}): {body}")]
    OAuth {
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("Missing refresh token or credentials")]
    MissingCredentials,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleOAuthTokenResponse {
    pub access_token: String,
    pub expires_in: i64,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedVertexToken {
    pub access_token: String,
    pub expires_at_ms: i64,
}

impl CachedVertexToken {
    pub fn new(access_token: String, expires_in_secs: i64, now_ms: i64) -> Self {
        Self {
            access_token,
            expires_at_ms: now_ms.saturating_add(expires_in_secs.saturating_mul(1_000)),
        }
    }

    /// Check if the token is still valid with the given lead time buffer.
    pub fn is_fresh(&self, now_ms: i64, lead_time_ms: i64) -> bool {
        self.expires_at_ms > now_ms.saturating_add(lead_time_ms)
    }
}

/// Thread-safe Google Vertex AI OAuth2 Token Manager with in-memory caching and lead-time refresh.
pub struct VertexTokenManager {
    credentials: VertexAdcCredentials,
    token_url: String,
    cache: std::sync::RwLock<Option<CachedVertexToken>>,
    lead_time_ms: i64,
}

impl VertexTokenManager {
    pub fn new(credentials: VertexAdcCredentials) -> Self {
        Self {
            credentials,
            token_url: GOOGLE_OAUTH2_TOKEN_URL.to_string(),
            cache: std::sync::RwLock::new(None),
            lead_time_ms: DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS,
        }
    }

    pub fn with_token_url(mut self, url: impl Into<String>) -> Self {
        self.token_url = url.into();
        self
    }

    pub fn with_lead_time_ms(mut self, lead_time_ms: i64) -> Self {
        self.lead_time_ms = lead_time_ms;
        self
    }

    pub fn credentials(&self) -> &VertexAdcCredentials {
        &self.credentials
    }

    pub fn cached_token(&self) -> Option<CachedVertexToken> {
        self.cache.read().ok().and_then(|c| c.clone())
    }

    pub fn get_valid_cached_token(&self, now_ms: i64) -> Option<String> {
        let guard = self.cache.read().ok()?;
        guard
            .as_ref()
            .filter(|t| t.is_fresh(now_ms, self.lead_time_ms))
            .map(|t| t.access_token.clone())
    }

    pub fn set_cached_token(&self, token: CachedVertexToken) {
        if let Ok(mut guard) = self.cache.write() {
            *guard = Some(token);
        }
    }

    pub fn invalidate_cached_token(&self) {
        if let Ok(mut guard) = self.cache.write() {
            *guard = None;
        }
    }

    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    pub fn build_refresh_form(&self) -> Vec<(&'static str, String)> {
        vec![
            ("grant_type", "refresh_token".to_string()),
            ("client_id", self.credentials.client_id.clone()),
            ("client_secret", self.credentials.client_secret.clone()),
            ("refresh_token", self.credentials.refresh_token.clone()),
        ]
    }

    /// Retrieve valid cached token or refresh it via POST request to Google OAuth token endpoint.
    pub async fn get_or_refresh_token(
        &self,
        client: &reqwest::Client,
        now_ms: i64,
    ) -> Result<String, TokenRefreshError> {
        if let Some(token) = self.get_valid_cached_token(now_ms) {
            return Ok(token);
        }

        let resp = match self.execute_refresh(client).await {
            Ok(ok) => ok,
            Err(TokenRefreshError::Http(first_err)) => {
                crate::gateway::invalidate_system_proxy_cache();
                let mut primary_err = TokenRefreshError::Http(first_err);
                let mut recovered = None;
                if let Ok(parsed_url) = reqwest::Url::parse(&self.token_url) {
                    let candidates = crate::gateway::resolve_proxy_route_candidates(&parsed_url);
                    let plan = build_oauth_recovery_plan(&candidates);
                    for (cand, ip_pref, is_alt_ip_family) in plan {
                        let connect_secs = if is_alt_ip_family { 6 } else { 10 };
                        let retry_client =
                            crate::gateway::build_http_client_for_route_with_ip_preference(
                                &cand,
                                ip_pref,
                                Some(std::time::Duration::from_secs(connect_secs)),
                                Some(std::time::Duration::from_secs(15)),
                                true,
                                None,
                            );
                        match self.execute_refresh(&retry_client).await {
                            Ok(ok) => {
                                crate::gateway::note_working_route_and_ip_preference_for_url(
                                    &parsed_url,
                                    &cand,
                                    Some(ip_pref),
                                );
                                recovered = Some(ok);
                                break;
                            }
                            Err(TokenRefreshError::Http(e)) => {
                                if !is_alt_ip_family {
                                    primary_err = TokenRefreshError::Http(e);
                                }
                            }
                            Err(other) => return Err(other),
                        }
                    }
                }
                match recovered {
                    Some(ok) => ok,
                    None => return Err(primary_err),
                }
            }
            Err(other) => return Err(other),
        };
        let cached = CachedVertexToken::new(resp.access_token.clone(), resp.expires_in, now_ms);
        self.set_cached_token(cached);
        Ok(resp.access_token)
    }

    /// Execute direct HTTP POST refresh without checking cache.
    pub async fn execute_refresh(
        &self,
        client: &reqwest::Client,
    ) -> Result<GoogleOAuthTokenResponse, TokenRefreshError> {
        if self.credentials.refresh_token.is_empty() || self.credentials.client_id.is_empty() {
            return Err(TokenRefreshError::MissingCredentials);
        }
        let form = self.build_refresh_form();
        let resp = client.post(&self.token_url).form(&form).send().await?;

        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(TokenRefreshError::OAuth {
                status,
                body: redact_oauth_error_body(&body),
            });
        }

        let token_resp: GoogleOAuthTokenResponse = serde_json::from_str(&body).map_err(|e| {
            TokenRefreshError::Parse(format!("{e}: {}", redact_oauth_error_body(&body)))
        })?;
        Ok(token_resp)
    }
}

/// Thread-safe Codex / ChatGPT OAuth2 Token Manager for refreshing expired `auth.json` sessions.
pub struct CodexTokenManager {
    initial_refresh_token: String,
    refresh_token: std::sync::RwLock<String>,
    client_id: String,
    token_url: String,
    cache: std::sync::RwLock<Option<CachedVertexToken>>,
    lead_time_ms: i64,
    persist_path: Option<PathBuf>,
}

/// Atomically persists a Codex CLI-compatible `auth.json` under `codex_home` with `0600` Unix permissions.
pub fn persist_codex_auth_json(
    codex_home: &Path,
    id_token: &str,
    access_token: &str,
    refresh_token: &str,
    api_key: Option<&str>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(codex_home)?;
    let auth_path = codex_home.join("auth.json");
    let account_id = [id_token, access_token].into_iter().find_map(|tok| {
        decode_jwt_payload(tok).and_then(|claims| {
            non_empty_str(
                claims
                    .get("https://api.openai.com/auth")
                    .and_then(|a| a.get("chatgpt_account_id")),
            )
            .or_else(|| non_empty_str(claims.get("account_id")))
        })
    });
    let mut tokens = serde_json::Map::new();
    tokens.insert("id_token".to_string(), Value::String(id_token.to_string()));
    tokens.insert(
        "access_token".to_string(),
        Value::String(access_token.to_string()),
    );
    tokens.insert(
        "refresh_token".to_string(),
        Value::String(refresh_token.to_string()),
    );
    if let Some(acct) = account_id {
        tokens.insert("account_id".to_string(), Value::String(acct));
    }

    let mut root = serde_json::Map::new();
    root.insert(
        "auth_mode".to_string(),
        Value::String("chatgpt".to_string()),
    );
    root.insert(
        "OPENAI_API_KEY".to_string(),
        match api_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => Value::String(k.to_string()),
            None => Value::Null,
        },
    );
    root.insert("tokens".to_string(), Value::Object(tokens));
    root.insert(
        "last_refresh".to_string(),
        Value::String(Utc::now().to_rfc3339()),
    );

    write_private_json_atomic(&auth_path, &Value::Object(root))?;
    Ok(auth_path)
}

fn write_private_json_atomic(path: &Path, doc: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = PathBuf::from(format!("{}.{}.tmp", path.display(), uuid::Uuid::new_v4()));
    let payload = serde_json::to_vec_pretty(doc)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp_path, payload)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600))?;
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn update_codex_auth_json_tokens(
    path: &Path,
    access_token: &str,
    refresh_token: Option<&str>,
    id_token: Option<&str>,
) -> std::io::Result<()> {
    let raw = std::fs::read_to_string(path)?;
    let mut doc: Value = serde_json::from_str(&raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let Some(root) = doc.as_object_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Codex auth.json root is not an object",
        ));
    };
    let tokens = root
        .entry("tokens")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(tok_map) = tokens.as_object_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Codex auth.json tokens is not an object",
        ));
    };
    tok_map.insert(
        "access_token".to_string(),
        Value::String(access_token.to_string()),
    );
    if let Some(rt) = refresh_token.filter(|s| !s.trim().is_empty()) {
        tok_map.insert("refresh_token".to_string(), Value::String(rt.to_string()));
    }
    if let Some(idt) = id_token.filter(|s| !s.trim().is_empty()) {
        tok_map.insert("id_token".to_string(), Value::String(idt.to_string()));
    }
    root.insert(
        "last_refresh".to_string(),
        Value::String(Utc::now().to_rfc3339()),
    );
    write_private_json_atomic(path, &doc)
}

mod part_2;
use part_2::extract_codex_jwt_email;
use part_2::non_empty_str;
pub use part_2::*;
mod part_3;
use part_3::scan_claude_config_dir;
use part_3::scan_codex_dir;
use part_3::scan_copilot_dir;
pub use part_3::*;
mod part_4;
use part_4::build_available_models;
use part_4::dedup_syncable_items;
use part_4::normalize_sync_display_label;
use part_4::normalize_sync_plan_label;
use part_4::parse_codex_config_summary;
use part_4::read_codex_oauth_for_account;
use part_4::read_local_codex_cached_models;
use part_4::read_local_vertex_and_gemini_cached_models;
use part_4::read_magpie_vertex_location;
use part_4::read_vertex_adc_for_account;
use part_4::scan_antigravity_dir;
use part_4::scan_gemini_dir;
use part_4::scan_grok_dir;
pub use part_4::*;
mod part_5;
pub use part_5::*;
