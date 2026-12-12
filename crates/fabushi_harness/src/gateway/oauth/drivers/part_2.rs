use super::*;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceTokenResponse {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token_expires_in: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_name: Option<String>,
}

impl std::fmt::Debug for DeviceTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("refresh_token_expires_in", &self.refresh_token_expires_in)
            .field("org_id", &self.org_id)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTokenPollOutcome {
    Pending,
    SlowDown { extra_secs: u64 },
    Authorized(DeviceTokenResponse),
    AccessDenied,
    ExpiredToken,
    SsoRequired { sso_url: Option<String> },
    SignedOut(String),
}

pub async fn start_device_authorization(
    client: &reqwest::Client,
    req: &DeviceAuthRequest,
) -> Result<DeviceCodeResponse, DriverError> {
    let mut form: BTreeMap<String, String> = BTreeMap::new();
    form.insert("client_id".to_string(), req.client_id.clone());
    if let Some(ref scope) = req.scope {
        form.insert("scope".to_string(), scope.clone());
    }
    if req.supports_org_scope {
        form.insert("supports_org_scope".to_string(), "true".to_string());
    }
    for (k, v) in &req.extra_params {
        form.insert(k.clone(), v.clone());
    }

    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(&req.device_code_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("device authorization request timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(DriverError::Upstream {
            status: status.as_u16(),
            detail: crate::gateway::subscriptions::redact_oauth_error_body(&body),
        });
    }
    serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid device code JSON: {e}")))
}

