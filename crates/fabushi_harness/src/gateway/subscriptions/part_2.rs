use super::*;

impl CodexTokenManager {
    pub fn new(refresh_token: impl Into<String>) -> Self {
        let token_url = std::env::var("CODEX_OAUTH_TOKEN_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| OPENAI_OAUTH2_TOKEN_URL.to_string());
        let rt = refresh_token.into();
        Self {
            initial_refresh_token: rt.clone(),
            refresh_token: std::sync::RwLock::new(rt),
            client_id: DEFAULT_CODEX_CLIENT_ID.to_string(),
            token_url,
            cache: std::sync::RwLock::new(None),
            lead_time_ms: DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS,
            persist_path: None,
        }
    }

    pub fn from_auth_json_str(raw: &str) -> Option<Self> {
        let val: Value = serde_json::from_str(raw).ok()?;
        let tokens = val.get("tokens");
        let refresh_token = non_empty_str(tokens.and_then(|t| t.get("refresh_token")))
            .or_else(|| non_empty_str(val.get("refresh_token")))?;
        let mut mgr = Self::new(refresh_token);
        if let Some(cid) = non_empty_str(tokens.and_then(|t| t.get("client_id")))
            .or_else(|| non_empty_str(val.get("client_id")))
        {
            mgr.client_id = cid;
        }
        if let Some(url) = non_empty_str(val.get("token_url")) {
            mgr.token_url = url;
        }
        if let Some(acc) = non_empty_str(tokens.and_then(|t| t.get("access_token"))) {
            if let Some(exp_ms) = extract_jwt_exp_ms(&acc) {
                mgr.set_cached_token(CachedVertexToken {
                    access_token: acc,
                    expires_at_ms: exp_ms,
                });
            }
        }
        Some(mgr)
    }

    pub fn from_logins_json_str(raw: &str, login_id: &str) -> Option<Self> {
        let val: Value = serde_json::from_str(raw).ok()?;
        let arr = val.as_array()?;
        let entry = arr.iter().find(|item| {
            let id_matches = non_empty_str(item.get("id")).as_deref() == Some(login_id);
            let agent_ok = matches!(
                non_empty_str(item.get("agent")).as_deref(),
                Some("codex") | None
            );
            id_matches && agent_ok
        })?;
        let auth = entry.get("auth")?;
        let tokens = auth.get("tokens");
        let refresh_token = non_empty_str(tokens.and_then(|t| t.get("refresh_token")))
            .or_else(|| non_empty_str(auth.get("refresh_token")))?;
        let mut mgr = Self::new(refresh_token);
        if let Some(cid) = non_empty_str(tokens.and_then(|t| t.get("client_id")))
            .or_else(|| non_empty_str(auth.get("client_id")))
            .or_else(|| non_empty_str(entry.get("client_id")))
        {
            mgr.client_id = cid;
        }
        if let Some(url) =
            non_empty_str(auth.get("token_url")).or_else(|| non_empty_str(entry.get("token_url")))
        {
            mgr.token_url = url;
        }
        if let Some(acc) = non_empty_str(tokens.and_then(|t| t.get("access_token"))) {
            if let Some(exp_ms) = extract_jwt_exp_ms(&acc) {
                mgr.set_cached_token(CachedVertexToken {
                    access_token: acc,
                    expires_at_ms: exp_ms,
                });
            }
        }
        Some(mgr)
    }

    pub fn with_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = client_id.into();
        self
    }

    pub fn with_token_url(mut self, url: impl Into<String>) -> Self {
        self.token_url = url.into();
        self
    }

