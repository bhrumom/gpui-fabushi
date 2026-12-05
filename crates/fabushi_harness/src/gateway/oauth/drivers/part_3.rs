use super::*;

/// Calls `<base_url>/copilot_internal/user` to inspect Copilot entitlement & dynamic API host.
/// Crucial OpenCode rule: ONLY an explicit `chat_enabled == false` blocks login; transient
/// network/HTTP errors do NOT deny sign-in (returning default entitlement instead).
pub async fn verify_copilot_entitlement(
    client: &reqwest::Client,
    base_url: &str,
    oauth_token: &str,
) -> Result<CopilotEntitlement, DriverError> {
    let url = format!(
        "{}/copilot_internal/user",
        base_url.trim().trim_end_matches('/')
    );
    let send_res = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .get(&url)
            .bearer_auth(oauth_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "opencode-fabushi/2.0")
            .send(),
    )
    .await;

    let Ok(Ok(resp)) = send_res else {
        return Ok(CopilotEntitlement::default());
    };
    if !resp.status().is_success() {
        return Ok(CopilotEntitlement::default());
    }
    let Ok(val) = resp.json::<Value>().await else {
        return Ok(CopilotEntitlement::default());
    };

    let chat_enabled_explicit = val.get("chat_enabled").and_then(Value::as_bool);
    let can_signup = val
        .get("can_signup_for_limited")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let api_endpoint = val
        .get("endpoints")
        .and_then(|e| e.get("api"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let sku = val
        .get("copilot_plan")
        .or_else(|| val.get("sku"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    if chat_enabled_explicit == Some(false) {
        let message = if can_signup {
            "Copilot Chat is not active; sign up for GitHub Copilot Free at https://github.com/github-copilot/signup".to_string()
        } else {
            "GitHub Copilot Chat is disabled for this account; ask your organization admin for a Copilot seat".to_string()
        };
        return Err(DriverError::CopilotNotEntitled {
            can_signup_for_limited: can_signup,
            message,
        });
    }

    Ok(CopilotEntitlement {
        chat_enabled: chat_enabled_explicit.unwrap_or(true),
        can_signup_for_limited: can_signup,
        api_endpoint,
        sku,
    })
}

pub fn copilot_request_headers(
    session_token: &str,
    interaction_type: &str,
    initiator: &str,
    has_vision: bool,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Copilot-Session-Token".to_string(),
        session_token.to_string(),
    );
    headers.insert(
        "X-Interaction-Type".to_string(),
        interaction_type.to_string(),
    );
    headers.insert("x-initiator".to_string(), initiator.to_string());
    if has_vision {
        headers.insert("Copilot-Vision-Request".to_string(), "true".to_string());
    }
    headers
}

pub fn copilot_auto_router_url(api_base: &str) -> String {
    format!("{}/auto", api_base.trim().trim_end_matches('/'))
}

pub fn copilot_env_token(env_lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    env_lookup("COPILOT_GITHUB_TOKEN")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// --- Google AI Ultra Plan (PKCE S256 + RFC 9449 DPoP + Re-consent + URL Rewrite + 401 Retry) ---

/// Tracks whether Google omitted `refresh_token` on a previous sign-in so the next
/// authorize URL automatically includes `prompt=consent`.
#[derive(Clone, Default)]
pub struct GoogleAiPlanReconsentStore {
    pub(super) reconsent_required: Arc<RwLock<HashMap<String, bool>>>,
}

impl GoogleAiPlanReconsentStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_reconsent_required(&self, key: &str) -> bool {
        self.reconsent_required
            .read()
            .get(key)
            .copied()
            .unwrap_or(false)
    }

    pub fn set_reconsent_required(&self, key: impl Into<String>, required: bool) {
        self.reconsent_required
            .write()
            .insert(key.into(), required);
    }
}

pub fn build_google_ai_plan_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
    reconsent_required: bool,
) -> Result<String, DriverError> {
    let mut url = Url::parse(GOOGLE_OAUTH_AUTHORIZE_URL)
        .map_err(|e| DriverError::InvalidInput(e.to_string()))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", GOOGLE_AI_PLAN_SCOPE)
            .append_pair("access_type", "offline")
            .append_pair("state", state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", pkce.method);
        if reconsent_required {
            q.append_pair("prompt", "consent");
        }
    }
    Ok(url.to_string())
}

/// Validates that a Google AI Ultra token exchange returned a non-empty `refresh_token`.
/// If absent, marks `reconsent_required = true` in `store` so the next login forces `prompt=consent`.
pub fn enforce_google_refresh_token_presence<'a>(
    refresh_token: Option<&'a str>,
    store_key: &str,
    store: &GoogleAiPlanReconsentStore,
) -> Result<&'a str, DriverError> {
    match refresh_token.map(str::trim).filter(|s| !s.is_empty()) {
        Some(rt) => {
            store.set_reconsent_required(store_key, false);
            Ok(rt)
        }
        None => {
            store.set_reconsent_required(store_key, true);
            Err(DriverError::GoogleReconsentRequired)
        }
    }
}