pub async fn poll_device_token_once(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    device_code: &str,
) -> Result<DeviceTokenPollOutcome, DriverError> {
    let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", client_id),
        ("device_code", device_code),
    ];
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("device token poll timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);

    if status == 403 {
        let code = val.get("error").and_then(Value::as_str).unwrap_or("");
        if code.eq_ignore_ascii_case("sso_required") || code.eq_ignore_ascii_case("SsoRequired") {
            let sso_url = val
                .get("sso_url")
                .or_else(|| val.get("url"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            return Ok(DeviceTokenPollOutcome::SsoRequired { sso_url });
        }
    }

    if let Some(err) = val.get("error").and_then(Value::as_str) {
        return match err {
            "authorization_pending" => Ok(DeviceTokenPollOutcome::Pending),
            "slow_down" => Ok(DeviceTokenPollOutcome::SlowDown { extra_secs: 5 }),
            "access_denied" => Ok(DeviceTokenPollOutcome::AccessDenied),
            "expired_token" => Ok(DeviceTokenPollOutcome::ExpiredToken),
            "invalid_grant" => Ok(DeviceTokenPollOutcome::SignedOut(
                "Reconnect workspace to continue".to_string(),
            )),
            other => Err(DriverError::Upstream {
                status,
                detail: other.to_string(),
            }),
        };
    }

    if status == 401 {
        return Ok(DeviceTokenPollOutcome::SignedOut(
            "Reconnect workspace to continue".to_string(),
        ));
    }

    if !(200..300).contains(&status) {
        return Err(DriverError::Upstream {
            status,
            detail: crate::gateway::subscriptions::redact_oauth_error_body(&body),
        });
    }

    let token: DeviceTokenResponse = serde_json::from_value(val)
        .map_err(|e| DriverError::InvalidInput(format!("invalid device token JSON: {e}")))?;
    Ok(DeviceTokenPollOutcome::Authorized(token))
}

// --- Sign in with ChatGPT (Dynamic OAuth PKCE Token Sharing + RS256 JWKS Verify) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkRsaKey {
    pub kty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub key_use: Option<String>,
    pub n: String,
    pub e: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocument {
    pub keys: Vec<JwkRsaKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedIdTokenClaims {
    pub sub: Option<String>,
    pub email: Option<String>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub exp: i64,
    pub account_id: Option<String>,
    pub raw_claims: Value,
}

/// Verifies an RS256 JWT ID token cryptographically against a JWKS document using
/// `ring::signature::RsaPublicKeyComponents` (`RSA_PKCS1_2048_8192_SHA256`), matching
/// `kid` and validating `alg`, `exp`, optional `iss`, and optional `aud`.
pub fn verify_rs256_jwt_with_jwks(
    id_token: &str,
    jwks: &JwksDocument,
    now_secs: i64,
    expected_issuer: Option<&str>,
    expected_audience: Option<&str>,
) -> Result<VerifiedIdTokenClaims, DriverError> {
    let mut parts = id_token.trim().split('.');
    let hdr_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing header".to_string()))?;
    let pay_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing payload".to_string()))?;
    let sig_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing signature".to_string()))?;
    if parts.next().is_some() {
        return Err(DriverError::IdTokenInvalid(
            "expected exactly 3 JWT segments".to_string(),
        ));
    }

    let hdr_bytes = URL_SAFE_NO_PAD
        .decode(hdr_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("header base64url: {e}")))?;
    let hdr: Value = serde_json::from_slice(&hdr_bytes)
        .map_err(|e| DriverError::IdTokenInvalid(format!("header JSON: {e}")))?;
    let alg = hdr.get("alg").and_then(Value::as_str).unwrap_or_default();
    if alg != "RS256" {
        return Err(DriverError::IdTokenInvalid(format!(
            "unsupported JWT alg '{alg}' (expected RS256)"
        )));
    }
    let kid = hdr.get("kid").and_then(Value::as_str);

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("signature base64url: {e}")))?;
    let signing_input = format!("{hdr_b64}.{pay_b64}");

    let candidates: Vec<&JwkRsaKey> = jwks
        .keys
        .iter()
        .filter(|k| k.kty == "RSA")
        .filter(|k| match kid {
            Some(want) => k.kid.as_deref() == Some(want),
            None => true,
        })
        .collect();
    if candidates.is_empty() {
        return Err(DriverError::IdTokenInvalid(format!(
            "no matching RSA JWK found for kid {:?}",
            kid
        )));
    }

    let mut verified = false;
    for key in candidates {
        let Ok(n_bytes) = URL_SAFE_NO_PAD.decode(key.n.as_bytes()) else {
            continue;
        };
        let Ok(e_bytes) = URL_SAFE_NO_PAD.decode(key.e.as_bytes()) else {
            continue;
        };
        let pub_key = RsaPublicKeyComponents {
            n: n_bytes,
            e: e_bytes,
        };
        if pub_key
            .verify(
                &RSA_PKCS1_2048_8192_SHA256,
                signing_input.as_bytes(),
                &sig_bytes,
            )
            .is_ok()
        {
            verified = true;
            break;
        }
    }
    if !verified {
        return Err(DriverError::IdTokenInvalid(
            "RS256 signature verification failed".to_string(),
        ));
    }

    let pay_bytes = URL_SAFE_NO_PAD
        .decode(pay_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("payload base64url: {e}")))?;
    let claims: Value = serde_json::from_slice(&pay_bytes)
        .map_err(|e| DriverError::IdTokenInvalid(format!("payload JSON: {e}")))?;

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| DriverError::IdTokenInvalid("missing exp claim".to_string()))?;
    if now_secs > exp + 60 {
        return Err(DriverError::IdTokenInvalid(format!(
            "ID token expired (exp={exp}, now={now_secs})"
        )));
    }

    let issuer = claims
        .get("iss")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    if let Some(want_iss) = expected_issuer
        && issuer.as_deref() != Some(want_iss)
    {
        return Err(DriverError::IdTokenInvalid(format!(
            "issuer mismatch: expected '{want_iss}', got {:?}",
            issuer
        )));
    }

    let audience = claims.get("aud").and_then(|a| {
        a.as_str().map(ToOwned::to_owned).or_else(|| {
            a.as_array()
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
    });
    if let Some(want_aud) = expected_audience {
        let aud_ok = match claims.get("aud") {
            Some(Value::String(s)) => s == want_aud,
            Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(want_aud)),
            _ => false,
        };
        if !aud_ok {
            return Err(DriverError::IdTokenInvalid(format!(
                "audience mismatch: expected '{want_aud}'"
            )));
        }
    }

    let account_id = claims
        .get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .or_else(|| claims.get("account_id").and_then(Value::as_str))
        .map(ToOwned::to_owned);

    Ok(VerifiedIdTokenClaims {
        sub: claims
            .get("sub")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        email: claims
            .get("email")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        issuer,
        audience,
        exp,
        account_id,
        raw_claims: claims,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatGptSignInPlan {
    NewDynamicAccount,
    ReconnectExpired {
        saved_client_id: String,
        login_hint: Option<String>,
    },
}

/// Tracks expired ChatGPT dynamic OAuth `client_id`s (e.g. after `invalid_grant`) so
/// re-signing in distinguishes:
/// - Healthy active connection -> register a fresh `dynamic_agent_client` for multi-account.
/// - Expired active connection -> reuse `saved_client_id` + `login_hint` and verify the
///   callback `client_id` matches.
#[derive(Clone, Default)]
pub struct ChatGptExpiredClientTracker {
    pub(super) expired_ids: Arc<RwLock<HashSet<String>>>,
}

impl ChatGptExpiredClientTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self, client_id: &str) {
        self.expired_ids.write().remove(client_id.trim());
    }

    pub fn is_expired(&self, client_id: &str) -> bool {
        self.expired_ids.read().contains(client_id.trim())
    }

    pub fn resolve_signin_plan(
        &self,
        active_client_id: Option<&str>,
        active_email: Option<&str>,
    ) -> ChatGptSignInPlan {
        if let Some(cid) = active_client_id.map(str::trim).filter(|s| !s.is_empty())
            && self.is_expired(cid)
        {
            return ChatGptSignInPlan::ReconnectExpired {
                saved_client_id: cid.to_string(),
                login_hint: active_email
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            };
        }
        ChatGptSignInPlan::NewDynamicAccount
    }

    pub fn verify_reconnect_callback(
        plan: &ChatGptSignInPlan,
        callback_client_id: Option<&str>,
    ) -> Result<(), DriverError> {
        if let ChatGptSignInPlan::ReconnectExpired {
            saved_client_id, ..
        } = plan
        {
            let actual = callback_client_id.map(str::trim).unwrap_or("");
            if actual != saved_client_id {
                return Err(DriverError::ReconnectClientMismatch {
                    expected: saved_client_id.clone(),
                    actual: actual.to_string(),
                });
            }
        }
        Ok(())
    }
}

pub fn build_chatgpt_authorize_url(
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
    host_uuid: &str,
    plan: &ChatGptSignInPlan,
) -> Result<String, DriverError> {
    let mut url =
        Url::parse(CHATGPT_AUTHORIZE_URL).map_err(|e| DriverError::InvalidInput(e.to_string()))?;
    let client_id = match plan {
        ChatGptSignInPlan::NewDynamicAccount => CHATGPT_DYNAMIC_CLIENT_ID,
        ChatGptSignInPlan::ReconnectExpired {
            saved_client_id, ..
        } => saved_client_id.as_str(),
    };
    let host_urn = if host_uuid.starts_with("urn:uuid:") {
        host_uuid.to_string()
    } else {
        format!("urn:uuid:{host_uuid}")
    };
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", CHATGPT_TOKEN_SHARING_SCOPE)
            .append_pair("resource", CHATGPT_RESOURCE_URL)
            .append_pair("ext_agent_host_id", &host_urn)
            .append_pair("state", state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", pkce.method);
        if let ChatGptSignInPlan::ReconnectExpired {
            login_hint: Some(email),
            ..
        } = plan
        {
            q.append_pair("login_hint", email);
        }
    }
    Ok(url.to_string())
}

pub fn chatgpt_request_headers(
    session_id: &str,
    thread_id: &str,
    request_id: &str,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("session-id".to_string(), session_id.to_string());
    headers.insert("thread-id".to_string(), thread_id.to_string());
    headers.insert("x-client-request-id".to_string(), request_id.to_string());
    headers.insert("Accept-Encoding".to_string(), "zstd".to_string());
    headers
}

pub fn is_chatgpt_non_retryable_sharing_error(code: &str) -> bool {
    let lo = code.trim().to_ascii_lowercase();
    lo == "subscription_sharing_usage_limit_exceeded"
        || lo == "subscription_sharing_workplace_individual_usage_limit_exceeded"
        || lo.starts_with("chatpass_v2_")
}

// --- OpenAI Codex Legacy (Browser PKCE 1455 -> 1457 + Headless Device Flow) ---

pub async fn start_codex_browser_loopback(
    expected_state: String,
) -> Result<LoopbackServerHandle, DriverError> {
    start_codex_browser_loopback_with_ports(
        expected_state,
        CODEX_PRIMARY_PORT,
        CODEX_FALLBACK_PORT,
        CODEX_BIND_MAX_RETRIES,
    )
    .await
}

pub async fn start_codex_browser_loopback_with_ports(
    expected_state: String,
    primary_port: u16,
    fallback_port: u16,
    max_retries: usize,
) -> Result<LoopbackServerHandle, DriverError> {
    start_loopback_listener(
        expected_state,
        LoopbackBindOptions {
            preferred_port: Some(primary_port),
            fallback_port: Some(fallback_port),
            callback_path: "/auth/callback".to_string(),
            cancel_existing_on_busy: true,
            max_retries,
            retry_delay_ms: 200,
            enable_fragment_bootstrap: false,
        },
    )
    .await
    .map_err(|e| DriverError::Loopback(e.to_string()))
}

/// Computes Codex headless device-code poll delay with the mandatory 3-second safety margin.
pub fn codex_device_poll_delay_ms(interval_secs: u64) -> u64 {
    interval_secs
        .max(1)
        .saturating_mul(1_000)
        .saturating_add(CODEX_DEVICE_POLL_SAFETY_MARGIN_MS)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexDeviceCodeResponse {
    pub device_auth_id: String,
    pub user_code: String,
    #[serde(default = "default_device_interval")]
    pub interval: u64,
    #[serde(default = "default_codex_verify_uri")]
    pub verification_uri: String,
}

pub(super) fn default_codex_verify_uri() -> String {
    CODEX_DEVICE_VERIFY_URL.to_string()
}

pub async fn start_codex_device_code(
    client: &reqwest::Client,
    usercode_url: Option<&str>,
    client_id: &str,
) -> Result<CodexDeviceCodeResponse, DriverError> {
    let url = usercode_url.unwrap_or(CODEX_DEVICE_USERCODE_URL);
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(url)
            .json(&json!({ "client_id": client_id }))
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("Codex device usercode request timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(DriverError::Upstream {
            status: status.as_u16(),
            detail: crate::gateway::subscriptions::redact_oauth_error_body(&body),
        });
    }
    serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid Codex device usercode JSON: {e}")))
}