    /// Configures an on-disk `auth.json` path that receives atomic token write-back on refresh.
    pub fn with_persist_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.persist_path = Some(path.into());
        self
    }

    /// Initial refresh token loaded when this manager was constructed (used to detect external re-login on disk).
    pub fn initial_refresh_token(&self) -> &str {
        &self.initial_refresh_token
    }

    /// Latest active refresh token (reflects any OpenAI single-use refresh token rotation).
    pub fn refresh_token(&self) -> String {
        self.refresh_token
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.initial_refresh_token.clone())
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn token_url(&self) -> &str {
        &self.token_url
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

    /// Reloads a fresher `access_token` or rotated `refresh_token` written to `self.persist_path`
    /// on disk (e.g. when the user is concurrently using the external `codex` CLI/app).
    fn reload_from_persist_path(&self, now_ms: i64) -> Option<String> {
        let path = self.persist_path.as_ref()?;
        let raw = std::fs::read_to_string(path).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        let tokens = val.get("tokens")?;
        if let Some(disk_rt) = non_empty_str(tokens.get("refresh_token")) {
            if let Ok(mut guard) = self.refresh_token.write() {
                if *guard != disk_rt {
                    *guard = disk_rt;
                }
            }
        }
        let disk_acc = non_empty_str(tokens.get("access_token"))?;
        let exp_ms = extract_jwt_exp_ms(&disk_acc)?;
        if exp_ms > now_ms.saturating_add(self.lead_time_ms) {
            self.set_cached_token(CachedVertexToken {
                access_token: disk_acc.clone(),
                expires_at_ms: exp_ms,
            });
            return Some(disk_acc);
        }
        None
    }

    pub async fn get_or_refresh_token(
        &self,
        client: &reqwest::Client,
        now_ms: i64,
    ) -> Result<String, TokenRefreshError> {
        if let Some(token) = self.get_valid_cached_token(now_ms) {
            return Ok(token);
        }
        if let Some(fresh_disk_token) = self.reload_from_persist_path(now_ms) {
            return Ok(fresh_disk_token);
        }
        let prev_rt = self.refresh_token();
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
            Err(TokenRefreshError::OAuth { status, body })
                if matches!(status.as_u16(), 400 | 401) =>
            {
                // External Codex CLI/app may have rotated the single-use refresh_token on disk;
                // reload `auth.json` and retry once if a fresh access or rotated refresh token appeared.
                if let Some(fresh_disk_token) = self.reload_from_persist_path(now_ms) {
                    return Ok(fresh_disk_token);
                }
                if self.refresh_token() != prev_rt {
                    self.execute_refresh(client).await?
                } else {
                    return Err(TokenRefreshError::OAuth { status, body });
                }
            }
            Err(other) => return Err(other),
        };
        let expires_at_ms = extract_jwt_exp_ms(&resp.access_token).unwrap_or_else(|| {
            now_ms.saturating_add(resp.expires_in.max(60).saturating_mul(1_000))
        });
        self.set_cached_token(CachedVertexToken {
            access_token: resp.access_token.clone(),
            expires_at_ms,
        });
        Ok(resp.access_token)
    }

    pub async fn execute_refresh(
        &self,
        client: &reqwest::Client,
    ) -> Result<GoogleOAuthTokenResponse, TokenRefreshError> {
        let current_rt = self.refresh_token();
        if current_rt.trim().is_empty() {
            return Err(TokenRefreshError::MissingCredentials);
        }
        let form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("client_id", self.client_id.clone()),
            ("refresh_token", current_rt),
        ];
        let resp = client.post(&self.token_url).form(&form).send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(TokenRefreshError::OAuth {
                status,
                body: redact_oauth_error_body(&body),
            });
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| {
            TokenRefreshError::Parse(format!("{e}: {}", redact_oauth_error_body(&body)))
        })?;
        let access_token = non_empty_str(val.get("access_token")).ok_or_else(|| {
            TokenRefreshError::Parse("Missing access_token in Codex refresh response".to_string())
        })?;
        let rotated_rt = non_empty_str(val.get("refresh_token"));
        let rotated_id = non_empty_str(val.get("id_token"));
        if let Some(ref rt) = rotated_rt {
            if let Ok(mut guard) = self.refresh_token.write() {
                *guard = rt.clone();
            }
        }
        if let Some(ref path) = self.persist_path {
            let _ = update_codex_auth_json_tokens(
                path,
                &access_token,
                rotated_rt.as_deref(),
                rotated_id.as_deref(),
            );
        }
        let expires_in = val
            .get("expires_in")
            .and_then(Value::as_i64)
            .unwrap_or(3600);
        let token_type =
            non_empty_str(val.get("token_type")).unwrap_or_else(|| "Bearer".to_string());
        let scope = non_empty_str(val.get("scope"));
        Ok(GoogleOAuthTokenResponse {
            access_token,
            expires_in,
            token_type,
            scope,
        })
    }
}

