use super::*;

/// Returns `true` ONLY for subscription items whose credentials can safely be reused across
/// devices or on a remote server without breaking sessions or leaking loopback-only proxy configs.
///
/// Explicitly **blocked** from cross-device / remote sync:
/// - Any local loopback proxy (`127.0.0.1`, `localhost`, `[::1]`) or local proxy model alias (`codex/*`, `auto/*`).
/// - OpenAI Codex / ChatGPT OAuth (`CodexChatGpt`), whose single-use rotating refresh tokens trigger
///   mutual invalidation and reuse-detection session revocation across devices.
/// - Ephemeral / device-bound OAuth sessions (`GeminiCodeAssist`, `Antigravity`, `GrokSuperGrok`,
///   `GitHubCopilot`, and Claude Code `.credentials.json` / `sk-ant-oat*` OAuth tokens).
///
/// Explicitly **allowed**:
/// - Reusable Google Vertex AI ADC (`GoogleVertex`) with valid non-loopback endpoint.
/// - Static Anthropic API keys configured in `~/.claude/settings.json` with a non-loopback endpoint.
pub fn is_cross_device_syncable_subscription(item: &ClientSubscriptionSyncItem) -> bool {
    let acc = &item.account;
    if !acc.active {
        return false;
    }
    if acc.base_url.as_deref().is_some_and(is_loopback_server_url) {
        return false;
    }
    if acc
        .base_url
        .as_deref()
        .is_some_and(crate::gateway::protocol::is_cloudcode_pa_url)
    {
        return false;
    }
    if acc
        .default_model
        .as_deref()
        .is_some_and(is_local_proxy_model_alias)
    {
        return false;
    }

    match acc.kind {
        SubscriptionKind::GoogleVertex => {
            item.vertex_adc.is_some()
                || item
                    .access_token
                    .as_deref()
                    .or(acc.access_token.as_deref())
                    .is_some_and(|t| !t.trim().is_empty())
        }
        SubscriptionKind::ClaudeCode => {
            let tok = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .unwrap_or("");
            let is_settings_source =
                acc.id == "claude_code:settings" || acc.source_path.ends_with("settings.json");
            let is_oauth_token = tok.starts_with("sk-ant-oat")
                || acc.expires_at_ms.is_some()
                || acc.source_path.ends_with(".credentials.json");
            is_settings_source && !is_oauth_token && !tok.is_empty()
        }
        SubscriptionKind::FabushiCloud | SubscriptionKind::OpenCodeGo => {
            let tok = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .unwrap_or("");
            acc.expires_at_ms.is_none() && (tok.starts_with("fb_sk_") || tok.starts_with("oc_sk_"))
        }
        SubscriptionKind::CodexChatGpt
        | SubscriptionKind::GeminiCodeAssist
        | SubscriptionKind::Antigravity
        | SubscriptionKind::GrokSuperGrok
        | SubscriptionKind::GitHubCopilot => false,
    }
}

/// Discovers local subscriptions under `home` and enriches them with unredacted tokens and
/// refreshable credentials.
///
/// When `target_is_remote` is `true`, only cross-device-safe credentials (verified via
/// [`is_cross_device_syncable_subscription`]) are returned: local loopback proxies (e.g.
/// `http://127.0.0.1:3425/...`) and non-reusable rotating/ephemeral OAuth sessions (such as
/// Codex OAuth, Claude `.credentials.json` OAuth, Gemini Code Assist, Antigravity, Grok, Copilot)
/// are strictly excluded so they are never rewritten against wrong upstream hosts or mutually
/// revoked across devices.
pub fn discover_syncable_subscriptions_in_home(
    home: &Path,
    codex_home_override: Option<&Path>,
    target_is_remote: bool,
) -> Vec<ClientSubscriptionSyncItem> {
    let reg = discover_subscriptions_in_home(home, codex_home_override);
    let vertex_location = read_magpie_vertex_location(home);
    let cached_codex_models = read_local_codex_cached_models(home, codex_home_override);
    let (cached_vertex_models, cached_gemini_models) =
        read_local_vertex_and_gemini_cached_models(home, codex_home_override);
    let mut items = Vec::with_capacity(reg.accounts.len());

    for mut acc in reg.accounts {
        let access_token = acc.access_token.clone();
        let mut raw_headers = acc.headers.clone();
        let mut vertex_adc = None;
        let mut codex_oauth = None;
        let mut region_id = None;

        acc.label = normalize_sync_display_label(&acc.label, acc.kind);
        acc.plan = normalize_sync_plan_label(acc.plan.take(), acc.kind);

        match acc.kind {
            SubscriptionKind::GoogleVertex => {
                vertex_adc = read_vertex_adc_for_account(&acc, home);
                region_id = vertex_location
                    .clone()
                    .or_else(|| Some("global".to_string()));
                if let Some(ref adc) = vertex_adc {
                    if acc.account_id.is_none() {
                        acc.account_id = adc.quota_project_id.clone();
                    }
                    if let Some(ref proj) = adc.quota_project_id {
                        raw_headers
                            .entry("x-goog-user-project".to_string())
                            .or_insert_with(|| proj.clone());
                    }
                }
                // Keep Vertex title concise so it doesn't duplicate the project ID shown on the subtitle line
                if let Some(ref em) = acc.email {
                    acc.label = format!("Google Vertex AI ({em})");
                }
            }
            SubscriptionKind::CodexChatGpt => {
                codex_oauth = read_codex_oauth_for_account(&acc, home, codex_home_override);
            }
            _ => {}
        }

        let extra_models: &[String] = match acc.kind {
            SubscriptionKind::GoogleVertex => &cached_vertex_models,
            SubscriptionKind::CodexChatGpt => &cached_codex_models,
            SubscriptionKind::GeminiCodeAssist => &cached_gemini_models,
            _ => &[],
        };
        let available_models =
            build_available_models(acc.kind, acc.default_model.as_deref(), extra_models);

        let sync_item = ClientSubscriptionSyncItem {
            account: acc,
            access_token,
            raw_headers,
            vertex_adc,
            codex_oauth,
            region_id,
            available_models,
        };

        if target_is_remote && !is_cross_device_syncable_subscription(&sync_item) {
            continue;
        }

        items.push(sync_item);
    }

    dedup_syncable_items(items)
}