/// Immediately verifies the newly minted DPoP-bound refresh token against Google's token
/// endpoint right after sign-in, retrying up to 2x on `use_dpop_nonce` / `invalid_dpop_proof`.
pub async fn verify_google_dpop_refresh_at_signin(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    refresh_token: &str,
    key_pair: &DpopKeyPair,
) -> Result<DpopRetryResult<Value>, DriverError> {
    let url_owned = token_url.to_string();
    let cid = client_id.to_string();
    let rt = refresh_token.to_string();
    let result = execute_dpop_request_with_retry(
        key_pair,
        "POST",
        token_url,
        None,
        None,
        None,
        move |proof| {
            let client = client.clone();
            let url = url_owned.clone();
            let cid = cid.clone();
            let rt = rt.clone();
            async move {
                let form = [
                    ("grant_type", "refresh_token"),
                    ("client_id", cid.as_str()),
                    ("refresh_token", rt.as_str()),
                ];
                let resp = tokio::time::timeout(
                    Duration::from_secs(15),
                    client
                        .post(&url)
                        .header(DPOP_HEADER_NAME, proof)
                        .form(&form)
                        .send(),
                )
                .await
                .map_err(|_| DpopError::Transport("DPoP refresh verification timed out".to_string()))?
                .map_err(|e| DpopError::Transport(e.to_string()))?;

                let status = resp.status().as_u16();
                let dpop_nonce = resp
                    .headers()
                    .get(DPOP_NONCE_HEADER_NAME)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let date_header = resp
                    .headers()
                    .get(reqwest::header::DATE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let www_auth = resp
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let body = resp
                    .text()
                    .await
                    .map_err(|e| DpopError::Transport(e.to_string()))?;
                let error_code = extract_dpop_error_code(&body, www_auth.as_deref());
                let payload = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
                Ok(DpopHttpResponse {
                    status,
                    dpop_nonce,
                    date_header,
                    error_code,
                    payload,
                })
            }
        },
    )
    .await?;

    if !(200..300).contains(&result.response.status) {
        return Err(DriverError::Upstream {
            status: result.response.status,
            detail: result
                .response
                .error_code
                .unwrap_or_else(|| "DPoP refresh verification failed".to_string()),
        });
    }
    Ok(result)
}

/// Rewrites Google AI Ultra interaction URLs from `/interactions` to
/// `/interactions:createPerUserQuota`, preserving query strings and remaining idempotent.
pub fn rewrite_google_ai_plan_url(raw_url: &str) -> String {
    if let Ok(mut parsed) = Url::parse(raw_url) {
        let path = parsed.path().to_string();
        if path.ends_with("/interactions") {
            parsed.set_path(&format!("{path}:createPerUserQuota"));
            return parsed.to_string();
        }
        return raw_url.to_string();
    }
    if let Some((base, query)) = raw_url.split_once('?') {
        if base.ends_with("/interactions") {
            return format!("{base}:createPerUserQuota?{query}");
        }
    } else if raw_url.ends_with("/interactions") {
        return format!("{raw_url}:createPerUserQuota");
    }
    raw_url.to_string()
}

/// Executes an authenticated Google AI Ultra request and on HTTP 401 refreshes the
/// access token once and replays the request exactly once.
pub async fn google_ai_plan_401_retry_once<T, E, ReqFn, ReqFut, RefFn, RefFut>(
    initial_token: String,
    mut execute_req: ReqFn,
    mut refresh_token_fn: RefFn,
) -> Result<(u16, T), E>
where
    ReqFn: FnMut(String) -> ReqFut,
    ReqFut: Future<Output = Result<(u16, T), E>>,
    RefFn: FnMut() -> RefFut,
    RefFut: Future<Output = Result<String, E>>,
{
    let (status, payload) = execute_req(initial_token).await?;
    if status != 401 {
        return Ok((status, payload));
    }
    let refreshed_token = refresh_token_fn().await?;
    execute_req(refreshed_token).await
}

// --- Anthropic Native OAuth PKCE & Claude Agent Multi-configDir Rotator ---

pub fn build_anthropic_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
) -> Result<String, DriverError> {
    let mut url = Url::parse(ANTHROPIC_OAUTH_AUTHORIZE_URL)
        .map_err(|e| DriverError::InvalidInput(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("code", "true")
        .append_pair("client_id", client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", "org:create_api_key user:profile user:inference")
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method)
        .append_pair("state", state);
    Ok(url.to_string())
}

/// Rotates across multiple Claude CLI `configDir` directories (e.g. `["~/.claude", "~/.claude-1"]`)
/// automatically when an individual account hits usage / rate limits.
#[derive(Clone, Debug)]
pub struct ClaudeConfigDirRotator {
    pub(super) dirs: Vec<String>,
    pub(super) cooldown_until_ms: Arc<RwLock<HashMap<String, i64>>>,
    pub(super) cursor: Arc<RwLock<usize>>,
}

impl ClaudeConfigDirRotator {
    pub fn new(dirs: Vec<String>) -> Self {
        let cleaned: Vec<String> = dirs
            .into_iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        Self {
            dirs: cleaned,
            cooldown_until_ms: Arc::new(RwLock::new(HashMap::new())),
            cursor: Arc::new(RwLock::new(0)),
        }
    }

    pub fn from_setting_value(val: &Value) -> Self {
        let dirs = match val {
            Value::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        Self::new(dirs)
    }

    pub fn dirs(&self) -> &[String] {
        &self.dirs
    }

    pub fn mark_rate_limited(&self, dir: &str, cooldown_until_ms: i64) {
        self.cooldown_until_ms
            .write()
            .insert(dir.to_string(), cooldown_until_ms);
    }

    /// Selects the currently active healthy `configDir` (not in cooldown at `now_ms`).
    /// If all directories are in cooldown, returns the one whose cooldown expires earliest.
    pub fn select_active_dir(&self, now_ms: i64) -> Option<String> {
        if self.dirs.is_empty() {
            return None;
        }
        let cooldowns = self.cooldown_until_ms.read();
        let start = *self.cursor.read() % self.dirs.len();
        for offset in 0..self.dirs.len() {
            let idx = (start + offset) % self.dirs.len();
            let dir = &self.dirs[idx];
            let until = cooldowns.get(dir).copied().unwrap_or(0);
            if until <= now_ms {
                return Some(dir.clone());
            }
        }
        // All cooled down: pick the directory expiring soonest
        self.dirs
            .iter()
            .min_by_key(|d| cooldowns.get(*d).copied().unwrap_or(0))
            .cloned()
    }

    /// Marks `current_dir` rate-limited until `now_ms + cooldown_ms`, advances cursor,
    /// and returns the next available healthy `configDir`.
    pub fn rotate_on_limit(
        &self,
        current_dir: &str,
        now_ms: i64,
        cooldown_ms: i64,
    ) -> Option<String> {
        if self.dirs.is_empty() {
            return None;
        }
        self.mark_rate_limited(current_dir, now_ms.saturating_add(cooldown_ms.max(1_000)));
        if let Some(pos) = self.dirs.iter().position(|d| d == current_dir) {
            *self.cursor.write() = (pos + 1) % self.dirs.len();
        }
        self.select_active_dir(now_ms)
    }
}
