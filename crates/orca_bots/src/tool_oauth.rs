//! Host-managed MCP OAuth 2.1 client (`BotToolOAuth`):
//! - PKCE S256 (RFC 7636) with 32-byte CSPRNG verifier
//! - Dynamic Client Registration (RFC 7591)
//! - Resource Indicators (RFC 8707) on auth URL, token exchange, and token refresh
//! - Strict byte-for-byte exact-string Issuer verification (RFC 9207)
//! - Token Revocation (RFC 7009) with 5s deadline (`REVOKE_DEADLINE_SECS = 5`)
//! - SSRF private/loopback/link-local/CGNAT/ULA/multicast/metadata IP guard with DNS pinning
//!   and disabled redirects
//! - Proactive token refresh within 60s of expiry (`REFRESH_MARGIN_SECS = 60`),
//!   5-minute attempt TTL (`ATTEMPT_TTL_SECS = 300`), and 15s token deadline (`TOKEN_DEADLINE_SECS = 15`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fabushi_harness::browser_policy;
use fabushi_harness::security::policy::{HttpPolicyError, SafeHttpPolicy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use url::{Host, Url};

use crate::{OrcaBotsError, Result, now_epoch_ms};

/// Proactive refresh margin before token expiration (60 seconds).
pub const REFRESH_MARGIN_SECS: u64 = 60;
/// Maximum lifetime of an in-flight OAuth authorization attempt (5 minutes).
pub const ATTEMPT_TTL_SECS: u64 = 300;
/// HTTP deadline for OAuth token exchange, refresh, and dynamic registration (15 seconds).
pub const TOKEN_DEADLINE_SECS: u64 = 15;
/// HTTP deadline for RFC 7009 token revocation requests (5 seconds).
pub const REVOKE_DEADLINE_SECS: u64 = 5;

const PKCE_VERIFIER_RANDOM_BYTES: usize = 32;
const OAUTH_STATE_RANDOM_BYTES: usize = 32;

/// SSRF enforcement policy for outbound OAuth endpoint connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OAuthSecurityPolicy {
    allow_loopback_http: bool,
}

impl Default for OAuthSecurityPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl OAuthSecurityPolicy {
    /// Production default: requires `https://` and blocks ALL private, loopback,
    /// link-local, CGNAT, ULA, unspecified, multicast, and cloud metadata IPs.
    pub const fn strict() -> Self {
        Self {
            allow_loopback_http: false,
        }
    }

    /// Test-only policy permitting `http://127.0.0.1:<port>` and `http://[::1]:<port>`
    /// loopback mock OAuth servers while still rejecting all RFC1918, link-local,
    /// CGNAT, ULA, unspecified, multicast, and metadata IP ranges.
    pub const fn allow_loopback_for_tests() -> Self {
        Self {
            allow_loopback_http: true,
        }
    }

    pub const fn allows_loopback(self) -> bool {
        self.allow_loopback_http
    }
}

fn is_pure_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Returns `true` when `ip` is disallowed by SSRF protection under `allow_loopback`.
/// Delegates canonical IP classification directly to `fabushi_harness::browser_policy::is_public_ip`.
pub fn is_blocked_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    if allow_loopback && is_pure_loopback_ip(ip) {
        return false;
    }
    !browser_policy::is_public_ip(ip)
}

fn map_http_policy_error(err: HttpPolicyError) -> OrcaBotsError {
    match err {
        HttpPolicyError::InvalidUrl { .. } | HttpPolicyError::MissingHostOrPort { .. } => {
            OrcaBotsError::oauth("invalid_endpoint_url", err.to_string())
        }
        HttpPolicyError::DnsResolutionFailed { .. } | HttpPolicyError::EmptyDnsResolution { .. } => {
            OrcaBotsError::oauth("dns_resolution_failed", err.to_string())
        }
        HttpPolicyError::NonPublicResolvedIp { .. } => {
            OrcaBotsError::oauth("ssrf_ip_blocked", err.to_string())
        }
        other => OrcaBotsError::oauth("ssrf_host_blocked", other.to_string()),
    }
}