/// Scans an isolated local multi-account directory (`<accounts_root>/<provider>/<account_id>/`)
/// matching OpenBot's `ProviderAccountStore` layout (up to 20 accounts per provider).
pub(super) fn scan_isolated_provider_accounts(
    accounts_root: &Path,
    now_ms: i64,
    out: &mut Vec<SubscriptionAccount>,
) {
    let codex_root = accounts_root.join("codex");
    if let Ok(entries) = std::fs::read_dir(&codex_root) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().take(19) {
            if let Some(mut acc) = scan_codex_dir(&dir, now_ms) {
                if let Some(slot) = dir.file_name().and_then(|s| s.to_str()) {
                    acc.id = format!("codex_acct:{slot}");
                }
                if acc.active {
                    out.push(acc);
                }
            }
        }
    }

    let claude_root = accounts_root.join("claude");
    if let Ok(entries) = std::fs::read_dir(&claude_root) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().take(19) {
            let Some(slot) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let acct_id = format!("claude_acct:{slot}");
            let mut slot_accs = Vec::new();
            // When `CLAUDE_CONFIG_DIR=<slot_dir>`, Claude writes `.credentials.json` / `.claude.json`
            // / `settings.json` directly into `<slot_dir>` (and macOS Keychain suffixed with sha256(dir)[..8]).
            scan_claude_config_dir(
                &dir,
                true,
                &dir,
                slot,
                Some(&acct_id),
                now_ms,
                &mut slot_accs,
            );
            if slot_accs.is_empty() && dir.join(".claude").is_dir() {
                scan_claude_config_dir(
                    &dir.join(".claude"),
                    true,
                    &dir,
                    slot,
                    Some(&acct_id),
                    now_ms,
                    &mut slot_accs,
                );
            }
            for acc in slot_accs {
                if acc.active {
                    out.push(acc);
                }
            }
        }
    }

    let grok_root = accounts_root.join("grok");
    if let Ok(entries) = std::fs::read_dir(&grok_root) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().take(19) {
            if let Some(mut acc) = scan_grok_dir(&dir) {
                if let Some(slot) = dir.file_name().and_then(|s| s.to_str()) {
                    acc.id = format!("grok_acct:{slot}");
                }
                if acc.active {
                    out.push(acc);
                }
            }
        }
    }

    for folder in ["antigravity", "gemini"] {
        let root = accounts_root.join(folder);
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs.into_iter().take(19) {
                let Some(slot) = dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some(mut acc) =
                    scan_antigravity_dir(&dir).or_else(|| scan_gemini_dir(&dir, now_ms))
                {
                    acc.id = format!("{folder}_acct:{slot}");
                    if acc.active {
                        out.push(acc);
                    }
                }
            }
        }
    }
}