// --- Magpie State Scanner (~/.config/magpie/providers.json & logins.json) ---

/// Parse providers from Magpie's `providers.json`.
pub fn parse_magpie_providers(raw: &str) -> Vec<SubscriptionAccount> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };

    let entries = val
        .get("providers")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());

    let Some(arr) = entries else {
        return Vec::new();
    };

    let mut accounts = Vec::new();
    for item in arr {
        let id = non_empty_str(item.get("id")).unwrap_or_default();
        let preset = non_empty_str(item.get("preset")).unwrap_or_default();
        let off = item.get("off").and_then(Value::as_bool).unwrap_or(false);

        if id == "google-vertex" || preset == "google-vertex" {
            let vertex_obj = item.get("vertex");
            let project = non_empty_str(vertex_obj.and_then(|v| v.get("project")));
            let cred_path_str = non_empty_str(vertex_obj.and_then(|v| v.get("credentials")));
            let mut headers = BTreeMap::new();
            if let Some(ref p) = project {
                headers.insert("x-goog-user-project".to_string(), p.clone());
            }

            let mut active = !off;
            let access_token = None;
            if let Some(ref p) = cred_path_str {
                active = !off
                    && std::fs::read_to_string(Path::new(p))
                        .ok()
                        .and_then(|adc_raw| parse_vertex_adc_credentials(&adc_raw))
                        .is_some_and(|adc| !adc.refresh_token.is_empty());
            }

            accounts.push(SubscriptionAccount {
                id: format!("magpie_provider:{}", id),
                kind: SubscriptionKind::GoogleVertex,
                label: non_empty_str(item.get("name"))
                    .unwrap_or_else(|| "Google Vertex AI (Magpie)".to_string()),
                email: None,
                account_id: project,
                plan: Some("vertex_magpie".to_string()),
                active,
                base_url: Some("https://aiplatform.googleapis.com/v1".to_string()),
                protocol: ProtocolKind::GeminiGenerateContent,
                default_model: Some("gemini-2.5-flash".to_string()),
                source_path: cred_path_str.unwrap_or_default(),
                expires_at_ms: None,
                access_token,
                headers,
            });
        }
    }
    accounts
}