/// Validates an OAuth endpoint URL syntactically and against SSRF IP/scheme rules
/// backed by `fabushi_harness::security::policy::SafeHttpPolicy` and `browser_policy::network`.
pub fn validate_oauth_endpoint_url(raw_url: &str, policy: OAuthSecurityPolicy) -> Result<Url> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(OrcaBotsError::oauth(
            "invalid_endpoint_url",
            "OAuth endpoint URL must be 1..=2048 characters.",
        ));
    }
    let parsed = Url::parse(trimmed)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(OrcaBotsError::oauth(
            "ssrf_userinfo_blocked",
            "OAuth endpoint URL must not include embedded credentials.",
        ));
    }
    let Some(host) = parsed.host() else {
        return Err(OrcaBotsError::oauth(
            "invalid_endpoint_url",
            "OAuth endpoint URL must include a host.",
        ));
    };

    if policy.allow_loopback_http {
        let is_test_loopback = match host {
            Host::Ipv4(v4) => v4.is_loopback(),
            Host::Ipv6(v6) => v6.is_loopback(),
            Host::Domain(dom) => {
                let lower = dom.trim_end_matches('.').to_ascii_lowercase();
                lower == "localhost" || lower.ends_with(".localhost")
            }
        };
        if is_test_loopback && matches!(parsed.scheme(), "http" | "https") {
            return Ok(parsed);
        }
    }

    if parsed.scheme() != "https" {
        return Err(OrcaBotsError::oauth(
            "ssrf_scheme_blocked",
            format!(
                "OAuth endpoint scheme '{}' is blocked (HTTPS required).",
                parsed.scheme()
            ),
        ));
    }

    SafeHttpPolicy::validate_url_syntax(trimmed).map_err(map_http_policy_error)
}

/// Validates an OAuth endpoint URL AND resolves its DNS records via
/// `fabushi_harness::security::policy::SafeHttpPolicy`, rejecting ANY resolved IP that
/// violates `policy` (preventing DNS rebinding to private/metadata IPs).
pub async fn resolve_and_validate_oauth_url(
    raw_url: &str,
    policy: OAuthSecurityPolicy,
) -> Result<(Url, Vec<SocketAddr>)> {
    let parsed = validate_oauth_endpoint_url(raw_url, policy)?;

    if !policy.allow_loopback_http {
        let endpoint = SafeHttpPolicy::default()
            .validate_url_and_resolved_ips(raw_url.trim())
            .await
            .map_err(map_http_policy_error)?;
        return Ok((endpoint.url, endpoint.resolved_addrs));
    }

    let port = parsed.port_or_known_default().ok_or_else(|| {
        OrcaBotsError::oauth("invalid_endpoint_url", "OAuth endpoint URL lacks a known port.")
    })?;
    let host_str = parsed.host_str().ok_or_else(|| {
        OrcaBotsError::oauth("invalid_endpoint_url", "OAuth endpoint URL lacks a host.")
    })?;

    let addrs: Vec<SocketAddr> = match parsed.host() {
        Some(Host::Ipv4(v4)) => vec![SocketAddr::new(IpAddr::V4(v4), port)],
        Some(Host::Ipv6(v6)) => vec![SocketAddr::new(IpAddr::V6(v6), port)],
        Some(Host::Domain(dom)) => {
            let resolved = tokio::net::lookup_host((dom, port))
                .await
                .map_err(|err| {
                    OrcaBotsError::oauth(
                        "dns_resolution_failed",
                        format!("Failed to resolve OAuth endpoint host '{host_str}': {err}"),
                    )
                })?;
            let list: Vec<SocketAddr> = resolved.collect();
            if list.is_empty() {
                return Err(OrcaBotsError::oauth(
                    "dns_resolution_failed",
                    format!("OAuth endpoint host '{host_str}' resolved to zero addresses."),
                ));
            }
            list
        }
        None => {
            return Err(OrcaBotsError::oauth(
                "invalid_endpoint_url",
                "OAuth endpoint URL lacks a host.",
            ));
        }
    };

    for addr in &addrs {
        if is_blocked_ip(addr.ip(), policy.allow_loopback_http) {
            return Err(OrcaBotsError::oauth(
                "ssrf_ip_blocked",
                format!(
                    "OAuth endpoint host '{host_str}' resolved to blocked IP '{}'.",
                    addr.ip()
                ),
            ));
        }
    }

    Ok((parsed, addrs))
}

