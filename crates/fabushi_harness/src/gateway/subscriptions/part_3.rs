use super::*;

pub(super) fn scan_codex_dir(dir: &Path, now_ms: i64) -> Option<SubscriptionAccount> {
    let auth_path = dir.join("auth.json");
    let config_path = dir.join("config.toml");
    let auth_raw = std::fs::read_to_string(&auth_path).ok();
    let cfg_raw = std::fs::read_to_string(&config_path).ok();
    if auth_raw.is_none() && cfg_raw.is_none() {
        return None;
    }

    let parsed_cfg = cfg_raw
        .as_deref()
        .map(parse_codex_config_summary)
        .unwrap_or_default();

    let mut access_token = None;
    let mut account_id = None;
    let mut email = None;
    let mut plan = None;
    let mut expires_at_ms = None;

    if let Some(raw) = &auth_raw {
        if let Ok(val) = serde_json::from_str::<Value>(raw) {
            let tokens = val.get("tokens");
            access_token = non_empty_str(tokens.and_then(|t| t.get("access_token")))
                .or_else(|| non_empty_str(val.get("OPENAI_API_KEY")));
            let id_token = non_empty_str(tokens.and_then(|t| t.get("id_token")));
            account_id = non_empty_str(tokens.and_then(|t| t.get("account_id")))
                .or_else(|| non_empty_str(val.get("account_id")));
            email = non_empty_str(val.get("email"))
                .or_else(|| non_empty_str(tokens.and_then(|t| t.get("email"))));

            // Prefer access_token `exp` (what actually expires for API calls), falling back to id_token.
            if let Some(at) = access_token.as_deref() {
                if let Some(claims) = decode_jwt_payload(at) {
                    expires_at_ms = claims
                        .get("exp")
                        .and_then(Value::as_i64)
                        .map(|sec| sec.saturating_mul(1_000));
                }
            }

            // Inspect id_token first (OIDC standard carries `email`), then access_token
            // (`https://api.openai.com/profile.email` and `https://api.openai.com/auth.*`).
            for cand in [id_token.as_deref(), access_token.as_deref()]
                .into_iter()
                .flatten()
            {
                if let Some(claims) = decode_jwt_payload(cand) {
                    if email.is_none() {
                        email = extract_codex_jwt_email(&claims);
                    }
                    if expires_at_ms.is_none() {
                        expires_at_ms = claims
                            .get("exp")
                            .and_then(Value::as_i64)
                            .map(|sec| sec.saturating_mul(1_000));
                    }
                    if let Some(auth_obj) = claims.get("https://api.openai.com/auth") {
                        if account_id.is_none() {
                            account_id = non_empty_str(auth_obj.get("chatgpt_account_id"));
                        }
                        if plan.is_none() {
                            plan = non_empty_str(auth_obj.get("chatgpt_plan_type"));
                        }
                    }
                }
            }
        }
    }

    let has_token = access_token.is_some();
    let expired_no_refresh = expires_at_ms.is_some_and(|exp| exp <= now_ms)
        && auth_raw
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|v| non_empty_str(v.get("tokens").and_then(|t| t.get("refresh_token"))))
            .is_none();
    let has_local_magpie = parsed_cfg
        .magpie_base_url
        .as_deref()
        .is_some_and(|u| !u.is_empty())
        || parsed_cfg
            .openai_base_url
            .as_deref()
            .is_some_and(|u| u.contains("127.0.0.1") || u.contains("localhost"));

    if !has_token && !has_local_magpie {
        return None;
    }

    let base_url = parsed_cfg
        .openai_base_url
        .or(parsed_cfg.magpie_base_url)
        .or_else(|| Some("https://chatgpt.com/backend-api/codex".to_string()));
    let mut headers = parsed_cfg.magpie_headers;
    headers.insert("originator".to_string(), "codex_cli_rs".to_string());
    if let Some(ref acct) = account_id {
        headers.insert("ChatGPT-Account-ID".to_string(), acct.clone());
    }

    let active = (has_token && !expired_no_refresh) || has_local_magpie;
    let id_suffix = email
        .as_deref()
        .or(account_id.as_deref())
        .unwrap_or("default");
    let label = match (&email, &plan) {
        (Some(em), Some(pl)) => format!("Codex ({em} · {pl})"),
        (Some(em), None) => format!("Codex ({em})"),
        (None, Some(pl)) => format!("Codex ({pl})"),
        (None, None) => "Codex ChatGPT".to_string(),
    };

    let is_chatgpt_codex = base_url
        .as_deref()
        .is_none_or(is_chatgpt_codex_base_url);
    Some(SubscriptionAccount {
        id: format!("codex:{id_suffix}"),
        kind: SubscriptionKind::CodexChatGpt,
        label,
        email,
        account_id,
        plan,
        active,
        base_url,
        protocol: ProtocolKind::CodexResponses,
        default_model: parsed_cfg
            .model
            .filter(|m| !(is_chatgpt_codex && is_unsupported_chatgpt_codex_model(m)))
            .or_else(|| Some(DEFAULT_CODEX_CHATGPT_MODEL.to_string())),
        source_path: if auth_raw.is_some() {
            auth_path.display().to_string()
        } else {
            config_path.display().to_string()
        },
        expires_at_ms,
        access_token,
        headers,
    })
}