/// Parse multi-account logins from Magpie's `logins.json`.
pub fn parse_magpie_logins(raw: &str, now_ms: i64) -> Vec<SubscriptionAccount> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };

    let Some(arr) = val.as_array() else {
        return Vec::new();
    };

    let mut accounts = Vec::new();
    for item in arr {
        let Some(login_id) = non_empty_str(item.get("id")) else {
            continue;
        };
        let agent = non_empty_str(item.get("agent")).unwrap_or_default();
        let user = non_empty_str(item.get("user")).unwrap_or_default();
        let plan = non_empty_str(item.get("plan"));
        let on = item.get("on").and_then(Value::as_bool).unwrap_or(true);
        let auth = item.get("auth");

        match agent.as_str() {
            "codex" => {
                let tokens = auth.and_then(|a| a.get("tokens"));
                let access_token = non_empty_str(tokens.and_then(|t| t.get("access_token")))
                    .or_else(|| non_empty_str(auth.and_then(|a| a.get("OPENAI_API_KEY"))));
                let id_token = non_empty_str(tokens.and_then(|t| t.get("id_token")));
                let mut account_id = non_empty_str(tokens.and_then(|t| t.get("account_id")));
                let mut email = None;
                let mut detected_plan = plan.clone();
                let mut expires_at_ms = None;

                for cand in [access_token.as_deref(), id_token.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    if let Some(claims) = decode_jwt_payload(cand) {
                        if email.is_none() {
                            email = non_empty_str(claims.get("email"));
                        }
                        if expires_at_ms.is_none() {
                            expires_at_ms = claims
                                .get("exp")
                                .and_then(Value::as_i64)
                                .map(|s| s.saturating_mul(1_000));
                        }
                        if let Some(auth_obj) = claims.get("https://api.openai.com/auth") {
                            if account_id.is_none() {
                                account_id = non_empty_str(auth_obj.get("chatgpt_account_id"));
                            }
                            if detected_plan.is_none() {
                                detected_plan = non_empty_str(auth_obj.get("chatgpt_plan_type"));
                            }
                        }
                    }
                }

                let mut headers = BTreeMap::new();
                headers.insert("originator".to_string(), "magpie".to_string());
                if let Some(ref acct) = account_id {
                    headers.insert("ChatGPT-Account-ID".to_string(), acct.clone());
                }

                let active = on
                    && (access_token.is_some()
                        && (expires_at_ms.is_none_or(|exp| exp > now_ms)
                            || non_empty_str(tokens.and_then(|t| t.get("refresh_token")))
                                .is_some()));

                accounts.push(SubscriptionAccount {
                    id: format!("magpie_codex:{login_id}"),
                    kind: SubscriptionKind::CodexChatGpt,
                    label: if !user.is_empty() {
                        format!("Magpie Codex ({user})")
                    } else {
                        "Magpie Codex".to_string()
                    },
                    email: email.or_else(|| {
                        if user.contains('@') {
                            Some(user.split('·').next().unwrap_or(&user).trim().to_string())
                        } else {
                            None
                        }
                    }),
                    account_id,
                    plan: detected_plan.or(plan),
                    active,
                    base_url: Some("https://chatgpt.com/backend-api/codex".to_string()),
                    protocol: ProtocolKind::CodexResponses,
                    default_model: Some(DEFAULT_CODEX_CHATGPT_MODEL.to_string()),
                    source_path: "logins.json".to_string(),
                    expires_at_ms,
                    access_token,
                    headers,
                });
            }
            "gemini" => {
                let access_token = non_empty_str(auth.and_then(|a| a.get("access_token")));
                let refresh_token = non_empty_str(auth.and_then(|a| a.get("refresh_token")));
                let expires_at_ms = auth
                    .and_then(|a| a.get("expiry_date"))
                    .and_then(Value::as_i64);
                let active = on
                    && ((access_token.is_some() && expires_at_ms.is_none_or(|exp| exp > now_ms))
                        || refresh_token.is_some());

                accounts.push(SubscriptionAccount {
                    id: format!("magpie_gemini:{login_id}"),
                    kind: SubscriptionKind::GeminiCodeAssist,
                    label: if !user.is_empty() {
                        format!("Magpie Gemini ({user})")
                    } else {
                        "Magpie Gemini".to_string()
                    },
                    email: if user.contains('@') {
                        Some(user.clone())
                    } else {
                        None
                    },
                    account_id: None,
                    plan: Some("code_assist".to_string()),
                    active,
                    base_url: Some("https://cloudcode-pa.googleapis.com/v1internal".to_string()),
                    protocol: ProtocolKind::GeminiGenerateContent,
                    default_model: Some("gemini-2.5-pro".to_string()),
                    source_path: "logins.json".to_string(),
                    expires_at_ms,
                    access_token,
                    headers: BTreeMap::new(),
                });
            }
            _ => {}
        }
    }
    accounts
}