fn build_pinned_oauth_client(
    url: &Url,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if let Some(Host::Domain(domain)) = url.host() {
        builder = builder.resolve_to_addrs(domain, addrs);
    }
    builder.build().map_err(OrcaBotsError::Http)
}

fn random_base64url(byte_len: usize) -> Result<String> {
    let mut buf = vec![0u8; byte_len];
    getrandom::getrandom(&mut buf).map_err(|err| {
        OrcaBotsError::oauth("csprng_failed", format!("CSPRNG failed: {err}"))
    })?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// RFC 7636 PKCE S256 verifier/challenge pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PkcePair {
    pub code_verifier: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
}

/// Generates a CSPRNG 32-byte PKCE verifier (base64url no-pad) and its SHA-256 `S256` challenge.
pub fn generate_pkce_pair() -> Result<PkcePair> {
    let code_verifier = random_base64url(PKCE_VERIFIER_RANDOM_BYTES)?;
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    Ok(PkcePair {
        code_verifier,
        code_challenge,
        code_challenge_method: "S256".to_string(),
    })
}

/// Validates RFC 8707 Resource Indicator URI (absolute URI, no fragment).
pub fn validate_resource_indicator(resource: &str) -> Result<String> {
    let trimmed = resource.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(OrcaBotsError::oauth(
            "invalid_resource_indicator",
            "RFC 8707 resource indicator must be a non-empty URI.",
        ));
    }
    let parsed = Url::parse(trimmed)?;
    if parsed.fragment().is_some() {
        return Err(OrcaBotsError::oauth(
            "invalid_resource_indicator",
            "RFC 8707 resource indicator must not contain a fragment.",
        ));
    }
    Ok(trimmed.to_string())
}

/// RFC 7591 Dynamic Client Registration request payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicClientRegistrationRequest {
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    #[serde(default = "default_dcr_grant_types")]
    pub grant_types: Vec<String>,
    #[serde(default = "default_dcr_response_types")]
    pub response_types: Vec<String>,
    #[serde(default = "default_dcr_auth_method")]
    pub token_endpoint_auth_method: String,
}

fn default_dcr_grant_types() -> Vec<String> {
    vec![
        "authorization_code".to_string(),
        "refresh_token".to_string(),
    ]
}

fn default_dcr_response_types() -> Vec<String> {
    vec!["code".to_string()]
}

fn default_dcr_auth_method() -> String {
    "none".to_string()
}

/// RFC 7591 Dynamic Client Registration response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicClientRegistrationResponse {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_issued_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<i64>,
}

/// RFC 8414 OAuth 2.0 Authorization Server Metadata document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
}

/// OAuth 2.1 provider endpoints and client binding for a single MCP tool credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthProviderConfig {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub resource: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// Result returned when starting an OAuth 2.1 authorization attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthAuthorizationStart {
    pub state: String,
    pub authorization_url: String,
    pub code_challenge: String,
    pub expires_at_ms: i64,
}

/// Callback query parameters received at the OAuth redirect endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthCallbackParams {
    pub code: String,
    pub state: String,
    /// RFC 9207 `iss` parameter returned by the authorization server (exact-string checked).
    pub iss: Option<String>,
}