pub(super) fn sha256_hex_prefix_8(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(8);
    for b in &digest[..4] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Decodes a macOS Keychain secret payload returned by `security find-generic-password -w`,
/// which may be plain JSON or hex-encoded UTF-8 JSON (matching OpenBot `claude-stored-sign-in.ts`).
pub fn decode_claude_keychain_secret_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && trimmed.len() % 2 == 0
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let mut bytes = Vec::with_capacity(trimmed.len() / 2);
        let mut ok = true;
        for chunk in trimmed.as_bytes().chunks_exact(2) {
            if let Ok(s) = std::str::from_utf8(chunk) {
                if let Ok(val) = u8::from_str_radix(s, 16) {
                    bytes.push(val);
                    continue;
                }
            }
            ok = false;
            break;
        }
        if ok {
            if let Ok(decoded) = String::from_utf8(bytes) {
                let d_trim = decoded.trim();
                if d_trim.starts_with('{') {
                    return d_trim.to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

pub(super) fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: std::time::Duration,
) -> Option<std::process::Output> {
    use std::io::Read as _;
    const MAX_PIPE_BYTES: u64 = 1024 * 1024;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().ok()?;
    #[cfg(unix)]
    let child_pid = child.id();
    // Drain stdout and stderr concurrently so children emitting >64 KiB never deadlock on OS pipes.
    let stdout_handle = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(MAX_PIPE_BYTES).read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.take(MAX_PIPE_BYTES).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    #[cfg(unix)]
                    if let Ok(pgid) = libc::pid_t::try_from(child_pid) {
                        if pgid > 0 {
                            unsafe {
                                let _ = libc::killpg(pgid, libc::SIGKILL);
                            }
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    status.map(|status| std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(target_os = "macos")]
pub(super) fn claude_keychain_account_name() -> String {
    let raw = std::env::var("USER").unwrap_or_default();
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        trimmed.to_string()
    } else {
        "claude-code-user".to_string()
    }
}

/// Reads Claude Code's macOS Keychain credential entry (`Claude Code-credentials` or
/// `Claude Code-credentials-<sha256(config_dir)[..8]>`), matching OpenBot `claude-stored-sign-in.ts`.
#[cfg(target_os = "macos")]
pub(super) fn read_claude_macos_keychain_credentials(
    config_dir: &Path,
    is_custom_config_dir: bool,
) -> Option<String> {
    if cfg!(test)
        || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
        || std::env::var_os("GPUI_DISABLE_KEYCHAIN_SCAN").is_some()
    {
        return None;
    }
    let service = if is_custom_config_dir {
        let dir_str = config_dir.to_string_lossy();
        format!("Claude Code-credentials-{}", sha256_hex_prefix_8(&dir_str))
    } else {
        "Claude Code-credentials".to_string()
    };
    let account = claude_keychain_account_name();
    let timeout = std::time::Duration::from_millis(2500);
    if let Some(out) = run_command_with_timeout(
        "/usr/bin/security",
        &[
            "find-generic-password",
            "-a",
            &account,
            "-w",
            "-s",
            &service,
        ],
        &[],
        timeout,
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let decoded = decode_claude_keychain_secret_text(&text);
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    // Fallback without `-a` in case Keychain entry was saved under a different account label.
    if let Some(out) = run_command_with_timeout(
        "/usr/bin/security",
        &["find-generic-password", "-w", "-s", &service],
        &[],
        timeout,
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let decoded = decode_claude_keychain_secret_text(&text);
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
pub(super) fn read_claude_macos_keychain_credentials(
    _config_dir: &Path,
    _is_custom_config_dir: bool,
) -> Option<String> {
    let _ = sha256_hex_prefix_8;
    None
}

pub(super) fn read_claude_oauth_account_meta(
    config_dir: &Path,
    is_custom_config_dir: bool,
    home: &Path,
) -> (Option<String>, Option<String>, Option<String>) {
    let candidates = if is_custom_config_dir {
        vec![
            config_dir.join(".config.json"),
            config_dir.join(".claude.json"),
        ]
    } else {
        vec![config_dir.join(".config.json"), home.join(".claude.json")]
    };
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(oa) = val.get("oauthAccount") {
            let email =
                non_empty_str(oa.get("emailAddress")).or_else(|| non_empty_str(oa.get("email")));
            let org_id = non_empty_str(oa.get("organizationUuid"));
            let org_name = non_empty_str(oa.get("organizationName"));
            if email.is_some() || org_id.is_some() || org_name.is_some() {
                return (email, org_id, org_name);
            }
        }
    }
    (None, None, None)
}

pub(super) fn scan_claude_config_dir(
    config_dir: &Path,
    is_custom_config_dir: bool,
    home: &Path,
    profile_name: &str,
    id_override: Option<&str>,
    now_ms: i64,
    out: &mut Vec<SubscriptionAccount>,
) {
    // 1. Check `<config_dir>/settings.json` (ANTHROPIC_AUTH_TOKEN, ANTHROPIC_API_KEY,
    //    CLAUDE_CODE_OAUTH_TOKEN, or apiKeyHelper — matching OpenBot `claude-stored-sign-in.ts`).
    let settings_path = config_dir.join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&settings_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let env_obj = val.get("env");
            let token = non_empty_str(env_obj.and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN")))
                .or_else(|| non_empty_str(env_obj.and_then(|e| e.get("ANTHROPIC_API_KEY"))))
                .or_else(|| non_empty_str(env_obj.and_then(|e| e.get("CLAUDE_CODE_OAUTH_TOKEN"))));
            let has_api_key_helper = non_empty_str(val.get("apiKeyHelper")).is_some();
            if token.is_some() || has_api_key_helper {
                let base_url = non_empty_str(env_obj.and_then(|e| e.get("ANTHROPIC_BASE_URL")))
                    .or_else(|| Some("https://api.anthropic.com/v1".to_string()));
                let model = non_empty_str(val.get("model"))
                    .or_else(|| Some("claude-sonnet-4-6".to_string()));
                let mut headers = BTreeMap::new();
                if has_api_key_helper && token.is_none() {
                    headers.insert(
                        "x-claude-auth-source".to_string(),
                        "api_key_helper".to_string(),
                    );
                } else {
                    headers.insert(
                        "x-claude-auth-source".to_string(),
                        "settings_env".to_string(),
                    );
                }
                let id = id_override.map(|s| s.to_string()).unwrap_or_else(|| {
                    if profile_name == "default" {
                        "claude_code:settings".to_string()
                    } else {
                        format!("claude_code:{profile_name}:settings")
                    }
                });
                out.push(SubscriptionAccount {
                    id,
                    kind: SubscriptionKind::ClaudeCode,
                    label: "Claude Code (Settings)".to_string(),
                    email: None,
                    account_id: None,
                    plan: Some(if has_api_key_helper && token.is_none() {
                        "api_key_helper".to_string()
                    } else {
                        "settings_env".to_string()
                    }),
                    active: true,
                    base_url,
                    protocol: ProtocolKind::AnthropicMessages,
                    default_model: model,
                    source_path: settings_path.display().to_string(),
                    expires_at_ms: None,
                    access_token: token,
                    headers,
                });
            }
        }
    }

    // 2. Read stored OAuth credentials from macOS Keychain (first) or `<config_dir>/.credentials.json`
    //    and combine with `<config_dir>/.config.json` / `~/.claude.json` `oauthAccount.emailAddress`.
    let cred_path = config_dir.join(".credentials.json");
    let (cred_raw, auth_source, source_path_str) = if let Some(kc_raw) =
        read_claude_macos_keychain_credentials(config_dir, is_custom_config_dir)
    {
        (
            Some(kc_raw),
            "keychain",
            format!("keychain:Claude Code-credentials:{}", config_dir.display()),
        )
    } else if let Ok(file_raw) = std::fs::read_to_string(&cred_path) {
        (
            Some(file_raw),
            "credentials_file",
            cred_path.display().to_string(),
        )
    } else {
        (None, "none", cred_path.display().to_string())
    };

    let Some(raw) = cred_raw else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let oauth = val.get("claudeAiOauth").unwrap_or(&val);
    let access_token =
        non_empty_str(oauth.get("accessToken")).or_else(|| non_empty_str(val.get("accessToken")));
    let refresh_token =
        non_empty_str(oauth.get("refreshToken")).or_else(|| non_empty_str(val.get("refreshToken")));
    if access_token.is_none() && refresh_token.is_none() {
        return;
    }
    let expires_at_ms = oauth.get("expiresAt").and_then(Value::as_i64);
    let refresh_expires_at_ms = oauth.get("refreshTokenExpiresAt").and_then(Value::as_i64);
    let plan = non_empty_str(oauth.get("subscriptionType"))
        .or_else(|| non_empty_str(oauth.get("rateLimitTier")));
    let (meta_email, meta_org_id, _meta_org_name) =
        read_claude_oauth_account_meta(config_dir, is_custom_config_dir, home);
    let email = meta_email
        .or_else(|| non_empty_str(val.get("oauthAccount").and_then(|o| o.get("emailAddress"))))
        .or_else(|| non_empty_str(oauth.get("email")));

    let has_valid_refresh =
        refresh_token.is_some() && refresh_expires_at_ms.is_none_or(|exp| exp > now_ms);
    let has_valid_access = access_token.is_some() && expires_at_ms.is_none_or(|exp| exp > now_ms);
    // 1:1 OpenBot: a valid refreshToken keeps the Claude session active even when accessToken expired.
    let active = has_valid_refresh || has_valid_access;

    let mut headers = BTreeMap::new();
    headers.insert("x-claude-auth-source".to_string(), auth_source.to_string());
    if has_valid_refresh {
        headers.insert("x-claude-has-refresh-token".to_string(), "true".to_string());
    }

    let label = match (profile_name, &email, &plan) {
        ("default", Some(em), _) => format!("Claude Code ({em})"),
        ("default", None, Some(pl)) => format!("Claude Code ({pl})"),
        ("default", None, None) => "Claude Code".to_string(),
        (_, Some(em), _) => format!("Claude Code ({em})"),
        (p, None, _) => format!("Claude Code · {p}"),
    };

    let id = id_override
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("claude_code:{profile_name}"));

    out.push(SubscriptionAccount {
        id,
        kind: SubscriptionKind::ClaudeCode,
        label,
        email,
        account_id: meta_org_id,
        plan,
        active,
        base_url: Some("https://api.anthropic.com/v1".to_string()),
        protocol: ProtocolKind::AnthropicMessages,
        default_model: Some("claude-sonnet-4-6".to_string()),
        source_path: source_path_str,
        expires_at_ms,
        access_token,
        headers,
    });
}

/// Probes Claude Code sign-in state via `<claude_bin> auth status --json` (1:1 OpenBot fallback
/// when Keychain / `.credentials.json` didn't directly expose credentials).
pub fn probe_claude_cli_auth_status(
    claude_bin: &Path,
    config_dir: Option<&Path>,
) -> Option<SubscriptionAccount> {
    if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return None;
    }
    let prog = claude_bin.to_string_lossy().to_string();
    let mut env_owned: Vec<(String, String)> = Vec::new();
    if let Some(dir) = config_dir {
        env_owned.push((
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.to_string_lossy().to_string(),
        ));
    }
    let env_refs: Vec<(&str, &str)> = env_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let out = run_command_with_timeout(
        &prog,
        &["auth", "status", "--json"],
        &env_refs,
        std::time::Duration::from_millis(3500),
    )?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let val: Value = serde_json::from_str(raw.trim()).ok()?;
    if !val
        .get("loggedIn")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let email = non_empty_str(val.get("email"));
    let org_id = non_empty_str(val.get("orgId"));
    let plan =
        non_empty_str(val.get("subscriptionType")).or_else(|| non_empty_str(val.get("authMethod")));
    let label = match (&email, &plan) {
        (Some(em), _) => format!("Claude Code ({em})"),
        (None, Some(pl)) => format!("Claude Code ({pl})"),
        (None, None) => "Claude Code".to_string(),
    };
    let mut headers = BTreeMap::new();
    headers.insert(
        "x-claude-auth-source".to_string(),
        "cli_auth_status".to_string(),
    );
    headers.insert("x-claude-cli-verified".to_string(), "true".to_string());
    Some(SubscriptionAccount {
        id: "claude_code:default".to_string(),
        kind: SubscriptionKind::ClaudeCode,
        label,
        email,
        account_id: org_id,
        plan,
        active: true,
        base_url: Some("https://api.anthropic.com/v1".to_string()),
        protocol: ProtocolKind::AnthropicMessages,
        default_model: Some("claude-sonnet-4-6".to_string()),
        source_path: format!("cli:{}", claude_bin.display()),
        expires_at_ms: None,
        access_token: None,
        headers,
    })
}

pub fn scan_claude_dirs(home: &Path, now_ms: i64, out: &mut Vec<SubscriptionAccount>) {
    // 1. Always scan default `~/.claude` (even if `~/.claude` dir is absent, macOS Keychain + `~/.claude.json`
    //    may hold active Claude Code sign-in credentials!).
    let default_claude = home.join(".claude");
    scan_claude_config_dir(&default_claude, false, home, "default", None, now_ms, out);

    // 2. Scan extra sibling profile directories (`~/.claude-*`, `~/.claude_*`)
    if let Ok(entries) = std::fs::read_dir(home) {
        let mut extras: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let path = e.path();
                if path.is_dir() && name.starts_with(".claude") && name != ".claude" {
                    let suffix = name
                        .strip_prefix(".claude")
                        .unwrap_or("")
                        .trim_matches(|c| c == '-' || c == '_');
                    if !suffix.is_empty() && !suffix.starts_with('.') && suffix != "launch" {
                        return Some((suffix.to_string(), path));
                    }
                }
                None
            })
            .collect();
        extras.sort_by(|a, b| a.0.cmp(&b.0));
        for (profile_name, dir) in extras {
            scan_claude_config_dir(&dir, true, home, &profile_name, None, now_ms, out);
        }
    }
}

pub(super) fn scan_copilot_dir(dir: &Path, out: &mut Vec<SubscriptionAccount>) {
    let mut seen_users = HashMap::<String, usize>::new();
    for filename in ["hosts.json", "apps.json"] {
        let path = dir.join(filename);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        for (host_key, entry) in map {
            let Some(token) = non_empty_str(entry.get("oauth_token")) else {
                continue;
            };
            let user = non_empty_str(entry.get("user")).unwrap_or_else(|| host_key.clone());
            if seen_users.contains_key(&user) {
                continue;
            }
            seen_users.insert(user.clone(), out.len());
            out.push(SubscriptionAccount {
                id: format!("github_copilot:{user}"),
                kind: SubscriptionKind::GitHubCopilot,
                label: format!("GitHub Copilot ({user})"),
                email: None,
                account_id: Some(user),
                plan: Some("copilot".to_string()),
                active: true,
                base_url: Some("https://api.githubcopilot.com".to_string()),
                protocol: ProtocolKind::ChatCompletions,
                default_model: Some("gpt-4o".to_string()),
                source_path: path.display().to_string(),
                expires_at_ms: None,
                access_token: Some(token),
                headers: BTreeMap::new(),
            });
        }
    }
}

pub fn scan_gemini_dirs(dir: &Path, now_ms: i64, out: &mut Vec<SubscriptionAccount>) {
    // 1. Check oauth_creds.json
    if let Some(acc) = scan_gemini_dir(dir, now_ms) {
        out.push(acc);
    }

    // 2. Check jetski-standalone-oauth-token
    let jetski_path = dir.join("jetski-standalone-oauth-token");
    if let Ok(raw) = std::fs::read_to_string(&jetski_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let token_obj = val.get("token");
            let access_token = non_empty_str(token_obj.and_then(|t| t.get("access_token")));
            let refresh_token = non_empty_str(token_obj.and_then(|t| t.get("refresh_token")));
            let email = non_empty_str(val.get("id_token_email"));

            if access_token.is_some() || refresh_token.is_some() {
                let expires_at_ms = token_obj
                    .and_then(|t| t.get("expiry"))
                    .and_then(|e| {
                        if let Some(s) = e.as_str() {
                            chrono::DateTime::parse_from_rfc3339(s)
                                .ok()
                                .map(|dt| dt.timestamp_millis())
                        } else {
                            e.as_i64()
                                .map(|v| if v < 100_000_000_000 { v * 1000 } else { v })
                        }
                    })
                    .or_else(|| {
                        token_obj
                            .and_then(|t| t.get("expires_in"))
                            .and_then(Value::as_i64)
                            .map(|sec| now_ms.saturating_add(sec * 1000))
                    });

                let active = (access_token.is_some()
                    && expires_at_ms.is_none_or(|exp| exp > now_ms))
                    || refresh_token.is_some();
                let label = match &email {
                    Some(em) => format!("Gemini Jetski ({em})"),
                    None => "Gemini Jetski Standalone".to_string(),
                };

                out.push(SubscriptionAccount {
                    id: format!("gemini_jetski:{}", email.as_deref().unwrap_or("default")),
                    kind: SubscriptionKind::GeminiCodeAssist,
                    label,
                    email,
                    account_id: None,
                    plan: non_empty_str(val.get("auth_method"))
                        .or_else(|| Some("consumer".to_string())),
                    active,
                    base_url: Some("https://cloudcode-pa.googleapis.com/v1internal".to_string()),
                    protocol: ProtocolKind::GeminiGenerateContent,
                    default_model: Some("gemini-2.5-pro".to_string()),
                    source_path: jetski_path.display().to_string(),
                    expires_at_ms,
                    access_token,
                    headers: BTreeMap::new(),
                });
            }
        }
    }
}