pub fn scan_magpie_dir(dir: &Path, now_ms: i64, out: &mut Vec<SubscriptionAccount>) {
    let prov_path = dir.join("providers.json");
    if let Ok(raw) = std::fs::read_to_string(&prov_path) {
        let mut provs = parse_magpie_providers(&raw);
        for p in &mut provs {
            if p.source_path.trim().is_empty() {
                p.source_path = prov_path.display().to_string();
            }
        }
        out.extend(provs);
    }

    let logins_path = dir.join("logins.json");
    if let Ok(raw) = std::fs::read_to_string(&logins_path) {
        let mut logins = parse_magpie_logins(&raw, now_ms);
        for l in &mut logins {
            l.source_path = logins_path.display().to_string();
        }
        out.extend(logins);
    }
}

/// Read-only scan of standard local CLI subscription files under `home`.
/// Does not invoke any external process or perform network requests.
pub fn discover_subscriptions_in_home(
    home: &Path,
    codex_home_override: Option<&Path>,
) -> SubscriptionRegistry {
    let now_ms = Utc::now().timestamp_millis();
    let mut accounts = Vec::new();

    // 1. Google Vertex AI ADC
    let gcloud_env = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
        .ok()
        .map(PathBuf::from);
    if let Some(vertex_acc) = scan_vertex_adc(home, gcloud_env.as_deref()) {
        accounts.push(vertex_acc);
    }

    // 2. Magpie configuration state (~/.config/magpie/providers.json & logins.json)
    scan_magpie_dir(&home.join(".config").join("magpie"), now_ms, &mut accounts);

    // 3. Codex CLI (~/.codex/auth.json & config.toml)
    let codex_dir = codex_home_override
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    if let Some(codex_acc) = scan_codex_dir(&codex_dir, now_ms) {
        accounts.push(codex_acc);
    }

    // 4. Claude Code (~/.claude/settings.json & .credentials.json)
    scan_claude_dirs(home, now_ms, &mut accounts);

    // 5. GitHub Copilot
    scan_copilot_dir(&home.join(".config").join("github-copilot"), &mut accounts);

    // 6. Gemini Code Assist & Jetski Standalone (~/.gemini/oauth_creds.json & jetski-standalone-oauth-token)
    scan_gemini_dirs(&home.join(".gemini"), now_ms, &mut accounts);

    // 7. Antigravity OAuth (~/.antigravity or ~/.gemini/antigravity)
    if let Some(agy_acc) = scan_antigravity_dir(&home.join(".antigravity"))
        .or_else(|| scan_antigravity_dir(&home.join(".gemini").join("antigravity")))
    {
        accounts.push(agy_acc);
    }

    // 8. Grok SuperGrok
    if let Some(grok_acc) = scan_grok_dir(&home.join(".grok")) {
        accounts.push(grok_acc);
    }

    // Deduplicate accounts preserving order
    let mut seen_ids = HashSet::new();
    accounts.retain(|a| seen_ids.insert(a.id.clone()));

    SubscriptionRegistry {
        accounts,
        scanned_at_ms: now_ms,
    }
}

pub(super) fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.trim().split('.');
    let _hdr = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .or_else(|_| URL_SAFE.decode(payload_b64.as_bytes()))
        .ok()?;
    serde_json::from_slice::<Value>(&decoded).ok()
}

pub fn extract_jwt_exp_ms(jwt: &str) -> Option<i64> {
    decode_jwt_payload(jwt)?
        .get("exp")
        .and_then(Value::as_i64)
        .map(|sec| sec.saturating_mul(1_000))
}

pub(super) fn extract_codex_jwt_email(claims: &Value) -> Option<String> {
    non_empty_str(claims.get("email"))
        .or_else(|| {
            non_empty_str(
                claims
                    .get("https://api.openai.com/profile")
                    .and_then(|p| p.get("email")),
            )
        })
        .or_else(|| {
            non_empty_str(
                claims
                    .get("https://api.openai.com/auth")
                    .and_then(|a| a.get("email")),
            )
        })
}