/// Host-stored OAuth token record (NEVER persisted inside bot home directories).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokenRecord {
    pub credential_id: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub token_type: String,
    pub expires_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub resource: String,
}

#[derive(Debug, Clone)]
struct PendingAuthAttempt {
    credential_id: String,
    config: OAuthProviderConfig,
    code_verifier: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct StoredCredentialEntry {
    config: OAuthProviderConfig,
    token: OAuthTokenRecord,
}

#[derive(Debug, Deserialize)]
struct RawTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

/// Host-side MCP OAuth 2.1 manager keeping tokens strictly outside bot home folders.
#[derive(Clone)]
pub struct BotToolOAuth {
    policy: OAuthSecurityPolicy,
    attempts: Arc<Mutex<HashMap<String, PendingAuthAttempt>>>,
    credentials: Arc<Mutex<HashMap<String, StoredCredentialEntry>>>,
    refresh_locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    attempt_ttl_secs: u64,
    token_deadline_secs: u64,
    revoke_deadline_secs: u64,
}

impl std::fmt::Debug for BotToolOAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotToolOAuth")
            .field("policy", &self.policy)
            .field("attempt_ttl_secs", &self.attempt_ttl_secs)
            .field("token_deadline_secs", &self.token_deadline_secs)
            .field("revoke_deadline_secs", &self.revoke_deadline_secs)
            .finish()
    }
}

impl Default for BotToolOAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl BotToolOAuth {
    /// Creates an OAuth 2.1 manager using `OAuthSecurityPolicy::strict()`.
    pub fn new() -> Self {
        Self::with_policy(OAuthSecurityPolicy::strict())
    }

    /// Creates an OAuth 2.1 manager with an explicit security policy.
    pub fn with_policy(policy: OAuthSecurityPolicy) -> Self {
        Self {
            policy,
            attempts: Arc::new(Mutex::new(HashMap::new())),
            credentials: Arc::new(Mutex::new(HashMap::new())),
            refresh_locks: Arc::new(Mutex::new(HashMap::new())),
            attempt_ttl_secs: ATTEMPT_TTL_SECS,
            token_deadline_secs: TOKEN_DEADLINE_SECS,
            revoke_deadline_secs: REVOKE_DEADLINE_SECS,
        }
    }

    /// Overrides the attempt TTL (used in tests to verify attempt expiration deterministically).
    pub fn with_attempt_ttl_secs(mut self, secs: u64) -> Self {
        self.attempt_ttl_secs = secs;
        self
    }

    /// Returns the active SSRF security policy.
    pub const fn policy(&self) -> OAuthSecurityPolicy {
        self.policy
    }