/// Scans OpenBot's own native `provider-accounts` store (`openbot-provider-accounts-v1.json` +
/// `provider-accounts/<a16hex>/`) in read-only mode so additional accounts added in OpenBot on
/// this computer are seamlessly discovered as well.
pub(super) fn scan_external_openbot_provider_accounts(
    home: &Path,
    now_ms: i64,
    out: &mut Vec<SubscriptionAccount>,
) {
    let mut candidate_roots: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        candidate_roots.push(
            home.join("Library")
                .join("Application Support")
                .join("OpenBot"),
        );
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            candidate_roots.push(PathBuf::from(appdata).join("OpenBot"));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        candidate_roots.push(home.join(".config").join("OpenBot"));
        candidate_roots.push(home.join(".local").join("share").join("OpenBot"));
    }

    for ob_root in candidate_roots {
        let index_path = ob_root.join("openbot-provider-accounts-v1.json");
        let accounts_dir = ob_root.join("provider-accounts");
        let Ok(raw) = std::fs::read_to_string(&index_path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(entries) = val.get("accounts").and_then(Value::as_array) else {
            continue;
        };
        for entry in entries.iter().take(64) {
            let Some(acct_id) = non_empty_str(entry.get("id")) else {
                continue;
            };
            let Some(provider) = non_empty_str(entry.get("provider")) else {
                continue;
            };
            let slot_dir = accounts_dir.join(&acct_id);
            if !slot_dir.is_dir() {
                continue;
            }
            match provider.as_str() {
                "codex" => {
                    if let Some(mut acc) = scan_codex_dir(&slot_dir, now_ms) {
                        acc.id = format!("codex_acct:openbot_{acct_id}");
                        if acc.active {
                            out.push(acc);
                        }
                    }
                }
                "claude" => {
                    let id = format!("claude_acct:openbot_{acct_id}");
                    let mut slot_accs = Vec::new();
                    scan_claude_config_dir(
                        &slot_dir,
                        true,
                        &slot_dir,
                        &acct_id,
                        Some(&id),
                        now_ms,
                        &mut slot_accs,
                    );
                    for acc in slot_accs {
                        if acc.active {
                            out.push(acc);
                        }
                    }
                }
                "grok" => {
                    if let Some(mut acc) = scan_grok_dir(&slot_dir) {
                        acc.id = format!("grok_acct:openbot_{acct_id}");
                        if acc.active {
                            out.push(acc);
                        }
                    }
                }
                "antigravity" => {
                    if let Some(mut acc) = scan_antigravity_dir(&slot_dir)
                        .or_else(|| scan_gemini_dir(&slot_dir, now_ms))
                    {
                        acc.id = format!("antigravity_acct:openbot_{acct_id}");
                        if acc.active {
                            out.push(acc);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// OpenBot-aligned native local account discovery for this machine ONLY.
///
/// Unlike legacy `discover_subscriptions_in_home`:
/// - Does NOT scrape third-party `~/.config/magpie/logins.json` or `~/.config/magpie/providers.json`
///   (which caused stale/duplicate ChatGPT & Gemini accounts to appear).
/// - Does NOT auto-import `~/.config/gcloud/application_default_credentials.json` (`Google Vertex AI`).
/// - Skips inactive/expired credentials without a refresh token and skips local loopback proxy wrappers
///   (`127.0.0.1`, `localhost`, `codex/*`, `auto/*`).
/// - Scans canonical native CLI auth files (`~/.codex/auth.json`, `~/.claude/`, `~/.grok/`,
///   `~/.antigravity/`, `~/.gemini/oauth_creds.json`, `~/.config/github-copilot/`) plus optional
///   isolated multi-account slots under `accounts_root` (up to 20 per provider).
pub fn discover_openbot_native_local_accounts_in_home(
    home: &Path,
    codex_home_override: Option<&Path>,
    accounts_root: Option<&Path>,
) -> Vec<ClientSubscriptionSyncItem> {
    let now_ms = Utc::now().timestamp_millis();
    let mut accounts = Vec::new();

    // 1. Codex / ChatGPT native default account (~/.codex/auth.json)
    let codex_dir = codex_home_override
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    if let Some(codex_acc) = scan_codex_dir(&codex_dir, now_ms) {
        accounts.push(codex_acc);
    }

    // 2. Claude Code (macOS Keychain + ~/.claude/.credentials.json + ~/.claude.json + settings.json)
    scan_claude_dirs(home, now_ms, &mut accounts);

    // 3. Grok (~/.grok)
    if let Some(grok_acc) = scan_grok_dir(&home.join(".grok")) {
        accounts.push(grok_acc);
    }

    // 4. Gemini / Antigravity (~/.antigravity, ~/.gemini/antigravity, ~/.gemini/oauth_creds.json)
    if let Some(agy_acc) = scan_antigravity_dir(&home.join(".antigravity"))
        .or_else(|| scan_antigravity_dir(&home.join(".gemini").join("antigravity")))
    {
        accounts.push(agy_acc);
    }
    if let Some(gem_acc) = scan_gemini_dir(&home.join(".gemini"), now_ms) {
        accounts.push(gem_acc);
    }

    // 5. GitHub Copilot (~/.config/github-copilot)
    scan_copilot_dir(&home.join(".config").join("github-copilot"), &mut accounts);

    // 6. Isolated user-added multi-accounts (<accounts_root>/<provider>/<slot>/)
    if let Some(root) = accounts_root {
        scan_isolated_provider_accounts(root, now_ms, &mut accounts);
    }

    // 7. Read-only reuse of OpenBot's own native multi-account store when present on this computer
    scan_external_openbot_provider_accounts(home, now_ms, &mut accounts);

    // Drop inactive accounts, local loopback proxy wrappers, and local proxy model aliases.
    accounts.retain(|acc| {
        if !acc.active {
            return false;
        }
        if acc.base_url.as_deref().is_some_and(is_loopback_server_url) {
            return false;
        }
        if acc
            .default_model
            .as_deref()
            .is_some_and(is_local_proxy_model_alias)
        {
            return false;
        }
        true
    });

    let cached_codex_models = read_local_codex_cached_models(home, codex_home_override);
    let (_cached_vertex_models, cached_gemini_models) =
        read_local_vertex_and_gemini_cached_models(home, codex_home_override);

    let mut items = Vec::with_capacity(accounts.len());
    for mut acc in accounts {
        let access_token = acc.access_token.clone();
        let raw_headers = acc.headers.clone();
        let mut codex_oauth = None;

        acc.label = normalize_sync_display_label(&acc.label, acc.kind);
        acc.plan = normalize_sync_plan_label(acc.plan.take(), acc.kind);

        if acc.kind == SubscriptionKind::CodexChatGpt {
            // For isolated accounts under `<accounts_root>/codex/<slot>/`, read `auth.json` directly
            // from the account's own `source_path` rather than falling back to `~/.codex/auth.json`.
            if acc.id.starts_with("codex_acct:") {
                let path = PathBuf::from(&acc.source_path);
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    codex_oauth = CodexTokenManager::from_auth_json_str(&raw).map(|mgr| {
                        CodexOAuthCredentials {
                            refresh_token: mgr.refresh_token().to_string(),
                            client_id: Some(mgr.client_id().to_string()),
                            token_url: Some(mgr.token_url().to_string()),
                        }
                    });
                }
            } else {
                codex_oauth = read_codex_oauth_for_account(&acc, home, codex_home_override);
            }
        }

        let extra_models: &[String] = match acc.kind {
            SubscriptionKind::CodexChatGpt => &cached_codex_models,
            SubscriptionKind::GeminiCodeAssist | SubscriptionKind::Antigravity => {
                &cached_gemini_models
            }
            _ => &[],
        };
        let available_models =
            build_available_models(acc.kind, acc.default_model.as_deref(), extra_models);

        items.push(ClientSubscriptionSyncItem {
            account: acc,
            access_token,
            raw_headers,
            vertex_adc: None,
            codex_oauth,
            region_id: None,
            available_models,
        });
    }

    dedup_syncable_items(items)
}

#[cfg(test)]
mod codex_default_and_oauth_recovery_tests {
    use super::*;
    use crate::gateway::{IpPreference, ProxyRouteCandidate};

    #[test]
    fn chatgpt_codex_model_helpers_and_oauth_recovery_plan() {
        assert_eq!(DEFAULT_CODEX_CHATGPT_MODEL, "gpt-6.1-sol");
        assert!(is_chatgpt_codex_base_url(
            "https://chatgpt.com/backend-api/codex"
        ));
        assert!(!is_chatgpt_codex_base_url("https://api.openai.com/v1"));
        assert!(!is_chatgpt_codex_base_url(
            "http://127.0.0.1:8080/backend-api/codex"
        ));

        assert!(is_unsupported_chatgpt_codex_model("codex-mini-latest"));
        assert!(is_unsupported_chatgpt_codex_model("gpt-4o"));
        assert!(!is_unsupported_chatgpt_codex_model("gpt-6.1-sol"));

        let direct_plan = build_oauth_recovery_plan(&[ProxyRouteCandidate::Direct]);
        assert_eq!(direct_plan.len(), 2);
        assert_eq!(direct_plan[0], (ProxyRouteCandidate::Direct, IpPreference::Ipv4Only, false));
        assert_eq!(direct_plan[1], (ProxyRouteCandidate::Direct, IpPreference::Ipv6Only, true));

        let mixed_plan = build_oauth_recovery_plan(&[
            ProxyRouteCandidate::Proxy("http://127.0.0.1:10808".to_string()),
            ProxyRouteCandidate::Direct,
        ]);
        assert_eq!(mixed_plan.len(), 3);
        assert!(!mixed_plan[0].2);
        assert_eq!(mixed_plan[1], (ProxyRouteCandidate::Direct, IpPreference::Ipv4Only, false));
        assert_eq!(mixed_plan[2], (ProxyRouteCandidate::Direct, IpPreference::Ipv6Only, true));
    }
}
