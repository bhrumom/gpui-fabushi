use super::*;

const MAX_AUTH_COMMAND_STDOUT_BYTES: u64 = 64 * 1024;
const MAX_AUTH_COMMAND_STDERR_LINE_BYTES: usize = 4 * 1024;

fn kill_auth_command_tree(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        if let Ok(pgid) = libc::pid_t::try_from(pid) {
            if pgid > 0 {
                // SAFETY: command spawned with `process_group(0)`.
                unsafe {
                    let _ = libc::killpg(pgid, libc::SIGKILL);
                }
            }
        }
    }
    let _ = child.start_kill();
}

impl OAuthAttemptManager {
    /// Spawns a real OS subprocess for `ConnectMethodKind::Command`:
    /// - `Stdio::null()` stdin
    /// - Streams byte-bounded, secret-redacted stderr lines incrementally into `status.message`
    /// - Captures bounded trimmed stdout (<= 64 KiB) on exit 0 as the resulting secret key
    /// - Immediately kills the child process group on cancel or TTL expiration
    pub fn start_command_attempt(
        &self,
        integration_id: impl Into<String>,
        method_id: impl Into<String>,
        command: &[String],
        env_overrides: &BTreeMap<String, String>,
        now_ms: i64,
        ttl_ms: Option<i64>,
    ) -> Result<CommandAttempt, AttemptError> {
        let integration_id = integration_id.into();
        let method_id = method_id.into();
        if integration_id.trim().is_empty() {
            return Err(AttemptError::CommandError(
                "integration_id cannot be empty. Fix: pass the target Fabushi integration ID"
                    .to_string(),
            ));
        }
        if method_id.trim().is_empty() {
            return Err(AttemptError::CommandError(
                "method_id cannot be empty. Fix: pass the auth method ID".to_string(),
            ));
        }
        let Some((program, args)) = command.split_first() else {
            return Err(AttemptError::CommandError(
                "auth command cannot be empty. Fix: pass [program, arg1, ...]".to_string(),
            ));
        };
        if program.trim().is_empty() || program.contains('\0') {
            return Err(AttemptError::CommandError(
                "auth command program cannot be empty or contain NUL bytes. Fix: provide a valid executable path".to_string(),
            ));
        }
        if args.iter().any(|a| a.contains('\0')) {
            return Err(AttemptError::CommandError(
                "auth command args cannot contain NUL bytes".to_string(),
            ));
        }
        for key in env_overrides.keys() {
            let valid = !key.is_empty()
                && !key.starts_with(|c: char| c.is_ascii_digit())
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid {
                return Err(AttemptError::CommandError(format!(
                    "invalid POSIX env var name `{key}` in env_overrides (expected `^[A-Za-z_][A-Za-z0-9_]*$`)"
                )));
            }
        }

        const SAFE_COMMAND_ENV_ALLOWLIST: &[&str] = &[
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TMPDIR",
            "TEMP",
            "TMP",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "TERM",
            "SYSTEMROOT",
            "WINDIR",
            "PATHEXT",
            "APPDATA",
            "LOCALAPPDATA",
            "USERPROFILE",
        ];

        let mut cmd = tokio::process::Command::new(program);
        cmd.env_clear();
        for key in SAFE_COMMAND_ENV_ALLOWLIST {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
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
            integration_id: integration_id.clone(),
            method_id: method_id.clone(),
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
        let started = std::time::Instant::now();
        let ttl_dur = std::time::Duration::from_millis(ttl as u64);
        tokio::spawn(async move {
            let mgr_err = mgr.clone();
            let aid_err = aid.clone();
            let stderr_task = tokio::spawn(async move {
                let mut last_line = None;
                if let Some(err_stream) = stderr_pipe {
                    let mut reader = BufReader::new(err_stream);
                    while let Ok(Some((bytes, _))) = crate::mcp::read_line_bounded_or_discard(
                        &mut reader,
                        MAX_AUTH_COMMAND_STDERR_LINE_BYTES,
                    )
                    .await
                    {
                        let raw = String::from_utf8_lossy(&bytes);
                        let safe = crate::engine::p0::bounded_diag_snippet(&raw, 512);
                        if !safe.is_empty() {
                            last_line = Some(safe.clone());
                            if let Some(entry) = mgr_err.command_attempts.write().get_mut(&aid_err)
                                && entry.status == AttemptState::Pending
                            {
                                entry.message = Some(safe);
                            }
                        }
                    }
                }
                last_line
            });

            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut overflowed = false;
                if let Some(out_stream) = stdout_pipe {
                    let mut limited = out_stream.take(MAX_AUTH_COMMAND_STDOUT_BYTES + 1);
                    let _ = limited.read_to_end(&mut buf).await;
                    if buf.len() as u64 > MAX_AUTH_COMMAND_STDOUT_BYTES {
                        overflowed = true;
                        buf.clear();
                    }
                }
                (String::from_utf8_lossy(&buf).trim().to_string(), overflowed)
            });

            let outcome = tokio::select! {
                _ = &mut cancel_rx => {
                    kill_auth_command_tree(&mut child);
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(250), child.wait()).await;
                    Err("Command attempt cancelled".to_string())
                }
                _ = tokio::time::sleep(ttl_dur) => {
                    kill_auth_command_tree(&mut child);
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(250), child.wait()).await;
                    Err(format!("Authentication command timed out after {}ms", ttl))
                }
                status_res = child.wait() => {
                    match status_res {
                        Ok(exit) if exit.success() => {
                            let (secret, overflowed) = stdout_task.await.unwrap_or_default();
                            if overflowed {
                                Err(format!(
                                    "Authentication command stdout exceeded {MAX_AUTH_COMMAND_STDOUT_BYTES} byte limit"
                                ))
                            } else if secret.is_empty() {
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

            let elapsed_ms = started.elapsed().as_millis() as u64;
            match &outcome {
                Ok(_) => tracing::info!(
                    attempt_id = %aid,
                    integration_id = %integration_id,
                    method_id = %method_id,
                    phase = "oauth_command_complete",
                    elapsed_ms,
                    "Authentication command attempt completed"
                ),
                Err(msg) => tracing::warn!(
                    attempt_id = %aid,
                    integration_id = %integration_id,
                    method_id = %method_id,
                    phase = "oauth_command_failed",
                    elapsed_ms,
                    error_code = "oauth_command_failed",
                    error = %crate::engine::p0::bounded_diag_snippet(msg, 240),
                    "Authentication command attempt failed"
                ),
            }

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

pub(super) fn json_non_empty_str(val: Option<&Value>) -> Option<String> {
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