    fn refresh_lock_for(&self, credential_id: &str) -> Result<Arc<AsyncMutex<()>>> {
        let mut map = self.refresh_locks.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth refresh lock table poisoned.")
        })?;
        Ok(map
            .entry(credential_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone())
    }

    /// Discovers RFC 8414 metadata at `<issuer>/.well-known/oauth-authorization-server`
    /// under this manager's configured SSRF policy.
    pub async fn discover_metadata(&self, issuer: &str) -> Result<OAuthServerMetadata> {
        self.discover_metadata_with_policy(issuer, self.policy).await
    }

    /// Discovers RFC 8414 metadata at `<issuer>/.well-known/oauth-authorization-server`
    /// under an explicit SSRF policy (never looser than `self.policy`).
    pub async fn discover_metadata_with_policy(
        &self,
        issuer: &str,
        requested_policy: OAuthSecurityPolicy,
    ) -> Result<OAuthServerMetadata> {
        let effective = if requested_policy.allows_loopback() && self.policy.allows_loopback() {
            OAuthSecurityPolicy::allow_loopback_for_tests()
        } else {
            OAuthSecurityPolicy::strict()
        };
        let trimmed = issuer.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(OrcaBotsError::oauth(
                "invalid_issuer",
                "OAuth issuer URL must be non-empty.",
            ));
        }
        let well_known = format!("{trimmed}/.well-known/oauth-authorization-server");
        let (url, addrs) = resolve_and_validate_oauth_url(&well_known, effective).await?;
        let client = build_pinned_oauth_client(
            &url,
            &addrs,
            Duration::from_secs(self.token_deadline_secs),
        )?;
        let resp = client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(OrcaBotsError::oauth(
                "discovery_failed",
                format!(
                    "RFC 8414 metadata discovery failed with HTTP {}.",
                    resp.status().as_u16()
                ),
            ));
        }
        let meta: OAuthServerMetadata = resp.json().await?;
        validate_oauth_endpoint_url(&meta.authorization_endpoint, effective)?;
        validate_oauth_endpoint_url(&meta.token_endpoint, effective)?;
        if let Some(ref reg) = meta.registration_endpoint {
            validate_oauth_endpoint_url(reg, effective)?;
        }
        if let Some(ref rev) = meta.revocation_endpoint {
            validate_oauth_endpoint_url(rev, effective)?;
        }
        Ok(meta)
    }

    /// Registers a client dynamically at an RFC 7591 registration endpoint with SSRF protection.
    pub async fn register_dynamic_client(
        &self,
        registration_endpoint: &str,
        req: &DynamicClientRegistrationRequest,
    ) -> Result<DynamicClientRegistrationResponse> {
        if req.client_name.trim().is_empty() || req.redirect_uris.is_empty() {
            return Err(OrcaBotsError::oauth(
                "invalid_dcr_request",
                "RFC 7591 DCR requires non-empty client_name and at least one redirect_uri.",
            ));
        }
        let (url, addrs) = resolve_and_validate_oauth_url(registration_endpoint, self.policy).await?;
        let client = build_pinned_oauth_client(
            &url,
            &addrs,
            Duration::from_secs(self.token_deadline_secs),
        )?;
        let resp = client
            .post(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(req)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(OrcaBotsError::oauth(
                "dcr_failed",
                format!("RFC 7591 registration failed with HTTP {}.", resp.status().as_u16()),
            ));
        }
        let parsed: DynamicClientRegistrationResponse = resp.json().await?;
        if parsed.client_id.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "dcr_failed",
                "RFC 7591 registration response returned an empty client_id.",
            ));
        }
        Ok(parsed)
    }

    /// Starts an OAuth 2.1 + PKCE S256 authorization flow carrying RFC 8707 `resource`.
    pub fn begin_authorization(
        &self,
        credential_id: impl Into<String>,
        config: OAuthProviderConfig,
    ) -> Result<OAuthAuthorizationStart> {
        let credential_id = credential_id.into();
        if credential_id.trim().is_empty() || config.client_id.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "invalid_config",
                "credential_id and client_id must be non-empty.",
            ));
        }
        if config.issuer.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "invalid_config",
                "OAuth issuer must be non-empty for RFC 9207 verification.",
            ));
        }
        let mut auth_url = validate_oauth_endpoint_url(&config.authorization_endpoint, self.policy)?;
        validate_oauth_endpoint_url(&config.token_endpoint, self.policy)?;
        if let Some(ref rev) = config.revocation_endpoint {
            validate_oauth_endpoint_url(rev, self.policy)?;
        }
        let resource = validate_resource_indicator(&config.resource)?;

        let pkce = generate_pkce_pair()?;
        let state = random_base64url(OAUTH_STATE_RANDOM_BYTES)?;
        let now = now_epoch_ms();
        let expires_at_ms = now.saturating_add((self.attempt_ttl_secs as i64).saturating_mul(1000));

        {
            let mut pairs = auth_url.query_pairs_mut();
            pairs.append_pair("response_type", "code");
            pairs.append_pair("client_id", &config.client_id);
            pairs.append_pair("redirect_uri", &config.redirect_uri);
            pairs.append_pair("state", &state);
            pairs.append_pair("code_challenge", &pkce.code_challenge);
            pairs.append_pair("code_challenge_method", &pkce.code_challenge_method);
            pairs.append_pair("resource", &resource);
            if !config.scopes.is_empty() {
                pairs.append_pair("scope", &config.scopes.join(" "));
            }
        }

        let mut attempts = self.attempts.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth attempt store mutex poisoned.")
        })?;
        attempts.retain(|_, v| v.expires_at_ms > now);
        attempts.insert(
            state.clone(),
            PendingAuthAttempt {
                credential_id,
                config: OAuthProviderConfig { resource, ..config },
                code_verifier: pkce.code_verifier,
                expires_at_ms,
            },
        );

        Ok(OAuthAuthorizationStart {
            state,
            authorization_url: auth_url.to_string(),
            code_challenge: pkce.code_challenge,
            expires_at_ms,
        })
    }

    /// Completes an OAuth 2.1 authorization callback:
    /// 1. Consumes & checks non-expired attempt by `state` (`ATTEMPT_TTL_SECS = 300`).
    /// 2. Enforces strict byte-for-byte RFC 9207 issuer equality (`callback.iss == expected_issuer`).
    /// 3. Exchanges `code` + PKCE `code_verifier` + RFC 8707 `resource` at `token_endpoint`
    ///    within `TOKEN_DEADLINE_SECS = 15` under SSRF protection.
    pub async fn complete_authorization(
        &self,
        callback: OAuthCallbackParams,
    ) -> Result<OAuthTokenRecord> {
        if callback.code.trim().is_empty() || callback.state.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "invalid_callback",
                "OAuth callback requires non-empty code and state.",
            ));
        }

        let now = now_epoch_ms();
        let attempt = {
            let mut attempts = self.attempts.lock().map_err(|_| {
                OrcaBotsError::oauth("lock_poisoned", "OAuth attempt store mutex poisoned.")
            })?;
            attempts.remove(&callback.state)
        };
        let Some(attempt) = attempt else {
            return Err(OrcaBotsError::oauth(
                "invalid_state",
                "Unknown or already-consumed OAuth authorization state.",
            ));
        };
        if now > attempt.expires_at_ms {
            return Err(OrcaBotsError::oauth(
                "attempt_expired",
                "OAuth authorization attempt exceeded 5-minute TTL.",
            ));
        }

        // RFC 9207 exact-string issuer check (rejects trailing slash, case, or missing iss).
        let Some(cb_iss) = callback.iss.as_deref() else {
            return Err(OrcaBotsError::oauth(
                "issuer_missing",
                "OAuth callback is missing required RFC 9207 'iss' parameter.",
            ));
        };
        if cb_iss.as_bytes() != attempt.config.issuer.as_bytes() {
            return Err(OrcaBotsError::oauth(
                "issuer_mismatch",
                format!(
                    "RFC 9207 issuer mismatch: expected exact string '{}', got '{}'.",
                    attempt.config.issuer, cb_iss
                ),
            ));
        }

        let (token_url, addrs) =
            resolve_and_validate_oauth_url(&attempt.config.token_endpoint, self.policy).await?;
        let client = build_pinned_oauth_client(
            &token_url,
            &addrs,
            Duration::from_secs(self.token_deadline_secs),
        )?;

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", &callback.code),
            ("redirect_uri", &attempt.config.redirect_uri),
            ("client_id", &attempt.config.client_id),
            ("code_verifier", &attempt.code_verifier),
            ("resource", &attempt.config.resource),
        ];
        if let Some(ref secret) = attempt.config.client_secret {
            form.push(("client_secret", secret.as_str()));
        }

        let resp = client
            .post(token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(OrcaBotsError::oauth(
                "token_exchange_failed",
                format!(
                    "OAuth token exchange failed with HTTP {}.",
                    resp.status().as_u16()
                ),
            ));
        }
        let raw: RawTokenResponse = resp.json().await?;
        if raw.access_token.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "token_exchange_failed",
                "OAuth token response returned an empty access_token.",
            ));
        }

        let issued_now = now_epoch_ms();
        let expires_in_secs = raw.expires_in.unwrap_or(3600);
        let record = OAuthTokenRecord {
            credential_id: attempt.credential_id.clone(),
            access_token: raw.access_token,
            refresh_token: raw.refresh_token,
            token_type: raw.token_type.unwrap_or_else(|| "Bearer".to_string()),
            expires_at_ms: issued_now.saturating_add((expires_in_secs as i64).saturating_mul(1000)),
            scope: raw.scope,
            resource: attempt.config.resource.clone(),
        };

        let mut creds = self.credentials.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
        })?;
        creds.insert(
            attempt.credential_id,
            StoredCredentialEntry {
                config: attempt.config,
                token: record.clone(),
            },
        );
        Ok(record)
    }

    /// Directly seeds a host-side OAuth token entry (useful for restored host vault state & tests).
    pub fn store_token_for_credential(
        &self,
        config: OAuthProviderConfig,
        token: OAuthTokenRecord,
    ) -> Result<()> {
        validate_oauth_endpoint_url(&config.token_endpoint, self.policy)?;
        validate_resource_indicator(&config.resource)?;
        let mut creds = self.credentials.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
        })?;
        creds.insert(
            token.credential_id.clone(),
            StoredCredentialEntry { config, token },
        );
        Ok(())
    }

    /// Reads the current host-side token record without mutating it.
    pub fn get_token_record(&self, credential_id: &str) -> Result<Option<OAuthTokenRecord>> {
        let creds = self.credentials.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
        })?;
        Ok(creds.get(credential_id).map(|e| e.token.clone()))
    }

    /// Returns a valid access token, proactively refreshing when within `REFRESH_MARGIN_SECS` (60s)
    /// of expiration.
    pub async fn get_valid_access_token(&self, credential_id: &str) -> Result<String> {
        let now = now_epoch_ms();
        let margin_ms = (REFRESH_MARGIN_SECS as i64).saturating_mul(1000);
        let maybe_fresh = {
            let creds = self.credentials.lock().map_err(|_| {
                OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
            })?;
            let Some(entry) = creds.get(credential_id) else {
                return Err(OrcaBotsError::oauth(
                    "credential_not_found",
                    format!("No OAuth token stored for credential '{credential_id}'."),
                ));
            };
            if entry.token.expires_at_ms > now.saturating_add(margin_ms) {
                Some(entry.token.access_token.clone())
            } else {
                None
            }
        };

        if let Some(token) = maybe_fresh {
            return Ok(token);
        }
        self.force_refresh(credential_id).await
    }

    /// Forces an OAuth 2.1 refresh-token exchange carrying RFC 8707 `resource` under a
    /// per-credential single-flight lock within `TOKEN_DEADLINE_SECS` (15s).
    pub async fn force_refresh(&self, credential_id: &str) -> Result<String> {
        let lock = self.refresh_lock_for(credential_id)?;
        let _guard = lock.lock().await;

        let entry = {
            let creds = self.credentials.lock().map_err(|_| {
                OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
            })?;
            creds.get(credential_id).cloned().ok_or_else(|| {
                OrcaBotsError::oauth(
                    "credential_not_found",
                    format!("No OAuth token stored for credential '{credential_id}'."),
                )
            })?
        };
        let Some(ref refresh_token) = entry.token.refresh_token else {
            return Err(OrcaBotsError::oauth(
                "sign_in_needed",
                format!("OAuth credential '{credential_id}' has no refresh_token."),
            ));
        };

        let (token_url, addrs) =
            resolve_and_validate_oauth_url(&entry.config.token_endpoint, self.policy).await?;
        let client = build_pinned_oauth_client(
            &token_url,
            &addrs,
            Duration::from_secs(self.token_deadline_secs),
        )?;

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("client_id", &entry.config.client_id),
            ("resource", &entry.config.resource),
        ];
        if let Some(ref secret) = entry.config.client_secret {
            form.push(("client_secret", secret.as_str()));
        }

        let resp = client
            .post(token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(OrcaBotsError::oauth(
                "refresh_failed",
                format!(
                    "OAuth token refresh failed with HTTP {}.",
                    resp.status().as_u16()
                ),
            ));
        }
        let raw: RawTokenResponse = resp.json().await?;
        if raw.access_token.trim().is_empty() {
            return Err(OrcaBotsError::oauth(
                "refresh_failed",
                "OAuth refresh response returned an empty access_token.",
            ));
        }

        let issued_now = now_epoch_ms();
        let expires_in_secs = raw.expires_in.unwrap_or(3600);
        let new_token = OAuthTokenRecord {
            credential_id: credential_id.to_string(),
            access_token: raw.access_token.clone(),
            refresh_token: raw.refresh_token.or_else(|| entry.token.refresh_token.clone()),
            token_type: raw.token_type.unwrap_or(entry.token.token_type),
            expires_at_ms: issued_now.saturating_add((expires_in_secs as i64).saturating_mul(1000)),
            scope: raw.scope.or(entry.token.scope),
            resource: entry.config.resource.clone(),
        };

        let mut creds = self.credentials.lock().map_err(|_| {
            OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
        })?;
        creds.insert(
            credential_id.to_string(),
            StoredCredentialEntry {
                config: entry.config,
                token: new_token,
            },
        );
        Ok(raw.access_token)
    }

    /// Sends an RFC 7009 token revocation request within `REVOKE_DEADLINE_SECS` (5s).
    pub async fn revoke_token(
        &self,
        revocation_endpoint: &str,
        client_id: &str,
        client_secret: Option<&str>,
        token: &str,
        token_type_hint: Option<&str>,
    ) -> Result<()> {
        let (revoke_url, addrs) =
            resolve_and_validate_oauth_url(revocation_endpoint, self.policy).await?;
        let client = build_pinned_oauth_client(
            &revoke_url,
            &addrs,
            Duration::from_secs(self.revoke_deadline_secs),
        )?;
        let mut form: Vec<(&str, &str)> = vec![("token", token), ("client_id", client_id)];
        if let Some(hint) = token_type_hint {
            form.push(("token_type_hint", hint));
        }
        if let Some(secret) = client_secret {
            form.push(("client_secret", secret));
        }
        let resp = client.post(revoke_url).form(&form).send().await?;
        if !resp.status().is_success() {
            return Err(OrcaBotsError::oauth(
                "revoke_failed",
                format!(
                    "RFC 7009 token revocation failed with HTTP {}.",
                    resp.status().as_u16()
                ),
            ));
        }
        Ok(())
    }

    /// Deletes a stored host credential immediately and attempts RFC 7009 revocation
    /// (preferring `refresh_token` if present, else `access_token`) within 5 seconds.
    pub async fn revoke_and_delete(&self, credential_id: &str) -> Result<bool> {
        let removed = {
            let mut creds = self.credentials.lock().map_err(|_| {
                OrcaBotsError::oauth("lock_poisoned", "OAuth credential store mutex poisoned.")
            })?;
            creds.remove(credential_id)
        };
        let Some(entry) = removed else {
            return Ok(false);
        };
        if let Some(ref endpoint) = entry.config.revocation_endpoint {
            let (tok, hint) = match entry.token.refresh_token.as_deref() {
                Some(rt) => (rt, Some("refresh_token")),
                None => (entry.token.access_token.as_str(), Some("access_token")),
            };
            self.revoke_token(
                endpoint,
                &entry.config.client_id,
                entry.config.client_secret.as_deref(),
                tok,
                hint,
            )
            .await?;
        }
        Ok(true)
    }
}