/// Polls Codex `/api/accounts/deviceauth/token`, tolerating HTTP 403 and 404 as `Pending`
/// per OpenAI's Codex headless device-auth specification.
pub async fn poll_codex_device_token_once(
    client: &reqwest::Client,
    token_url: Option<&str>,
    device_auth_id: &str,
    user_code: &str,
) -> Result<DeviceTokenPollOutcome, DriverError> {
    let url = token_url.unwrap_or(CODEX_DEVICE_TOKEN_URL);
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(url)
            .json(&json!({
                "device_auth_id": device_auth_id,
                "user_code": user_code,
            }))
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("Codex device token poll timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status_code = resp.status();
    let status = status_code.as_u16();
    if status == 403 || status == 404 {
        return Ok(DeviceTokenPollOutcome::Pending);
    }
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status_code.is_success() {
        return Err(DriverError::Upstream {
            status,
            detail: crate::gateway::subscriptions::redact_oauth_error_body(&body),
        });
    }
    let tok: DeviceTokenResponse = serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid Codex device token JSON: {e}")))?;
    Ok(DeviceTokenPollOutcome::Authorized(tok))
}

pub fn codex_request_headers(
    account_id: Option<&str>,
    session_id: &str,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("originator".to_string(), "opencode".to_string());
    if let Some(acct) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.insert("chatgpt-account-id".to_string(), acct.to_string());
    }
    headers.insert("session-id".to_string(), session_id.to_string());
    headers
}

// --- GitHub Copilot (Enterprise Form + /copilot_internal/user Entitlement + Auto Router) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotEntitlement {
    pub chat_enabled: bool,
    pub can_signup_for_limited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sku: Option<String>,
}

impl Default for CopilotEntitlement {
    fn default() -> Self {
        Self {
            chat_enabled: true,
            can_signup_for_limited: false,
            api_endpoint: None,
            sku: None,
        }
    }
}
