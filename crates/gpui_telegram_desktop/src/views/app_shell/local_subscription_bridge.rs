//! Client-side local AI subscription discovery & server bridge (Plan C architecture).
//!
//! Runs `fabushi_harness::gateway::discover_syncable_subscriptions_in_home` directly on the user's desktop
//! machine (macOS / Windows / Linux) so local credentials (`~/.config/gcloud`, `~/.config/magpie`,
//! `~/.codex`, `~/.claude`, `~/.gemini`, GitHub Copilot, Antigravity, Grok) are discovered even
//! when the desktop client is connected to a remote cloud server (e.g. `https://connect.ombhrum.com`).
//!
//! Dual-mode sync ensures instant out-of-the-box functionality:
//! 1. **Native sync (v1.3.3+ server)**: `POST /api/v1/hermes/magpie/subscriptions/sync` uploads the
//!    discovered subscription bundles + OAuth refresh credentials so the server registers native
//!    `VertexTokenManager` / `CodexTokenManager` instances and persists them cleanly.
//! 2. **Graceful legacy fallback (v1.3.0 servers)**: If `/subscriptions/sync` returns 404/405, the
//!    desktop client refreshes the OAuth2 access token locally via `VertexTokenManager` /
//!    `CodexTokenManager` and registers/activates the provider through the existing
//!    `POST /api/v1/hermes/magpie/providers` endpoint, while keeping all locally discovered cards
//!    visible in the UI and maintaining a background token keep-alive refresher.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bot_browser::e2ee_sync::AiOauthVaultBundle;
use chrono::Utc;
use fabushi_harness::gateway::{
    ClientSubscriptionSyncItem, CodexTokenManager, CompactModelsCatalog,
    DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS, SubscriptionKind, VertexTokenManager,
    default_models_for_subscription_kind, discover_openbot_native_local_accounts_in_home,
    extract_jwt_exp_ms, fetch_live_upstream_models, fetch_models_dev_catalog,
    is_cross_device_syncable_subscription, is_loopback_server_url, merge_discovered_models,
};
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::providers::{
    ApiMode, ProviderRouter, ProviderRouterState, classify_provider_auth_error_code,
    format_provider_unavailable_reason, sanitize_router_state_for_cross_device,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_client::net::hermes_client::{
    MagpieProbeRequest, MagpieRefreshProviderRequest, MagpieSaveProviderRequest, MagpieStateDto,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::views::settings::sections::settings_ai_providers::{
    SubscriptionAccountDto, SubscriptionActivateRequest, SubscriptionActivateResponse,
};

/// Verified local availability status for a discovered subscription item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSubscriptionHealth {
    pub usable: bool,
    pub error_code: Option<String>,
    pub reason: Option<String>,
}

impl LocalSubscriptionHealth {
    pub fn usable() -> Self {
        Self {
            usable: true,
            error_code: None,
            reason: None,
        }
    }

    pub fn unavailable(error_code: impl Into<String>, reason: impl Into<String>) -> Self {
        let code = error_code.into();
        let msg = reason.into();
        Self {
            usable: false,
            error_code: (!code.trim().is_empty()).then_some(code),
            reason: (!msg.trim().is_empty()).then_some(msg),
        }
    }
}

/// Active interactive browser/CLI re-authentication session for a provider/subscription.
#[derive(Debug)]
pub struct ActiveProviderReauth {
    pub provider_id: String,
    pub display_name: String,
    pub status_zh: String,
    pub status_en: String,
    pub generation: u64,
    pub cancel_tx: tokio::sync::watch::Sender<bool>,
}

/// Per-`AppShell` state for client-side local AI subscription discovery, re-auth, and legacy token keep-alive.
#[derive(Debug, Default)]
pub struct ShellMagpieLocalState {
    /// Cached client-discovered local subscription bundles (secrets redacted in `Debug`).
    pub discovered_items: Vec<ClientSubscriptionSyncItem>,
    /// Verified local availability per discovered subscription ID.
    pub discovered_health: HashMap<String, LocalSubscriptionHealth>,
    /// Latest live `MagpieStateDto` fetched from Settings/Magpie backend for cross-view sync.
    pub latest_state: Option<MagpieStateDto>,
    /// Latest server-fetched subscription DTOs for cross-view model catalog sync.
    pub server_subscriptions: Vec<SubscriptionAccountDto>,
    /// Auth generation for which automatic startup bootstrap has already been dispatched.
    pub bootstrapped_auth_generation: Option<u64>,
    /// Generation counter for cancelling stale legacy keep-alive loops.
    pub legacy_keepalive_generation: u64,
    /// Currently active legacy-synced subscription ID (when connected to a v1.3.0 server).
    pub active_legacy_subscription_id: Option<String>,
    /// Currently active model override for the legacy-synced subscription.
    pub active_legacy_model: Option<String>,
    /// Currently active verified local subscription ID (authoritative when connected to a remote server).
    pub active_local_provider_id: Option<String>,
    /// Currently active model selected for the verified local subscription.
    pub active_local_model: Option<String>,
    /// Currently running interactive browser/CLI re-authentication session, if any.
    pub reauth_in_progress: Option<ActiveProviderReauth>,
    /// Generation counter for interactive re-authentication sessions.
    pub reauth_generation: u64,
    /// Provider/subscription IDs currently executing a force refresh & re-activate check.
    pub refreshing_provider_ids: HashSet<String>,
    /// Probed managed runtime download/install states for all 13 OpenBot CLI providers.
    pub runtime_probes: std::collections::BTreeMap<
        String,
        fabushi_harness::runtime_downloads::ProviderRuntimeProbeState,
    >,
    /// Active runtime download cancel senders keyed by canonical provider ID.
    pub runtime_download_cancels: HashMap<String, tokio::sync::watch::Sender<bool>>,
    /// Persisted per-provider model visibility switches (`模型`).
    pub model_visibility: fabushi_harness::runtime_downloads::ProviderModelVisibilityStore,
    /// Persisted local OpenBot provider preferences (default provider, enabled flags, local API keys).
    pub provider_prefs: fabushi_harness::runtime_downloads::LocalProviderPrefsStore,
}

impl ShellMagpieLocalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active_reauth(&mut self) -> bool {
        self.reauth_generation = self.reauth_generation.wrapping_add(1);
        if let Some(active) = self.reauth_in_progress.take() {
            let _ = active.cancel_tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn cancel_runtime_download(&mut self, provider_id: &str) -> bool {
        if let Some(tx) = self.runtime_download_cancels.remove(provider_id) {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn reset_on_logout(&mut self) {
        self.cancel_active_reauth();
        for (_, tx) in self.runtime_download_cancels.drain() {
            let _ = tx.send(true);
        }
        self.discovered_items.clear();
        self.discovered_health.clear();
        self.latest_state = None;
        self.server_subscriptions.clear();
        self.bootstrapped_auth_generation = None;
        self.legacy_keepalive_generation = self.legacy_keepalive_generation.wrapping_add(1);
        self.active_legacy_subscription_id = None;
        self.active_legacy_model = None;
        self.active_local_provider_id = None;
        self.active_local_model = None;
        self.refreshing_provider_ids.clear();
    }

    pub fn is_local_item_usable(&self, id: &str) -> bool {
        self.discovered_health.get(id).is_none_or(|h| h.usable)
    }

    /// Returns verified usable local accounts only — expired, revoked, or broken credentials
    /// are excluded so users never see unusable accounts in Providers or Model Picker.
    pub fn cached_dtos(&self, active_provider: Option<&str>) -> Vec<SubscriptionAccountDto> {
        self.discovered_items
            .iter()
            .filter_map(|item| {
                let dto = sync_item_to_account_dto_with_health(
                    item,
                    active_provider,
                    self.discovered_health.get(&item.account.id),
                );
                dto.usable.then_some(dto)
            })
            .collect()
    }
}

/// Resolves the current desktop user's home directory across macOS, Linux, and Windows.
pub fn resolve_local_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
}

/// Resolves the local isolated OpenBot-style multi-account store directory (`provider-accounts`).
/// Each additional account added via "+ 添加账号" lives in `<root>/<provider>/<slot>/`.
pub fn openbot_provider_accounts_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("GPUI_OPENBOT_ACCOUNTS_DIR").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    let is_beta = gpui_telegram_client::ClientConfig::is_prerelease_build();
    resolve_local_home_dir().map(|h| {
        #[cfg(target_os = "macos")]
        {
            let dir_name = if is_beta { "gpui-telegram-beta" } else { "gpui-telegram" };
            h.join("Library")
                .join("Application Support")
                .join(dir_name)
                .join("openbot")
                .join("provider-accounts")
        }
        #[cfg(target_os = "windows")]
        {
            let dir_name = if is_beta { "gpui-telegram-beta" } else { "gpui-telegram" };
            std::env::var_os("APPDATA")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| h.join("AppData").join("Roaming"))
                .join(dir_name)
                .join("openbot")
                .join("provider-accounts")
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let dir_name = if is_beta { "gpui_telegram_beta" } else { "gpui_telegram" };
            h.join(".config")
                .join(dir_name)
                .join("openbot")
                .join("provider-accounts")
        }
    })
}

/// Resolves the default OpenBot runtime data directory (`<app_config>/openbot`).
pub fn openbot_runtime_data_dir_default() -> Option<PathBuf> {
    openbot_provider_accounts_dir().and_then(|p| p.parent().map(PathBuf::from))
}

/// Maps an isolated multi-account ID (`codex_acct:<slot>`, `claude_acct:<slot>`,
/// `grok_acct:<slot>`, `antigravity_acct:<slot>`, `gemini_acct:<slot>`) to its isolated home dir.
/// Returns `None` for non-isolated IDs, read-only external OpenBot mirrors (`openbot_*`), or
/// unsafe path segments.
pub fn isolated_slot_dir_for_account_id(account_id: &str) -> Option<PathBuf> {
    let (prefix, slot) = account_id.trim().split_once(':')?;
    let provider = match prefix {
        "codex_acct" => "codex",
        "claude_acct" => "claude",
        "grok_acct" => "grok",
        "antigravity_acct" => "antigravity",
        "gemini_acct" => "gemini",
        _ => return None,
    };
    let slot = slot.trim();
    if slot.is_empty()
        || slot.starts_with("openbot_")
        || slot.contains('/')
        || slot.contains('\\')
        || slot.contains("..")
    {
        return None;
    }
    Some(openbot_provider_accounts_dir()?.join(provider).join(slot))
}

/// Creates `path` with owner-only `0o700` permissions on Unix, rejects symlinks, and verifies
/// `0o700` mode fail-closed so credentials are never written to a world-readable directory.
pub fn ensure_owner_only_credential_dir(
    path: &std::path::Path,
    label: &str,
    provider: &str,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: failed to create isolated credential directory path={} provider={provider} label={label} error={e}",
                path.display()
            );
            format!("{label}失败 ({}): {e}", path.display())
        })?;
        let meta = std::fs::symlink_metadata(path).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: failed to inspect isolated credential directory metadata path={} provider={provider} label={label} error={e}",
                path.display()
            );
            format!("无法校验{label}元数据 ({}): {e}", path.display())
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: refusing isolated credential directory that is a symlink or non-directory path={} provider={provider} label={label} is_symlink={} is_dir={}",
                path.display(),
                meta.file_type().is_symlink(),
                meta.is_dir()
            );
            return Err(format!(
                "安全拒绝：{label} '{}' 不是普通目录或为符号链接",
                path.display()
            ));
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: failed to enforce 0700 permissions on isolated credential directory; aborting fail-closed path={} provider={provider} label={label} error={e}",
                path.display()
            );
            format!(
                "安全拒绝：无法将{label} '{}' 权限设为 0700: {e}",
                path.display()
            )
        })?;
        let verified_mode = std::fs::symlink_metadata(path)
            .map_err(|e| format!("无法复验{label}权限 ({}): {e}", path.display()))?
            .permissions()
            .mode()
            & 0o777;
        if verified_mode != 0o700 {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: isolated credential directory permissions remained unsafe after chmod 0700 path={} provider={provider} label={label} actual_mode={verified_mode:04o}",
                path.display()
            );
            return Err(format!(
                "安全拒绝：{label} '{}' 权限为 {:04o}（要求 0700）",
                path.display(),
                verified_mode
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][local_subscription_bridge] P0: failed to create isolated credential directory path={} provider={provider} label={label} error={e}",
                path.display()
            );
            format!("{label}失败 ({}): {e}", path.display())
        })
    }
}

/// Allocates a new isolated multi-account slot (`a<16hex>`) under
/// `<openbot_provider_accounts_dir()>/<provider>/<slot>/` (matching OpenBot `ProviderAccountStore`).
/// Returns `(account_id, slot_name, slot_dir)`.
pub fn allocate_isolated_account_slot(
    provider_key: &str,
) -> Result<(String, String, PathBuf), String> {
    let provider = match provider_key.trim().to_ascii_lowercase().as_str() {
        "codex" | "codex_chatgpt" | "chatgpt" => "codex",
        "claude" | "claude_code" => "claude",
        "grok" | "grok_supergrok" => "grok",
        "antigravity" => "antigravity",
        "gemini" | "gemini_code_assist" => "gemini",
        other => {
            return Err(format!(
                "Provider '{other}' does not support isolated multi-account slots (supported: codex, claude, grok, antigravity, gemini)"
            ));
        }
    };
    let root =
        openbot_provider_accounts_dir().ok_or_else(|| "无法定位多账号存储目录".to_string())?;
    ensure_owner_only_credential_dir(&root, "创建多账号根目录", provider)?;
    let provider_root = root.join(provider);
    ensure_owner_only_credential_dir(&provider_root, "创建账号目录", provider)?;

    let hex16 = &uuid::Uuid::new_v4().simple().to_string()[..16];
    let slot = format!("a{hex16}");
    let slot_dir = provider_root.join(&slot);
    if let Err(err) = ensure_owner_only_credential_dir(&slot_dir, "创建隔离账号槽位", provider) {
        if slot_dir.exists() && !std::fs::symlink_metadata(&slot_dir).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = std::fs::remove_dir_all(&slot_dir);
        }
        return Err(err);
    }
    Ok((format!("{provider}_acct:{slot}"), slot, slot_dir))
}

/// Deletes an app-managed isolated multi-account directory (`*_acct:<slot>`).
pub fn remove_isolated_account_slot(account_id: &str) -> Result<bool, String> {
    let Some(dir) = isolated_slot_dir_for_account_id(account_id) else {
        return Ok(false);
    };
    if !dir.exists() {
        return Ok(false);
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("删除隔离账号目录失败: {e}"))?;
    Ok(true)
}

/// Runs read-only discovery of canonical OpenBot-native local AI credentials on this desktop machine
/// (NO third-party `~/.config/magpie` scraping, NO `~/.config/gcloud` Vertex ADC, NO cloud sync).
pub fn discover_local_subscriptions_for_server(
    _server_base_url: &str,
) -> Vec<ClientSubscriptionSyncItem> {
    discover_all_local_subscriptions_in_home()
}

/// Converts a client-discovered `ClientSubscriptionSyncItem` into a UI `SubscriptionAccountDto`.
pub fn sync_item_to_account_dto(
    item: &ClientSubscriptionSyncItem,
    active_provider: Option<&str>,
) -> SubscriptionAccountDto {
    sync_item_to_account_dto_with_health(item, active_provider, None)
}

fn is_claude_cli_or_refreshable_account(item: &ClientSubscriptionSyncItem) -> bool {
    let acc = &item.account;
    if acc.kind != SubscriptionKind::ClaudeCode {
        return false;
    }
    let has_hdr = |key: &str, expected: &str| {
        acc.headers
            .get(key)
            .or_else(|| item.raw_headers.get(key))
            .is_some_and(|v| v == expected)
    };
    has_hdr("x-claude-has-refresh-token", "true")
        || has_hdr("x-claude-cli-verified", "true")
        || has_hdr("x-claude-auth-source", "api_key_helper")
}

/// Converts a client-discovered `ClientSubscriptionSyncItem` into a UI `SubscriptionAccountDto`,
/// incorporating verified local health (`LocalSubscriptionHealth`) when available.
pub fn sync_item_to_account_dto_with_health(
    item: &ClientSubscriptionSyncItem,
    active_provider: Option<&str>,
    health: Option<&LocalSubscriptionHealth>,
) -> SubscriptionAccountDto {
    let acc = &item.account;
    let mut models = if !item.available_models.is_empty() {
        item.available_models.clone()
    } else {
        default_models_for_subscription_kind(acc.kind)
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };
    if let Some(ref dm) = acc.default_model {
        let trimmed = dm.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with("codex/")
            && !trimmed.starts_with("auto/")
            && !models.iter().any(|m| m == trimmed)
        {
            models.insert(0, trimmed.to_string());
        }
    }

    let now_ms = Utc::now().timestamp_millis();
    let claude_cli_refreshable = is_claude_cli_or_refreshable_account(item);
    let (mut usable, mut unavailable_code, mut unavailable_reason) = health
        .map(|h| (h.usable, h.error_code.clone(), h.reason.clone()))
        .unwrap_or((true, None, None));
    if usable {
        let non_refreshable = acc.kind != SubscriptionKind::GoogleVertex
            && acc.kind != SubscriptionKind::CodexChatGpt
            && !claude_cli_refreshable;
        if non_refreshable && acc.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
            usable = false;
            unavailable_code = Some("token_expired".to_string());
            unavailable_reason = Some("登录凭据已过期，请点击「重新登录」".to_string());
        } else if !acc.active
            && !claude_cli_refreshable
            && item.vertex_adc.is_none()
            && item.codex_oauth.is_none()
            && item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
        {
            usable = false;
            unavailable_code = Some("missing_credentials".to_string());
            unavailable_reason = Some("未检测到有效凭据，请点击「重新登录」".to_string());
        }
    }

    let active = usable
        && active_provider.is_some_and(|ap| {
            ap == acc.id
                || (acc.kind == SubscriptionKind::GoogleVertex
                    && ap == "magpie_provider:google-vertex")
        });

    SubscriptionAccountDto {
        id: acc.id.clone(),
        email: acc.email.clone(),
        account_id: acc.account_id.clone(),
        kind: acc.kind.as_str().to_string(),
        label: acc.label.clone(),
        plan: acc.plan.clone(),
        models,
        active,
        usable,
        unavailable_code,
        unavailable_reason,
    }
}

fn vertex_token_url_from_item(item: &ClientSubscriptionSyncItem) -> Option<String> {
    item.raw_headers
        .iter()
        .chain(item.account.headers.iter())
        .find(|(k, _)| k.eq_ignore_ascii_case("x-vertex-token-url"))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn is_local_offline_test_mode() -> bool {
    if fabushi_harness::brand::BrandEnvResolver::resolve("FORCE_LIVE_HEALTH_CHECK").is_some() {
        return false;
    }
    if cfg!(test)
        || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
        || std::env::var_os("NEXTEST").is_some()
        || std::env::var_os("NEXTEST_RUN_ID").is_some()
    {
        return true;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let parent_dir = exe.parent()?;
            let parent = parent_dir.file_name()?.to_str()?;
            let stem = exe.file_stem()?.to_str()?;
            let in_deps = parent == "deps" && stem.contains('-');
            let has_hash_suffix = stem.rsplit_once('-').is_some_and(|(_, suffix)| {
                suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            });
            let in_cargo_build_out = parent == "out"
                && has_hash_suffix
                && parent_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    == Some("build");
            Some(in_deps || in_cargo_build_out)
        })
        .unwrap_or(false)
}

async fn verify_single_discovered_subscription(
    http: &reqwest::Client,
    item: &ClientSubscriptionSyncItem,
) -> LocalSubscriptionHealth {
    let now_ms = Utc::now().timestamp_millis();
    let offline_test = is_local_offline_test_mode();
    let acc = &item.account;

    match acc.kind {
        SubscriptionKind::GoogleVertex => {
            if let Some(ref adc) = item.vertex_adc {
                if adc.refresh_token.trim().is_empty() || adc.client_id.trim().is_empty() {
                    return LocalSubscriptionHealth::unavailable(
                        "missing_credentials",
                        "Google Vertex AI ADC 凭据不完整，请点击「重新登录」完成授权",
                    );
                }
                let custom_token_url = vertex_token_url_from_item(item);
                let is_loopback_token_url = custom_token_url
                    .as_deref()
                    .is_some_and(is_loopback_server_url);
                if offline_test && !is_loopback_token_url {
                    return LocalSubscriptionHealth::usable();
                }
                let mut mgr = VertexTokenManager::new(adc.clone());
                if let Some(url) = custom_token_url {
                    mgr = mgr.with_token_url(url);
                }
                match tokio::time::timeout(
                    Duration::from_secs(8),
                    mgr.get_or_refresh_token(http, now_ms),
                )
                .await
                {
                    Ok(Ok(_)) => LocalSubscriptionHealth::usable(),
                    Ok(Err(e)) => {
                        let raw = e.to_string();
                        let code = classify_provider_auth_error_code(&raw);
                        LocalSubscriptionHealth::unavailable(
                            code,
                            format_provider_unavailable_reason(&acc.id, &raw),
                        )
                    }
                    Err(_) => LocalSubscriptionHealth::unavailable(
                        "unreachable",
                        "Google Vertex AI OAuth 验证超时，请检查网络连接",
                    ),
                }
            } else if let Some(tok) = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let expired = acc.expires_at_ms.is_some_and(|exp| exp <= now_ms)
                    || extract_jwt_exp_ms(tok).is_some_and(|exp| exp <= now_ms);
                if expired {
                    LocalSubscriptionHealth::unavailable(
                        "token_expired",
                        "Google Vertex AI 访问令牌已过期，请点击「重新登录」",
                    )
                } else {
                    LocalSubscriptionHealth::usable()
                }
            } else {
                LocalSubscriptionHealth::unavailable(
                    "missing_credentials",
                    "缺少 Google Vertex AI 凭据，请点击「重新登录」",
                )
            }
        }
        SubscriptionKind::CodexChatGpt => {
            let access_tok = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(tok) = access_tok {
                let is_fresh = extract_jwt_exp_ms(tok).is_none_or(|exp| {
                    exp > now_ms.saturating_add(DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS)
                });
                if is_fresh && acc.expires_at_ms.is_none_or(|exp| exp > now_ms) {
                    return LocalSubscriptionHealth::usable();
                }
            }
            if let Some(ref oauth) = item.codex_oauth {
                if !oauth.refresh_token.trim().is_empty() {
                    let is_loopback_token_url = oauth
                        .token_url
                        .as_deref()
                        .is_some_and(is_loopback_server_url);
                    if offline_test && !is_loopback_token_url {
                        return LocalSubscriptionHealth::usable();
                    }
                    let mut mgr = CodexTokenManager::new(oauth.refresh_token.clone());
                    if let Some(ref cid) = oauth.client_id {
                        if !cid.trim().is_empty() {
                            mgr = mgr.with_client_id(cid.clone());
                        }
                    }
                    if let Some(ref url) = oauth.token_url {
                        if !url.trim().is_empty() {
                            mgr = mgr.with_token_url(url.clone());
                        }
                    }
                    if acc.source_path.ends_with("auth.json") {
                        mgr = mgr.with_persist_path(PathBuf::from(&acc.source_path));
                    }
                    return match tokio::time::timeout(
                        Duration::from_secs(8),
                        mgr.get_or_refresh_token(http, now_ms),
                    )
                    .await
                    {
                        Ok(Ok(_)) => LocalSubscriptionHealth::usable(),
                        Ok(Err(e)) => {
                            let raw = e.to_string();
                            let code = classify_provider_auth_error_code(&raw);
                            LocalSubscriptionHealth::unavailable(
                                code,
                                format_provider_unavailable_reason(&acc.id, &raw),
                            )
                        }
                        Err(_) => LocalSubscriptionHealth::unavailable(
                            "unreachable",
                            "Codex / ChatGPT OAuth 验证超时，请检查网络连接",
                        ),
                    };
                }
            }
            if access_tok.is_some() {
                LocalSubscriptionHealth::unavailable(
                    "token_expired",
                    "Codex / ChatGPT OAuth 令牌已过期，请点击「重新登录」",
                )
            } else {
                LocalSubscriptionHealth::unavailable(
                    "missing_credentials",
                    "缺少 Codex / ChatGPT 登录凭据，请点击「重新登录」",
                )
            }
        }
        SubscriptionKind::ClaudeCode => {
            if is_claude_cli_or_refreshable_account(item) {
                return LocalSubscriptionHealth::usable();
            }
            let tok = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(t) = tok else {
                return LocalSubscriptionHealth::unavailable(
                    "missing_credentials",
                    "未检测到 Claude 登录凭据，请点击「重新登录」",
                );
            };
            if acc.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
                return LocalSubscriptionHealth::unavailable(
                    "token_expired",
                    "Claude 登录凭据已过期，请点击「重新登录」",
                );
            }
            // Claude OAuth access tokens (`sk-ant-oat*`) are managed by Claude CLI / OAuth beta
            // headers; do not falsely reject them via plain `/v1/models` API-key probes.
            if t.starts_with("sk-ant-oat") {
                return LocalSubscriptionHealth::usable();
            }
            if !offline_test {
                if let Some(base_url) = acc
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let probe_url = format!("{}/models", base_url.trim_end_matches('/'));
                    let req = http
                        .get(&probe_url)
                        .header("anthropic-version", "2023-06-01")
                        .header("x-api-key", t);
                    if let Ok(Ok(resp)) =
                        tokio::time::timeout(Duration::from_secs(5), req.send()).await
                    {
                        let status = resp.status();
                        if status == reqwest::StatusCode::UNAUTHORIZED
                            || status == reqwest::StatusCode::FORBIDDEN
                        {
                            let msg = format!("HTTP {}", status.as_u16());
                            return LocalSubscriptionHealth::unavailable(
                                classify_provider_auth_error_code(&msg),
                                format_provider_unavailable_reason(&acc.id, &msg),
                            );
                        }
                    }
                }
            }
            LocalSubscriptionHealth::usable()
        }
        _ => {
            let tok = item
                .access_token
                .as_deref()
                .or(acc.access_token.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if tok.is_none() {
                return LocalSubscriptionHealth::unavailable(
                    "missing_credentials",
                    "未检测到有效凭据，请点击「重新登录」",
                );
            }
            if acc.expires_at_ms.is_some_and(|exp| exp <= now_ms)
                || tok
                    .and_then(extract_jwt_exp_ms)
                    .is_some_and(|exp| exp <= now_ms)
            {
                return LocalSubscriptionHealth::unavailable(
                    "token_expired",
                    "登录凭据已过期，请点击「重新登录」",
                );
            }
            if let Some(base_url) = acc
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let is_loopback = is_loopback_server_url(base_url);
                if is_loopback {
                    let probe_url = format!("{}/models", base_url.trim_end_matches('/'));
                    let mut req = http.get(&probe_url);
                    if let Some(t) = tok {
                        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {t}"));
                    }
                    return match tokio::time::timeout(Duration::from_millis(1500), req.send()).await
                    {
                        Ok(Ok(resp)) => {
                            let status = resp.status();
                            if status == reqwest::StatusCode::UNAUTHORIZED
                                || status == reqwest::StatusCode::FORBIDDEN
                            {
                                let msg = format!("HTTP {}", status.as_u16());
                                LocalSubscriptionHealth::unavailable(
                                    classify_provider_auth_error_code(&msg),
                                    format_provider_unavailable_reason(&acc.id, &msg),
                                )
                            } else {
                                LocalSubscriptionHealth::usable()
                            }
                        }
                        Ok(Err(_)) | Err(_) => LocalSubscriptionHealth::unavailable(
                            "unreachable",
                            "本地代理服务未运行或无法连接",
                        ),
                    };
                }
            }
            LocalSubscriptionHealth::usable()
        }
    }
}

/// Concurrently verifies whether each client-discovered local subscription is usable right now
/// (e.g., testing Google Vertex AI OAuth refresh token exchange to catch `invalid_grant` early).
pub async fn verify_discovered_subscriptions(
    items: &[ClientSubscriptionSyncItem],
) -> HashMap<String, LocalSubscriptionHealth> {
    if items.is_empty() {
        return HashMap::new();
    }
    fabushi_harness::gateway::invalidate_system_proxy_cache();
    let http =
        fabushi_harness::gateway::build_proxy_aware_http_client(Some(Duration::from_secs(6)), None);
    let mut join_set = tokio::task::JoinSet::new();
    for item in items.iter().cloned() {
        let http_cl = http.clone();
        join_set.spawn(async move {
            let id = item.account.id.clone();
            let status = verify_single_discovered_subscription(&http_cl, &item).await;
            (id, status)
        });
    }
    let mut out = HashMap::with_capacity(items.len());
    while let Some(res) = join_set.join_next().await {
        if let Ok((id, status)) = res {
            out.insert(id, status);
        }
    }
    out
}

/// Orders active locally discovered subscriptions by activation priority:
/// 1. Google Vertex AI ADC (`google_vertex:*` before `magpie_provider:*`)
/// 2. Codex / ChatGPT (`codex:*` or `magpie_codex:*`)
/// 3. Claude Code / Gemini Code Assist / others
pub fn pick_ordered_bootstrap_candidates(
    items: &[ClientSubscriptionSyncItem],
) -> Vec<ClientSubscriptionSyncItem> {
    let mut active: Vec<ClientSubscriptionSyncItem> =
        items.iter().filter(|i| i.account.active).cloned().collect();
    active.sort_by_key(|item| match item.account.kind {
        SubscriptionKind::GoogleVertex => {
            if item.account.id.starts_with("google_vertex:") {
                0
            } else {
                1
            }
        }
        SubscriptionKind::CodexChatGpt => {
            if item.account.id.starts_with("codex:") {
                2
            } else {
                3
            }
        }
        SubscriptionKind::ClaudeCode => 4,
        SubscriptionKind::GeminiCodeAssist => 5,
        SubscriptionKind::GitHubCopilot => 6,
        SubscriptionKind::Antigravity => 7,
        SubscriptionKind::GrokSuperGrok => 8,
        SubscriptionKind::FabushiCloud => 9,
        SubscriptionKind::OpenCodeGo => 10,
    });
    active
}

/// Obtains a fresh bearer token locally for the given subscription item, refreshing Google Vertex
/// ADC or Codex OAuth2 credentials when needed.
pub async fn resolve_fresh_bearer_token(
    http_client: &reqwest::Client,
    item: &ClientSubscriptionSyncItem,
) -> Result<String, String> {
    let now_ms = Utc::now().timestamp_millis();

    match item.account.kind {
        SubscriptionKind::GoogleVertex => {
            if let Some(ref adc) = item.vertex_adc {
                let mut mgr = VertexTokenManager::new(adc.clone());
                if let Some(url) = vertex_token_url_from_item(item) {
                    mgr = mgr.with_token_url(url);
                }
                return mgr
                    .get_or_refresh_token(http_client, now_ms)
                    .await
                    .map_err(|e| format!("Vertex ADC token refresh failed: {e}"));
            }
            item.access_token
                .clone()
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| "Missing Google Vertex ADC credentials".to_string())
        }
        SubscriptionKind::CodexChatGpt => {
            if let Some(ref tok) = item.access_token {
                let trimmed = tok.trim();
                if !trimmed.is_empty() {
                    let is_fresh = extract_jwt_exp_ms(trimmed).is_none_or(|exp| {
                        exp > now_ms.saturating_add(DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS)
                    });
                    if is_fresh {
                        return Ok(trimmed.to_string());
                    }
                }
            }
            if let Some(ref oauth) = item.codex_oauth {
                let mut mgr = CodexTokenManager::new(oauth.refresh_token.clone());
                if let Some(ref cid) = oauth.client_id {
                    if !cid.trim().is_empty() {
                        mgr = mgr.with_client_id(cid.clone());
                    }
                }
                if let Some(ref url) = oauth.token_url {
                    if !url.trim().is_empty() {
                        mgr = mgr.with_token_url(url.clone());
                    }
                }
                return mgr
                    .get_or_refresh_token(http_client, now_ms)
                    .await
                    .map_err(|e| format!("Codex OAuth token refresh failed: {e}"));
            }
            item.access_token
                .clone()
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| "Missing Codex OAuth access/refresh token".to_string())
        }
        _ => item
            .access_token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "Subscription '{}' has no usable access token",
                    item.account.id
                )
            }),
    }
}

/// Builds a `MagpieSaveProviderRequest` compatible with both v1.3.0 and newer servers.
pub fn build_legacy_save_provider_request(
    item: &ClientSubscriptionSyncItem,
    bearer_token: String,
    model_override: Option<&str>,
    activate: bool,
) -> MagpieSaveProviderRequest {
    let acc = &item.account;
    let (api_mode, fallback_base_url, fallback_model) = match acc.kind {
        SubscriptionKind::GoogleVertex => (
            "google_vertex",
            "https://aiplatform.googleapis.com/v1",
            "gemini-2.5-flash",
        ),
        SubscriptionKind::CodexChatGpt => (
            "codex_responses",
            "https://chatgpt.com/backend-api/codex",
            fabushi_harness::gateway::DEFAULT_CODEX_CHATGPT_MODEL,
        ),
        SubscriptionKind::ClaudeCode => (
            "anthropic_messages",
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-20250514",
        ),
        SubscriptionKind::GeminiCodeAssist => (
            "gemini_generate_content",
            "https://cloudcode-pa.googleapis.com/v1internal",
            "gemini-2.5-flash",
        ),
        _ => (
            "chat_completions",
            "https://api.openai.com/v1",
            "gpt-4o-mini",
        ),
    };

    let base_url = acc
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_base_url)
        .to_string();

    let default_model = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            acc.default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback_model)
        .to_string();

    let mut custom_headers = HashMap::new();
    for (k, v) in &item.raw_headers {
        let lower = k.to_ascii_lowercase();
        if !lower.starts_with("x-adc-") && !lower.starts_with("x-codex-") {
            custom_headers.insert(k.clone(), v.clone());
        }
    }
    if acc.kind == SubscriptionKind::GoogleVertex {
        if let Some(ref proj) = acc.account_id.clone().or_else(|| {
            item.vertex_adc
                .as_ref()
                .and_then(|a| a.quota_project_id.clone())
        }) {
            custom_headers
                .entry("x-goog-user-project".to_string())
                .or_insert_with(|| proj.clone());
        }
    } else if acc.kind == SubscriptionKind::CodexChatGpt {
        if let Some(ref acct) = acc.account_id {
            let has_acct = custom_headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("chatgpt-account-id"));
            if !has_acct {
                custom_headers.insert("chatgpt-account-id".to_string(), acct.clone());
            }
        }
    }

    MagpieSaveProviderRequest {
        preset_id: None,
        provider_id: Some(acc.id.clone()),
        name: Some(acc.label.clone()),
        region_id: item.region_id.clone(),
        api_key: Some(bearer_token),
        api_mode: Some(api_mode.to_string()),
        base_url: Some(base_url),
        default_model: Some(default_model),
        custom_headers,
        enabled: Some(true),
        no_key_required: Some(false),
        activate,
        allow_local_fallback: None,
    }
}

#[derive(Debug, Serialize)]
struct NativeSyncPayload<'a> {
    subscriptions: &'a [ClientSubscriptionSyncItem],
    auto_activate: bool,
}

#[derive(Debug, Deserialize)]
struct NativeSyncResponse {
    #[serde(default)]
    pub synced_count: usize,
    #[serde(default)]
    pub state: Option<MagpieStateDto>,
}

/// Outcome of syncing client-discovered local subscriptions to the backend server.
pub struct LocalSubscriptionSyncOutcome {
    pub state: Option<MagpieStateDto>,
    pub local_items: Vec<ClientSubscriptionSyncItem>,
    pub local_health: HashMap<String, LocalSubscriptionHealth>,
    pub used_legacy_fallback: bool,
    pub auto_activated_id: Option<String>,
    pub auto_activated_label: Option<String>,
    pub auto_activated_model: Option<String>,
    pub warning: Option<String>,
}

fn check_pinned_epoch(pinned: Option<(&TelegramClient, u64)>, token: &str) -> Result<(), String> {
    if let Some((client, epoch)) = pinned {
        client
            .ensure_pinned_session(epoch, token)
            .map_err(|e| format!("Session changed during subscription operation: {e}"))?;
    }
    Ok(())
}

/// Syncs client-discovered local subscriptions to the backend server with automatic fallback
/// for older v1.3.0 servers that do not expose `/api/v1/hermes/magpie/subscriptions/sync`.
pub async fn sync_local_subscriptions_to_server(
    client: &Arc<TelegramClient>,
    base_url: &str,
    token: &str,
    items: Vec<ClientSubscriptionSyncItem>,
    auto_activate: bool,
) -> LocalSubscriptionSyncOutcome {
    let items_fallback = items.clone();
    sync_local_subscriptions_to_server_inner(client, None, base_url, token, items, auto_activate)
        .await
        .unwrap_or_else(|e| LocalSubscriptionSyncOutcome {
            state: None,
            local_items: items_fallback,
            local_health: HashMap::new(),
            used_legacy_fallback: false,
            auto_activated_id: None,
            auto_activated_label: None,
            auto_activated_model: None,
            warning: Some(e),
        })
}

/// Session-epoch-pinned variant of [`sync_local_subscriptions_to_server`] enforcing
/// `ensure_pinned_session` before every HTTP request.
pub async fn sync_local_subscriptions_to_server_pinned(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    items: Vec<ClientSubscriptionSyncItem>,
    auto_activate: bool,
) -> Result<LocalSubscriptionSyncOutcome, String> {
    sync_local_subscriptions_to_server_inner(
        client,
        Some(expected_epoch),
        base_url,
        token,
        items,
        auto_activate,
    )
    .await
}

async fn sync_local_subscriptions_to_server_inner(
    client: &Arc<TelegramClient>,
    pinned_epoch: Option<u64>,
    base_url: &str,
    token: &str,
    items: Vec<ClientSubscriptionSyncItem>,
    auto_activate: bool,
) -> Result<LocalSubscriptionSyncOutcome, String> {
    let pinned = pinned_epoch.map(|e| (client.as_ref(), e));
    let target_is_remote = !is_loopback_server_url(base_url);
    let local_health = verify_discovered_subscriptions(&items).await;

    // Cloud credential sync is permanently disabled for remote servers:
    // Local native OAuth credentials stay strictly on this desktop machine (OpenBot model),
    // unusable/broken credentials are filtered out, and nothing is uploaded to the cloud.
    if target_is_remote {
        let usable_items: Vec<ClientSubscriptionSyncItem> = items
            .into_iter()
            .filter(|i| {
                i.account.active && local_health.get(&i.account.id).is_none_or(|h| h.usable)
            })
            .collect();
        check_pinned_epoch(pinned, token)?;
        let mut state = client.hermes.magpie_state(token).await.ok();
        let (act_id, act_label, act_model) = if auto_activate {
            usable_items
                .first()
                .map(|first| {
                    let model = first
                        .account
                        .default_model
                        .clone()
                        .or_else(|| first.available_models.first().cloned());
                    (
                        Some(first.account.id.clone()),
                        Some(first.account.label.clone()),
                        model,
                    )
                })
                .unwrap_or((None, None, None))
        } else {
            (None, None, None)
        };
        if let Some(ref pid) = act_id {
            let st = state.get_or_insert_with(MagpieStateDto::default);
            let has_usable_custom_active = !st.active_provider.trim().is_empty()
                && st.providers.iter().any(|p| {
                    !p.is_subscription && p.provider_id == st.active_provider && p.is_selectable()
                });
            if !has_usable_custom_active {
                st.active_provider = pid.clone();
                if let Some(ref m) = act_model {
                    st.active_model = m.clone();
                }
                st.needs_provider_selection = false;
            }
        }
        return Ok(LocalSubscriptionSyncOutcome {
            state,
            local_items: usable_items,
            local_health,
            used_legacy_fallback: false,
            auto_activated_id: act_id,
            auto_activated_label: act_label,
            auto_activated_model: act_model,
            warning: None,
        });
    }

    let mut local_health = local_health;
    if items.is_empty() {
        check_pinned_epoch(pinned, token)?;
        let state = client.hermes.magpie_state(token).await.ok();
        return Ok(LocalSubscriptionSyncOutcome {
            state,
            local_items: items,
            local_health,
            used_legacy_fallback: false,
            auto_activated_id: None,
            auto_activated_label: None,
            auto_activated_model: None,
            warning: None,
        });
    }

    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let sync_url = format!(
        "{}/api/v1/hermes/magpie/subscriptions/sync",
        base_url.trim_end_matches('/')
    );
    let payload = NativeSyncPayload {
        subscriptions: &items,
        auto_activate,
    };

    check_pinned_epoch(pinned, token)?;
    if let Ok(resp) = http
        .post(&sync_url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(parsed) = resp.json::<NativeSyncResponse>().await {
                let state = match parsed.state {
                    Some(st) => Some(st),
                    None => {
                        check_pinned_epoch(pinned, token)?;
                        client.hermes.magpie_state(token).await.ok()
                    }
                };
                if let Some(ref st) = state {
                    for s in &st.subscriptions {
                        if !s.is_selectable() {
                            local_health.insert(
                                s.id.clone(),
                                LocalSubscriptionHealth::unavailable(
                                    s.unavailable_code.clone().unwrap_or_default(),
                                    s.unavailable_reason.clone().unwrap_or_default(),
                                ),
                            );
                        } else if target_is_remote
                            && local_health.get(&s.id).is_some_and(|h| {
                                !h.usable && h.error_code.as_deref() == Some("unreachable")
                            })
                        {
                            local_health.insert(s.id.clone(), LocalSubscriptionHealth::usable());
                        }
                    }
                }
                let (act_id, act_label, act_model) = state
                    .as_ref()
                    .filter(|s| {
                        !s.needs_provider_selection
                            && !s.active_provider.is_empty()
                            && s.active_provider != "local_hermes"
                            && local_health
                                .get(&s.active_provider)
                                .is_none_or(|h| h.usable)
                    })
                    .map(|s| {
                        let lbl = items
                            .iter()
                            .find(|i| i.account.id == s.active_provider)
                            .map(|i| i.account.label.clone());
                        (
                            Some(s.active_provider.clone()),
                            lbl,
                            Some(s.active_model.clone()),
                        )
                    })
                    .unwrap_or((None, None, None));
                let _ = parsed.synced_count;
                return Ok(LocalSubscriptionSyncOutcome {
                    state,
                    local_items: items,
                    local_health,
                    used_legacy_fallback: false,
                    auto_activated_id: act_id,
                    auto_activated_label: act_label,
                    auto_activated_model: act_model,
                    warning: None,
                });
            }
        }
    }

    // Legacy v1.3.0 server fallback: inspect current state and, if no real provider is active yet,
    // refresh the best local subscription's OAuth token locally and push via `/magpie/providers`.
    check_pinned_epoch(pinned, token)?;
    let current_state = client.hermes.magpie_state(token).await.ok();
    let needs_bootstrap = current_state.as_ref().is_none_or(|st| {
        st.needs_provider_selection
            || st.active_provider.trim().is_empty()
            || st.active_provider == "local_hermes"
    });

    if auto_activate && needs_bootstrap {
        let candidates = pick_ordered_bootstrap_candidates(&items);
        let mut last_err: Option<String> = None;
        for cand in candidates {
            if let Some(h) = local_health.get(&cand.account.id).filter(|h| !h.usable) {
                last_err = Some(format!(
                    "{}: {}",
                    cand.account.label,
                    h.reason.as_deref().unwrap_or("凭据不可用")
                ));
                continue;
            }
            check_pinned_epoch(pinned, token)?;
            match resolve_fresh_bearer_token(&http, &cand).await {
                Ok(bearer) => {
                    check_pinned_epoch(pinned, token)?;
                    let req = build_legacy_save_provider_request(&cand, bearer, None, true);
                    let chosen_model = req.default_model.clone();
                    match client.hermes.magpie_save_provider(token, &req).await {
                        Ok(saved) => {
                            return Ok(LocalSubscriptionSyncOutcome {
                                state: Some(saved.state),
                                local_items: items,
                                local_health,
                                used_legacy_fallback: true,
                                auto_activated_id: Some(cand.account.id.clone()),
                                auto_activated_label: Some(cand.account.label.clone()),
                                auto_activated_model: chosen_model,
                                warning: None,
                            });
                        }
                        Err(e) => {
                            last_err = Some(format!("save provider '{}': {e}", cand.account.id));
                        }
                    }
                }
                Err(e) => {
                    let code = classify_provider_auth_error_code(&e);
                    let formatted = format_provider_unavailable_reason(&cand.account.id, &e);
                    local_health.insert(
                        cand.account.id.clone(),
                        LocalSubscriptionHealth::unavailable(code, formatted),
                    );
                    last_err = Some(format!("{}: {e}", cand.account.label));
                }
            }
        }
        return Ok(LocalSubscriptionSyncOutcome {
            state: current_state,
            local_items: items,
            local_health,
            used_legacy_fallback: true,
            auto_activated_id: None,
            auto_activated_label: None,
            auto_activated_model: None,
            warning: last_err,
        });
    }

    Ok(LocalSubscriptionSyncOutcome {
        state: current_state,
        local_items: items,
        local_health,
        used_legacy_fallback: true,
        auto_activated_id: None,
        auto_activated_label: None,
        auto_activated_model: None,
        warning: None,
    })
}

fn url_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Outcome of activating a subscription card (native or legacy fallback).
pub struct SubscriptionActivationOutcome {
    pub active_provider_id: String,
    pub active_model: String,
    pub state: Option<MagpieStateDto>,
    pub used_legacy_fallback: bool,
}

/// Activates a subscription by ID, trying the native `/subscriptions/{id}/activate` endpoint first
/// and seamlessly falling back to local OAuth token refresh + `/magpie/providers` upsert when
/// talking to a legacy v1.3.0 server that doesn't store client-discovered subscriptions.
pub async fn activate_subscription_with_local_fallback(
    client: &Arc<TelegramClient>,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model: Option<&str>,
    local_items: &[ClientSubscriptionSyncItem],
) -> Result<SubscriptionActivationOutcome, String> {
    activate_subscription_with_local_fallback_inner(
        client,
        None,
        base_url,
        token,
        sub_id,
        model,
        local_items,
        false,
    )
    .await
}

/// Session-epoch-pinned variant of [`activate_subscription_with_local_fallback`].
pub async fn activate_subscription_with_local_fallback_pinned(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model: Option<&str>,
    local_items: &[ClientSubscriptionSyncItem],
) -> Result<SubscriptionActivationOutcome, String> {
    activate_subscription_with_local_fallback_pinned_with_policy(
        client,
        expected_epoch,
        base_url,
        token,
        sub_id,
        model,
        local_items,
        false,
    )
    .await
}

/// Policy-aware variant of [`activate_subscription_with_local_fallback_pinned`] that forwards
/// `X-Fabushi-Allow-Cloud-OAuth-Sync: 1` ONLY when the user explicitly enabled cloud OAuth sync.
#[allow(clippy::too_many_arguments)]
pub async fn activate_subscription_with_local_fallback_pinned_with_policy(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model: Option<&str>,
    local_items: &[ClientSubscriptionSyncItem],
    allow_cloud_oauth_sync: bool,
) -> Result<SubscriptionActivationOutcome, String> {
    activate_subscription_with_local_fallback_inner(
        client,
        Some(expected_epoch),
        base_url,
        token,
        sub_id,
        model,
        local_items,
        allow_cloud_oauth_sync,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn activate_subscription_with_local_fallback_inner(
    client: &Arc<TelegramClient>,
    pinned_epoch: Option<u64>,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model: Option<&str>,
    local_items: &[ClientSubscriptionSyncItem],
    allow_cloud_oauth_sync: bool,
) -> Result<SubscriptionActivationOutcome, String> {
    let pinned = pinned_epoch.map(|e| (client.as_ref(), e));
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );

    // When connected to a remote server and cloud OAuth sync is not explicitly enabled, never
    // upload local OAuth credentials to the cloud: verify and activate strictly locally.
    if !is_loopback_server_url(base_url) && !allow_cloud_oauth_sync {
        if let Some(matched) = local_items
            .iter()
            .find(|i| i.account.id == sub_id)
            .cloned()
            .or_else(|| {
                discover_all_local_subscriptions_in_home()
                    .into_iter()
                    .find(|i| i.account.id == sub_id)
            })
        {
            check_pinned_epoch(pinned, token)?;
            let health = verify_single_discovered_subscription(&http, &matched).await;
            if !health.usable {
                return Err(health
                    .reason
                    .unwrap_or_else(|| "本地凭据校验失败，请重新登录".to_string()));
            }
            let chosen_model = model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| matched.account.default_model.clone())
                .or_else(|| matched.available_models.first().cloned())
                .unwrap_or_default();
            let mut state = client
                .hermes
                .magpie_state(token)
                .await
                .ok()
                .unwrap_or_default();
            state.active_provider = matched.account.id.clone();
            state.active_model = chosen_model.clone();
            state.needs_provider_selection = false;
            return Ok(SubscriptionActivationOutcome {
                active_provider_id: matched.account.id,
                active_model: chosen_model,
                state: Some(state),
                used_legacy_fallback: false,
            });
        }
    }

    let act_url = format!(
        "{}/api/v1/hermes/magpie/subscriptions/{}/activate",
        base_url.trim_end_matches('/'),
        url_encode_segment(sub_id)
    );
    let payload = SubscriptionActivateRequest {
        model: model.map(str::to_string),
    };

    check_pinned_epoch(pinned, token)?;
    if let Ok(resp) = http
        .post(&act_url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
    {
        let status = resp.status();
        if status.is_success() {
            if let Ok(parsed) = resp.json::<SubscriptionActivateResponse>().await {
                check_pinned_epoch(pinned, token)?;
                let state = client.hermes.magpie_state(token).await.ok();
                return Ok(SubscriptionActivationOutcome {
                    active_provider_id: parsed.active_provider_id,
                    active_model: parsed.active_model,
                    state,
                    used_legacy_fallback: false,
                });
            }
        } else if status != reqwest::StatusCode::NOT_FOUND
            && status != reqwest::StatusCode::METHOD_NOT_ALLOWED
        {
            // Explicit server rejection (e.g. 400 `provider_unavailable` after OAuth verification):
            // NEVER bypass with legacy fallback.
            let body = resp.text().await.unwrap_or_default();
            let parsed_msg = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error"))
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                });
            let err_msg = parsed_msg
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Server rejected activation ({status})"));
            return Err(err_msg);
        }
    }

    // Legacy fallback: find the local item (or rescan), refresh OAuth token locally, and save provider
    check_pinned_epoch(pinned, token)?;
    let matched = local_items
        .iter()
        .find(|i| i.account.id == sub_id)
        .cloned()
        .or_else(|| {
            discover_local_subscriptions_for_server(base_url)
                .into_iter()
                .find(|i| i.account.id == sub_id)
        })
        .ok_or_else(|| format!("Subscription '{sub_id}' not found on server or local machine"))?;

    if is_remote_personal_oauth_upload_blocked(base_url, &matched, allow_cloud_oauth_sync) {
        return Err(
            "本机个人 OAuth 凭证默认仅限本机使用，已拒绝上传至远程云端（可在「设置 → AI 供应商」显式开启云端同步）".to_string(),
        );
    }

    check_pinned_epoch(pinned, token)?;
    let bearer = resolve_fresh_bearer_token(&http, &matched).await?;
    check_pinned_epoch(pinned, token)?;
    let req = build_legacy_save_provider_request(&matched, bearer, model, true);
    let chosen_model = req.default_model.clone().unwrap_or_default();
    let saved = client
        .hermes
        .magpie_save_provider_with_cloud_oauth_opt_in(token, &req, allow_cloud_oauth_sync)
        .await
        .map_err(|e| format!("Failed to sync & activate provider '{sub_id}': {e}"))?;

    Ok(SubscriptionActivationOutcome {
        active_provider_id: matched.account.id,
        active_model: if saved.state.active_model.is_empty() {
            chosen_model
        } else {
            saved.state.active_model.clone()
        },
        state: Some(saved.state),
        used_legacy_fallback: true,
    })
}

/// Returns `true` when uploading `item` to `base_url` must be blocked because `base_url` is a
/// non-loopback remote server, `allow_cloud_oauth_sync` is `false`, and `item` is a local-only
/// personal OAuth subscription (e.g. ChatGPT / Codex OAuth or non-cross-device OAuth).
pub fn is_remote_personal_oauth_upload_blocked(
    base_url: &str,
    item: &ClientSubscriptionSyncItem,
    allow_cloud_oauth_sync: bool,
) -> bool {
    if is_loopback_server_url(base_url) || allow_cloud_oauth_sync {
        return false;
    }
    item.account.kind == SubscriptionKind::CodexChatGpt
        || item.codex_oauth.is_some()
        || !is_cross_device_syncable_subscription(item)
}

/// Returns the local disk cache path for the compact `models.dev` live catalog.
pub fn local_models_dev_cache_path() -> Option<PathBuf> {
    resolve_local_home_dir().map(|h| {
        h.join(".config")
            .join("gpui_telegram")
            .join("models_dev_catalog_cache.json")
    })
}

/// Fetches the live `models.dev` catalog: prefers the fast server-cached endpoint
/// `GET /api/v1/hermes/magpie/models/catalog` (~15 KB) and falls back to direct download + local
/// disk cache when connected to a legacy server or offline.
pub async fn fetch_live_models_catalog(
    base_url: &str,
    token: &str,
    force_refresh: bool,
) -> Result<CompactModelsCatalog, String> {
    fetch_live_models_catalog_inner(None, base_url, token, force_refresh).await
}

/// Session-epoch-pinned variant of [`fetch_live_models_catalog`].
pub async fn fetch_live_models_catalog_pinned(
    client: &TelegramClient,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    force_refresh: bool,
) -> Result<CompactModelsCatalog, String> {
    fetch_live_models_catalog_inner(
        Some((client, expected_epoch)),
        base_url,
        token,
        force_refresh,
    )
    .await
}

async fn fetch_live_models_catalog_inner(
    pinned: Option<(&TelegramClient, u64)>,
    base_url: &str,
    token: &str,
    force_refresh: bool,
) -> Result<CompactModelsCatalog, String> {
    check_pinned_epoch(pinned, token)?;
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let cache_path = local_models_dev_cache_path();

    // 1. Try fast server-side catalog proxy (~15 KB, <100ms on cloud VM)
    let server_url = format!(
        "{}/api/v1/hermes/magpie/models/catalog{}",
        base_url.trim_end_matches('/'),
        if force_refresh { "?refresh=true" } else { "" }
    );
    if let Ok(Ok(resp)) = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        http.get(&server_url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .send(),
    )
    .await
    {
        if resp.status().is_success() {
            if let Ok(catalog) = resp.json::<CompactModelsCatalog>().await {
                if !catalog.providers.is_empty() {
                    if let Some(ref p) = cache_path {
                        if let Some(parent) = p.parent() {
                            if let Err(err) = std::fs::create_dir_all(parent) {
                                eprintln!(
                                    "[FabushiDesktop][WARN][local_subscription_bridge] failed to create models.dev cache dir path={} error={err}",
                                    parent.display()
                                );
                            }
                        }
                        if let Ok(raw) = serde_json::to_string(&catalog) {
                            let tmp = p.with_extension(format!(
                                "json.{}.tmp",
                                std::process::id()
                            ));
                            if let Err(err) = std::fs::write(&tmp, &raw)
                                .and_then(|_| std::fs::rename(&tmp, p))
                            {
                                let _ = std::fs::remove_file(&tmp);
                                eprintln!(
                                    "[FabushiDesktop][WARN][local_subscription_bridge] failed to atomically update models.dev cache path={} error={err}",
                                    p.display()
                                );
                            }
                        }
                    }
                    return Ok(catalog);
                }
            }
        }
    }

    // 2. Fallback: direct models.dev fetch with local 6h disk cache
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Err("models.dev catalog fallback skipped in GPUI_OFFLINE_TEST".to_string());
    }
    check_pinned_epoch(pinned, token)?;
    fetch_models_dev_catalog(&http, cache_path.as_deref(), force_refresh).await
}

/// Enriches discovered subscription items with live models from `CompactModelsCatalog`
/// (`models.dev`), placing live catalog models ahead of any fallback entries.
pub fn enrich_items_with_live_catalog(
    items: &mut [ClientSubscriptionSyncItem],
    catalog: &CompactModelsCatalog,
) {
    for item in items.iter_mut() {
        let live_models = catalog.models_for_subscription(item.account.kind);
        if !live_models.is_empty() {
            // Keep any real local CLI cache models (e.g. ~/.codex/models_cache.json) + live models.dev
            let merged = merge_discovered_models(&[&live_models, &item.available_models]);
            item.available_models = merged;
        }
    }
}

pub struct LiveModelsFetchOutcome {
    pub models: Vec<String>,
    pub source_label_zh: String,
    pub source_label_en: String,
}

/// Fetches the latest live model list for a single discovered subscription card by querying:
/// 1. The upstream provider's real `/models` API (Vertex AI / Codex / Gemini / Anthropic / OpenAI)
/// 2. The live `models.dev` catalog (via server proxy or direct cached fetch)
pub async fn fetch_models_for_subscription_live(
    base_url: &str,
    token: &str,
    item: &ClientSubscriptionSyncItem,
) -> Result<LiveModelsFetchOutcome, String> {
    fetch_models_for_subscription_live_inner(None, base_url, token, item).await
}

/// Session-epoch-pinned variant of [`fetch_models_for_subscription_live`].
pub async fn fetch_models_for_subscription_live_pinned(
    client: &TelegramClient,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    item: &ClientSubscriptionSyncItem,
) -> Result<LiveModelsFetchOutcome, String> {
    fetch_models_for_subscription_live_inner(Some((client, expected_epoch)), base_url, token, item)
        .await
}

async fn fetch_models_for_subscription_live_inner(
    pinned: Option<(&TelegramClient, u64)>,
    base_url: &str,
    token: &str,
    item: &ClientSubscriptionSyncItem,
) -> Result<LiveModelsFetchOutcome, String> {
    check_pinned_epoch(pinned, token)?;
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let bearer_opt = resolve_fresh_bearer_token(&http, item).await.ok();

    check_pinned_epoch(pinned, token)?;
    let upstream_models = fetch_live_upstream_models(
        &http,
        item.account.kind,
        item.account.base_url.as_deref(),
        bearer_opt.as_deref(),
        &item.raw_headers,
        item.account.account_id.as_deref(),
        item.region_id.as_deref(),
    )
    .await
    .unwrap_or_default();

    let catalog_models = fetch_live_models_catalog_inner(pinned, base_url, token, true)
        .await
        .map(|cat| cat.models_for_subscription(item.account.kind))
        .unwrap_or_default();

    check_pinned_epoch(pinned, token)?;
    let merged =
        merge_discovered_models(&[&upstream_models, &catalog_models, &item.available_models]);
    if merged.is_empty() {
        return Err("未能从上游接口或 models.dev 获取到可用模型".to_string());
    }

    let (source_label_zh, source_label_en) =
        match (!upstream_models.is_empty(), !catalog_models.is_empty()) {
            (true, true) => (
                "上游供应商接口 + models.dev".to_string(),
                "Upstream API + models.dev".to_string(),
            ),
            (true, false) => ("上游供应商接口".to_string(), "Upstream API".to_string()),
            (false, true) => (
                "models.dev 实时目录".to_string(),
                "models.dev live catalog".to_string(),
            ),
            (false, false) => ("本机缓存".to_string(), "local cache".to_string()),
        };

    Ok(LiveModelsFetchOutcome {
        models: merged,
        source_label_zh,
        source_label_en,
    })
}

/// Refreshes the bearer token for an active legacy-synced subscription and updates it silently on
/// the server (`activate: false`) so long desktop sessions never expire.
pub async fn refresh_legacy_provider_token_once(
    client: &Arc<TelegramClient>,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model_override: Option<&str>,
) -> Result<(), String> {
    refresh_legacy_provider_token_once_inner(
        client,
        None,
        base_url,
        token,
        sub_id,
        model_override,
        false,
    )
    .await
}

/// Session-epoch-pinned variant of [`refresh_legacy_provider_token_once`].
pub async fn refresh_legacy_provider_token_once_pinned(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model_override: Option<&str>,
) -> Result<(), String> {
    refresh_legacy_provider_token_once_pinned_with_policy(
        client,
        expected_epoch,
        base_url,
        token,
        sub_id,
        model_override,
        false,
    )
    .await
}

/// Policy-aware variant of [`refresh_legacy_provider_token_once_pinned`] that blocks uploading
/// local Codex / ChatGPT OAuth tokens to remote servers unless `allow_cloud_oauth_sync == true`.
pub async fn refresh_legacy_provider_token_once_pinned_with_policy(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model_override: Option<&str>,
    allow_cloud_oauth_sync: bool,
) -> Result<(), String> {
    refresh_legacy_provider_token_once_inner(
        client,
        Some(expected_epoch),
        base_url,
        token,
        sub_id,
        model_override,
        allow_cloud_oauth_sync,
    )
    .await
}

async fn refresh_legacy_provider_token_once_inner(
    client: &Arc<TelegramClient>,
    pinned_epoch: Option<u64>,
    base_url: &str,
    token: &str,
    sub_id: &str,
    model_override: Option<&str>,
    allow_cloud_oauth_sync: bool,
) -> Result<(), String> {
    let pinned = pinned_epoch.map(|e| (client.as_ref(), e));
    check_pinned_epoch(pinned, token)?;
    let items = discover_local_subscriptions_for_server(base_url);
    check_pinned_epoch(pinned, token)?;
    let matched = items
        .into_iter()
        .find(|i| i.account.id == sub_id)
        .ok_or_else(|| format!("Local subscription '{sub_id}' no longer present"))?;
    if is_remote_personal_oauth_upload_blocked(base_url, &matched, allow_cloud_oauth_sync) {
        return Err(format!(
            "Refused uploading local personal OAuth subscription '{sub_id}' to remote server while allow_cloud_oauth_sync is disabled"
        ));
    }
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let bearer = resolve_fresh_bearer_token(&http, &matched).await?;
    check_pinned_epoch(pinned, token)?;
    let req = build_legacy_save_provider_request(&matched, bearer, model_override, false);
    client
        .hermes
        .magpie_save_provider_with_cloud_oauth_opt_in(token, &req, allow_cloud_oauth_sync)
        .await
        .map(|_| ())
        .map_err(|e| format!("Legacy token keep-alive update failed: {e}"))
}

/// Computes a deterministic SHA-256 fingerprint over discovered local AI subscription items.
pub fn discovered_subscriptions_fingerprint(items: &[ClientSubscriptionSyncItem]) -> String {
    let bytes = serde_json::to_vec(items).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    format!("{digest:x}")
}

/// Builds a client-side E2EE `AiOauthVaultBundle` containing cross-device-safe AI subscriptions
/// and a sanitized `ProviderRouterState` (stripping loopback proxies and rotating/ephemeral OAuth).
pub fn build_ai_oauth_vault_bundle(
    items: &[ClientSubscriptionSyncItem],
    router: Option<&ProviderRouter>,
) -> Result<AiOauthVaultBundle, String> {
    let syncable_items: Vec<&ClientSubscriptionSyncItem> = items
        .iter()
        .filter(|i| is_cross_device_syncable_subscription(i))
        .collect();
    let subscriptions_json = serde_json::to_value(&syncable_items)
        .map_err(|e| format!("Failed serializing discovered subscriptions: {e}"))?;
    let providers_json = match router {
        Some(r) => {
            let clean = sanitize_router_state_for_cross_device(&r.snapshot());
            serde_json::to_value(clean)
                .map_err(|e| format!("Failed serializing provider router snapshot: {e}"))?
        }
        None => serde_json::Value::Null,
    };
    Ok(AiOauthVaultBundle {
        providers_json,
        subscriptions_json,
        updated_at_ms: Utc::now().timestamp_millis(),
    })
}

/// Returns `true` when `router` has a usable non-placeholder AI provider or active subscription.
pub fn is_provider_router_usable(router: &ProviderRouter) -> bool {
    if router.needs_provider_selection() {
        return false;
    }
    let (active_id, active_model, active_mode) = router.active_info();
    let active_ok = active_mode != ApiMode::LocalHermes
        && active_id != "local_hermes"
        && !active_model.eq_ignore_ascii_case("hermes-local-v1")
        && router.provider_availability(&active_id).usable;
    active_ok || router.has_configured_provider() || router.has_active_subscription()
}

/// Outcome of a one-click refresh & re-activate attempt for a provider or subscription.
pub struct ProviderRefreshOutcome {
    pub provider_id: String,
    pub usable: bool,
    pub activated: bool,
    pub active_model: Option<String>,
    pub unavailable_code: Option<String>,
    pub unavailable_reason: Option<String>,
    pub state: Option<MagpieStateDto>,
    pub local_items: Vec<ClientSubscriptionSyncItem>,
    pub local_health: HashMap<String, LocalSubscriptionHealth>,
    pub used_legacy_fallback: bool,
}

/// Discovers canonical OpenBot-native local AI credentials under `$HOME` and `<accounts_root>`.
/// Strictly ignores third-party `~/.config/magpie` multi-login dumps and `~/.config/gcloud` ADC
/// so only real, verified local CLI/OAuth accounts appear (1:1 with OpenBot).
pub fn discover_all_local_subscriptions_in_home() -> Vec<ClientSubscriptionSyncItem> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Vec::new();
    }
    let Some(home) = resolve_local_home_dir() else {
        return Vec::new();
    };
    let codex_override = std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let accounts_dir = openbot_provider_accounts_dir();
    let mut items = discover_openbot_native_local_accounts_in_home(
        &home,
        codex_override.as_deref(),
        accounts_dir.as_deref(),
    );

    // 1:1 OpenBot fallback: if Keychain / `.credentials.json` / `settings.json` did not yield
    // a Claude Code sign-in, probe `<claude_bin> auth status --json` when the Claude CLI is
    // present (managed copy, OpenBot copy, or system PATH).
    let has_claude = items
        .iter()
        .any(|i| i.account.kind == SubscriptionKind::ClaudeCode);
    if !has_claude && !cfg!(test) {
        let data_dir = openbot_runtime_data_dir_default().unwrap_or_else(|| home.join(".openbot"));
        if let Some(claude_bin) =
            fabushi_harness::runtime_downloads::find_provider_cli_executable(&data_dir, "claude")
        {
            if let Some(acc) =
                fabushi_harness::gateway::probe_claude_cli_auth_status(&claude_bin, None)
            {
                let raw_headers = acc.headers.clone();
                let available_models =
                    default_models_for_subscription_kind(SubscriptionKind::ClaudeCode)
                        .iter()
                        .map(|m| (*m).to_string())
                        .collect();
                items.push(ClientSubscriptionSyncItem {
                    access_token: acc.access_token.clone(),
                    account: acc,
                    raw_headers,
                    vertex_adc: None,
                    codex_oauth: None,
                    region_id: None,
                    available_models,
                });
            }
        }
    }

    items
}

fn apply_unavailable_override_to_magpie_state(
    state: &mut Option<MagpieStateDto>,
    target_id: &str,
    code: Option<&str>,
    reason: Option<&str>,
) {
    let Some(st) = state.as_mut() else {
        return;
    };
    let clean_code = code
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    for s in &mut st.subscriptions {
        if s.id == target_id {
            s.usable = false;
            s.active = false;
            if clean_code.is_some() {
                s.unavailable_code = clean_code.clone();
            }
            if clean_reason.is_some() {
                s.unavailable_reason = clean_reason.clone();
            }
        }
    }
    for p in &mut st.providers {
        if p.provider_id == target_id {
            p.usable = false;
            p.is_active = false;
            if clean_code.is_some() {
                p.unavailable_code = clean_code.clone();
            }
            if clean_reason.is_some() {
                p.unavailable_reason = clean_reason.clone();
            }
        }
    }
}

/// Force-refreshes local & server credentials for `target_id` (optionally matching by `kind_hint`
/// when a user re-logged into a different account email for the same subscription family),
/// verifies availability live, and atomically activates it when usable.
pub async fn refresh_and_activate_provider_or_subscription_pinned(
    client: &Arc<TelegramClient>,
    expected_epoch: u64,
    base_url: &str,
    token: &str,
    target_id: &str,
    kind_hint: Option<SubscriptionKind>,
    model_override: Option<&str>,
) -> Result<ProviderRefreshOutcome, String> {
    fabushi_harness::gateway::invalidate_system_proxy_cache();
    client
        .ensure_pinned_session(expected_epoch, token)
        .map_err(|e| format!("Session changed before provider refresh: {e}"))?;

    let scan_base = base_url.to_string();
    let mut local_items =
        tokio::task::spawn_blocking(move || discover_local_subscriptions_for_server(&scan_base))
            .await
            .unwrap_or_default();

    if let Ok(cat) =
        fetch_live_models_catalog_pinned(client, expected_epoch, base_url, token, false).await
    {
        enrich_items_with_live_catalog(&mut local_items, &cat);
    }

    let mut local_health = verify_discovered_subscriptions(&local_items).await;

    // Resolve whether `target_id` (or `kind_hint`) maps to a freshly discovered local subscription.
    let matched_local = local_items
        .iter()
        .find(|i| {
            i.account.id == target_id
                || (i.account.kind == SubscriptionKind::GoogleVertex
                    && target_id == "magpie_provider:google-vertex")
        })
        .or_else(|| {
            kind_hint.and_then(|kind| {
                local_items
                    .iter()
                    .find(|i| {
                        i.account.kind == kind
                            && local_health.get(&i.account.id).is_none_or(|h| h.usable)
                    })
                    .or_else(|| local_items.iter().find(|i| i.account.kind == kind))
            })
        })
        .cloned();

    if let Some(local_item) = matched_local {
        let resolved_id = local_item.account.id.clone();
        if let Some(h) = local_health
            .get(&resolved_id)
            .filter(|h| !h.usable)
            .cloned()
        {
            let mut sync_outcome = sync_local_subscriptions_to_server_pinned(
                client,
                expected_epoch,
                base_url,
                token,
                local_items,
                false,
            )
            .await?;
            apply_unavailable_override_to_magpie_state(
                &mut sync_outcome.state,
                &resolved_id,
                h.error_code.as_deref(),
                h.reason.as_deref(),
            );
            sync_outcome
                .local_health
                .insert(resolved_id.clone(), h.clone());
            return Ok(ProviderRefreshOutcome {
                provider_id: resolved_id,
                usable: false,
                activated: false,
                active_model: None,
                unavailable_code: h.error_code,
                unavailable_reason: h.reason,
                state: sync_outcome.state,
                local_items: sync_outcome.local_items,
                local_health: sync_outcome.local_health,
                used_legacy_fallback: sync_outcome.used_legacy_fallback,
            });
        }

        let sync_outcome = sync_local_subscriptions_to_server_pinned(
            client,
            expected_epoch,
            base_url,
            token,
            local_items,
            false,
        )
        .await?;
        let act_res = activate_subscription_with_local_fallback_pinned(
            client,
            expected_epoch,
            base_url,
            token,
            &resolved_id,
            model_override,
            &sync_outcome.local_items,
        )
        .await;
        return match act_res {
            Ok(act) => {
                let mut health = sync_outcome.local_health;
                health.insert(resolved_id.clone(), LocalSubscriptionHealth::usable());
                Ok(ProviderRefreshOutcome {
                    provider_id: act.active_provider_id,
                    usable: true,
                    activated: true,
                    active_model: Some(act.active_model),
                    unavailable_code: None,
                    unavailable_reason: None,
                    state: act.state.or(sync_outcome.state),
                    local_items: sync_outcome.local_items,
                    local_health: health,
                    used_legacy_fallback: act.used_legacy_fallback,
                })
            }
            Err(err) => {
                let code = classify_provider_auth_error_code(&err);
                let mut health = sync_outcome.local_health;
                health.insert(
                    resolved_id.clone(),
                    LocalSubscriptionHealth::unavailable(code, err.clone()),
                );
                let mut refreshed_state = client
                    .hermes_magpie_state_with_token(token, expected_epoch)
                    .await
                    .ok()
                    .or(sync_outcome.state);
                apply_unavailable_override_to_magpie_state(
                    &mut refreshed_state,
                    &resolved_id,
                    Some(code),
                    Some(&err),
                );
                Ok(ProviderRefreshOutcome {
                    provider_id: resolved_id,
                    usable: false,
                    activated: false,
                    active_model: None,
                    unavailable_code: Some(code.to_string()),
                    unavailable_reason: Some(err),
                    state: refreshed_state,
                    local_items: sync_outcome.local_items,
                    local_health: health,
                    used_legacy_fallback: sync_outcome.used_legacy_fallback,
                })
            }
        };
    }

    // Server-side API-key / custom / local / server-managed subscription refresh endpoint.
    let refresh_req = MagpieRefreshProviderRequest {
        activate: true,
        model: model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    match client
        .hermes_magpie_refresh_provider_with_token(
            token,
            expected_epoch,
            target_id,
            Some(&refresh_req),
        )
        .await
    {
        Ok(resp) => {
            if resp.usable {
                local_health.insert(resp.provider_id.clone(), LocalSubscriptionHealth::usable());
            } else {
                local_health.insert(
                    resp.provider_id.clone(),
                    LocalSubscriptionHealth::unavailable(
                        resp.unavailable_code.clone().unwrap_or_default(),
                        resp.unavailable_reason.clone().unwrap_or_default(),
                    ),
                );
            }
            Ok(ProviderRefreshOutcome {
                provider_id: resp.provider_id,
                usable: resp.usable,
                activated: resp.activated,
                active_model: (!resp.active_model.trim().is_empty()).then_some(resp.active_model),
                unavailable_code: resp.unavailable_code,
                unavailable_reason: resp.unavailable_reason,
                state: Some(resp.state),
                local_items,
                local_health,
                used_legacy_fallback: false,
            })
        }
        Err(err) => {
            // Legacy server fallback when `/providers/{id}/refresh` returns 404/405:
            // probe first, and only activate when probe succeeds.
            let err_str = err.to_string();
            if err_str.contains("404") || err_str.contains("405") {
                let probe_req = MagpieProbeRequest {
                    model: model_override.map(str::to_string),
                    prompt: Some("Reply with OK".to_string()),
                };
                let probe = client
                    .hermes_magpie_probe_provider_with_token(
                        token,
                        expected_epoch,
                        target_id,
                        Some(&probe_req),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if probe.ok {
                    let save_req = MagpieSaveProviderRequest {
                        provider_id: Some(target_id.to_string()),
                        default_model: model_override.map(str::to_string),
                        enabled: Some(true),
                        activate: true,
                        ..Default::default()
                    };
                    let saved = client
                        .hermes_magpie_save_provider_with_token(token, expected_epoch, &save_req)
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(ProviderRefreshOutcome {
                        provider_id: target_id.to_string(),
                        usable: true,
                        activated: true,
                        active_model: Some(saved.state.active_model.clone()),
                        unavailable_code: None,
                        unavailable_reason: None,
                        state: Some(saved.state),
                        local_items,
                        local_health,
                        used_legacy_fallback: true,
                    });
                }
                let reason = probe
                    .error
                    .unwrap_or_else(|| "连通性检测失败，服务商当前不可用".to_string());
                let code = classify_provider_auth_error_code(&reason);
                let state = client
                    .hermes_magpie_state_with_token(token, expected_epoch)
                    .await
                    .ok();
                return Ok(ProviderRefreshOutcome {
                    provider_id: target_id.to_string(),
                    usable: false,
                    activated: false,
                    active_model: None,
                    unavailable_code: Some(code.to_string()),
                    unavailable_reason: Some(reason),
                    state,
                    local_items,
                    local_health,
                    used_legacy_fallback: true,
                });
            }
            Err(err_str)
        }
    }
}

/// Applies locally verified subscription availability onto the in-process `FabushiBotHost`
/// so dead/revoked local credentials (e.g. Google Vertex AI `invalid_grant`) are immediately
/// marked unavailable and demoted from `active_provider_id` in local Fabushi execution too.
pub fn apply_local_subscription_health_to_fabushi_for_user(
    host: &FabushiBotHost,
    health: &HashMap<String, LocalSubscriptionHealth>,
    user_id: Option<&str>,
) {
    if health.is_empty() {
        return;
    }
    let core = host.core_engine();
    let router = if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
        core.providers_for_user(uid)
    } else {
        core.providers().clone()
    };
    let mut changed = false;
    for (id, status) in health {
        if status.usable {
            router.mark_provider_usable(id);
            changed = true;
        } else {
            let code = status
                .error_code
                .as_deref()
                .filter(|c| !c.trim().is_empty())
                .unwrap_or("local_verify_failed");
            let msg = status
                .reason
                .clone()
                .unwrap_or_else(|| "凭据验证失败，当前不可用".to_string());
            router.mark_provider_unavailable(id, code, msg);
            changed = true;
        }
    }
    if router.reconcile_active_provider() || changed {
        if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
            core.persist_user_providers_state(uid);
        }
        host.sync_all_providers();
    }
}

fn canonical_family_for_router_provider(
    provider_id: &str,
    api_mode: ApiMode,
) -> Option<&'static str> {
    let trimmed = provider_id.trim();
    let stripped = trimmed
        .strip_prefix("magpie_provider:")
        .or_else(|| trimmed.strip_prefix("magpie:"))
        .unwrap_or(trimmed);
    if let Some(canon) =
        crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(
            stripped,
        )
    {
        return Some(canon);
    }
    match api_mode {
        ApiMode::CodexResponses => Some("codex"),
        ApiMode::AnthropicMessages => Some("claude"),
        ApiMode::GoogleVertex | ApiMode::GeminiGenerateContent => Some("antigravity"),
        ApiMode::LocalHermes => Some("hermes"),
        _ => None,
    }
}

/// Synchronizes the user's desktop provider preferences (disabled provider families, explicitly
/// activated subscription/provider + model, and default OpenBot provider family) into the
/// in-process `FabushiBotHost` so local bot runs always route to the user's selected provider
/// (e.g. ChatGPT / Codex) instead of getting stuck on a stale or disabled provider (e.g. Google Vertex).
pub fn apply_preferred_provider_to_fabushi_for_user(
    host: &FabushiBotHost,
    user_id: Option<&str>,
    preferred_provider_id: Option<&str>,
    preferred_model: Option<&str>,
    default_provider_family: Option<&str>,
    disabled_families: &std::collections::BTreeSet<String>,
) -> bool {
    let core = host.core_engine();
    let normalized_uid = user_id.map(str::trim).filter(|s| !s.is_empty());
    let router = if let Some(uid) = normalized_uid {
        core.providers_for_user(uid)
    } else {
        core.providers().clone()
    };

    let mut disabled_canon: HashSet<String> = HashSet::new();
    for raw in disabled_families {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        disabled_canon.insert(lower.clone());
        let stripped = lower
            .strip_prefix("magpie_provider:")
            .or_else(|| lower.strip_prefix("magpie:"))
            .unwrap_or(lower.as_str());
        if let Some(c) =
            crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(
                stripped,
            )
        {
            disabled_canon.insert(c.to_string());
        }
    }

    let is_provider_disabled = |pid: &str, mode: ApiMode| -> bool {
        let lower = pid.trim().to_ascii_lowercase();
        if disabled_canon.contains(&lower) {
            return true;
        }
        canonical_family_for_router_provider(pid, mode).is_some_and(|c| disabled_canon.contains(c))
    };

    let mut changed = false;

    // 1. Apply enabled/disabled toggles across all non-local_hermes providers.
    for p in router.list_providers() {
        if p.id == "local_hermes" || p.api_mode == ApiMode::LocalHermes {
            continue;
        }
        let should_disable = is_provider_disabled(&p.id, p.api_mode);
        if should_disable && p.enabled {
            if router.set_provider_enabled(&p.id, false) {
                changed = true;
            }
        } else if !should_disable && !p.enabled && p.is_subscription {
            if router.set_provider_enabled(&p.id, true) {
                changed = true;
            }
        }
    }

    let (cur_active_id, cur_active_model, cur_active_mode) = router.active_info();
    let pref_pid = preferred_provider_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pref_model = preferred_model.map(str::trim).filter(|s| !s.is_empty());

    // 2. Activate the explicitly selected provider/subscription & model when available and enabled.
    let mut activated_preferred = false;
    if let Some(target_pid) = pref_pid {
        let target_cfg = router
            .list_providers()
            .into_iter()
            .find(|p| p.id == target_pid);
        let disabled = target_cfg
            .as_ref()
            .is_some_and(|p| is_provider_disabled(&p.id, p.api_mode));
        if !disabled {
            let needs_switch =
                cur_active_id != target_pid || pref_model.is_some_and(|m| cur_active_model != m);
            if needs_switch {
                if router
                    .activate_subscription_atomic(target_pid, pref_model)
                    .is_ok()
                {
                    activated_preferred = true;
                    changed = true;
                } else if router.set_active(target_pid, pref_model).is_ok() {
                    activated_preferred = true;
                    changed = true;
                }
            } else if target_cfg.is_some() && router.provider_availability(target_pid).usable {
                activated_preferred = true;
            }
        }
    }

    // 3. Otherwise align active provider with the user's configured default provider family (e.g. "codex").
    if !activated_preferred {
        if let Some(raw_fam) = default_provider_family
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("custom"))
        {
            let target_canon =
                crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(
                    raw_fam,
                )
                .unwrap_or(raw_fam);
            if !disabled_canon.contains(target_canon) {
                let active_matches_family = cur_active_id != "local_hermes"
                    && router.provider_availability(&cur_active_id).usable
                    && canonical_family_for_router_provider(&cur_active_id, cur_active_mode)
                        == Some(target_canon);
                if !active_matches_family {
                    let mut candidates: Vec<_> = router
                        .list_providers()
                        .into_iter()
                        .filter(|p| {
                            p.id != "local_hermes"
                                && p.api_mode != ApiMode::LocalHermes
                                && !is_provider_disabled(&p.id, p.api_mode)
                                && canonical_family_for_router_provider(&p.id, p.api_mode)
                                    == Some(target_canon)
                                && router.provider_availability(&p.id).usable
                        })
                        .collect();
                    candidates.sort_by(|a, b| a.id.cmp(&b.id));
                    if let Some(cand) = candidates.into_iter().next() {
                        let model_for_cand = pref_model.filter(|m| {
                            let ml = m.to_ascii_lowercase();
                            match target_canon {
                                "codex" => {
                                    ml.starts_with("gpt-")
                                        || ml.starts_with("o1")
                                        || ml.starts_with("o3")
                                        || ml.starts_with("o4")
                                        || ml.contains("codex")
                                }
                                "claude" => ml.contains("claude"),
                                "antigravity" => ml.contains("gemini"),
                                "grok" => ml.contains("grok"),
                                _ => true,
                            }
                        });
                        if router
                            .activate_subscription_atomic(&cand.id, model_for_cand)
                            .is_ok()
                            || router.set_active(&cand.id, model_for_cand).is_ok()
                        {
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    if changed {
        if let Some(uid) = normalized_uid {
            core.persist_user_providers_state(uid);
        }
        host.sync_all_providers();
    }
    changed
}

/// Hydrates locally discovered AI OAuth / ADC subscriptions directly into the desktop's
/// in-process `FabushiBotHost` for `user_id` (or global base router when `user_id` is `None`).
pub fn hydrate_local_subscriptions_into_fabushi_for_user(
    host: &FabushiBotHost,
    items: &[ClientSubscriptionSyncItem],
    user_id: Option<&str>,
) -> usize {
    if items.is_empty() {
        return 0;
    }
    let count = items.len();
    let core = host.core_engine();
    if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
        core.providers_for_user(uid)
            .ingest_client_subscriptions(items.to_vec(), true);
        core.persist_user_providers_state(uid);
    } else {
        core.providers()
            .ingest_client_subscriptions(items.to_vec(), true);
    }
    host.sync_all_providers();
    count
}

/// Hydrates locally discovered AI OAuth / ADC subscriptions directly into the desktop's
/// in-process `FabushiBotHost` (`core_engine` + all provisioned bot instances).
pub fn hydrate_local_subscriptions_into_fabushi(
    host: &FabushiBotHost,
    items: &[ClientSubscriptionSyncItem],
) -> usize {
    hydrate_local_subscriptions_into_fabushi_for_user(host, items, None)
}

/// Hydrates a decrypted `AiOauthVaultBundle` into the desktop's in-process `FabushiBotHost`
/// for `user_id` (or global base router when `user_id` is `None`), stripping any legacy
/// loopback proxies or rotating/ephemeral OAuth entries pulled from older vault snapshots.
pub fn hydrate_ai_oauth_vault_bundle_into_fabushi_for_user(
    host: &FabushiBotHost,
    bundle: &AiOauthVaultBundle,
    user_id: Option<&str>,
) -> Result<usize, String> {
    let mut count = 0usize;
    let core = host.core_engine();
    let normalized_uid = user_id.map(str::trim).filter(|s| !s.is_empty());
    if !bundle.providers_json.is_null() {
        if let Ok(raw_router_state) =
            serde_json::from_value::<ProviderRouterState>(bundle.providers_json.clone())
        {
            let router_state = sanitize_router_state_for_cross_device(&raw_router_state);
            let usable_provider_count = router_state
                .providers
                .values()
                .filter(|p| {
                    p.enabled
                        && p.id != "local_hermes"
                        && p.api_mode != ApiMode::LocalHermes
                        && (!p.credentials.is_empty() || p.no_key_required)
                })
                .count();
            let usable_sub_count = router_state
                .subscriptions
                .iter()
                .filter(|s| {
                    s.active
                        && router_state.providers.get(&s.id).is_none_or(|p| p.enabled)
                        && (s
                            .access_token
                            .as_deref()
                            .is_some_and(|t| !t.trim().is_empty())
                            || router_state.synced_vertex_adcs.contains_key(&s.id)
                            || router_state.providers.get(&s.id).is_some_and(|p| {
                                p.enabled && (!p.credentials.is_empty() || p.no_key_required)
                            }))
                })
                .count();
            let has_non_placeholder = usable_provider_count > 0 || usable_sub_count > 0;
            if has_non_placeholder {
                if let Some(uid) = normalized_uid {
                    core.providers_for_user(uid).sync_from_state(&router_state);
                    core.persist_user_providers_state(uid);
                } else {
                    core.providers().sync_from_state(&router_state);
                }
                count = count.max(usable_provider_count.max(usable_sub_count).max(1));
            }
        }
    }
    if let Ok(raw_items) =
        serde_json::from_value::<Vec<ClientSubscriptionSyncItem>>(bundle.subscriptions_json.clone())
    {
        let items: Vec<ClientSubscriptionSyncItem> = raw_items
            .into_iter()
            .filter(is_cross_device_syncable_subscription)
            .collect();
        if !items.is_empty() {
            let sub_count =
                hydrate_local_subscriptions_into_fabushi_for_user(host, &items, normalized_uid);
            return Ok(count.max(sub_count));
        }
    }
    host.sync_all_providers();
    Ok(count)
}

/// Hydrates a decrypted `AiOauthVaultBundle` into the desktop's in-process `FabushiBotHost`.
pub fn hydrate_ai_oauth_vault_bundle_into_fabushi(
    host: &FabushiBotHost,
    bundle: &AiOauthVaultBundle,
) -> Result<usize, String> {
    hydrate_ai_oauth_vault_bundle_into_fabushi_for_user(host, bundle, None)
}

/// Returns `true` when `host` has a usable non-placeholder AI provider configured locally for `user_id`.
pub fn has_usable_local_fabushi_provider_for_user(
    host: &FabushiBotHost,
    user_id: Option<&str>,
) -> bool {
    let router = host.core_engine().resolve_providers(user_id);
    is_provider_router_usable(&router)
}

/// Returns `true` when `host` has a usable non-placeholder AI provider configured locally.
pub fn has_usable_local_fabushi_provider(host: &FabushiBotHost) -> bool {
    has_usable_local_fabushi_provider_for_user(host, None)
}

#[cfg(test)]
mod isolated_slot_permission_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn ensure_owner_only_credential_dir_enforces_0700_and_rejects_symlinks_fail_closed() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().expect("tempdir");
        let slot_dir = dir.path().join("codex").join("slot-a");
        ensure_owner_only_credential_dir(&slot_dir, "test slot", "codex").expect("create 0700 dir");
        let mode = std::fs::symlink_metadata(&slot_dir)
            .expect("stat slot_dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "isolated credential dir must be strictly 0700");

        // Tightens an overly permissive pre-existing directory to 0700.
        let loose_dir = dir.path().join("loose");
        std::fs::create_dir_all(&loose_dir).expect("create loose dir");
        std::fs::set_permissions(&loose_dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 0755");
        ensure_owner_only_credential_dir(&loose_dir, "loose slot", "codex").expect("tighten to 0700");
        let tightened = std::fs::symlink_metadata(&loose_dir)
            .expect("stat loose_dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(tightened, 0o700);

        // Must fail closed on a symlink pointing elsewhere.
        let target = dir.path().join("real-target");
        std::fs::create_dir_all(&target).expect("create target");
        let link = dir.path().join("symlink-slot");
        symlink(&target, &link).expect("create symlink");
        let err = ensure_owner_only_credential_dir(&link, "symlink slot", "codex")
            .expect_err("symlink credential directory must be rejected fail-closed");
        assert!(err.contains("符号链接") || err.contains("安全拒绝"));

        // Must fail closed when a regular file occupies the slot path.
        let file_path = dir.path().join("not-a-dir");
        std::fs::write(&file_path, b"x").expect("write file");
        assert!(
            ensure_owner_only_credential_dir(&file_path, "file slot", "codex").is_err(),
            "non-directory path must fail closed"
        );
    }

    #[test]
    fn remote_personal_oauth_upload_guard_blocks_codex_unless_opted_in_or_loopback() {
        let codex_item = ClientSubscriptionSyncItem {
            account: fabushi_harness::gateway::SubscriptionAccount {
                id: "codex:user@example.com".to_string(),
                kind: SubscriptionKind::CodexChatGpt,
                label: "Codex (user@example.com)".to_string(),
                email: Some("user@example.com".to_string()),
                account_id: Some("acct_123".to_string()),
                plan: Some("plus".to_string()),
                active: true,
                base_url: Some("https://chatgpt.com/backend-api/codex".to_string()),
                protocol: fabushi_harness::gateway::ProtocolKind::CodexResponses,
                default_model: Some("gpt-5.4".to_string()),
                source_path: "/Users/test/.codex/auth.json".to_string(),
                expires_at_ms: None,
                access_token: Some("eyJ.fake.jwt".to_string()),
                headers: std::collections::BTreeMap::new(),
            },
            access_token: Some("eyJ.fake.jwt".to_string()),
            raw_headers: std::collections::BTreeMap::new(),
            vertex_adc: None,
            codex_oauth: None,
            region_id: None,
            available_models: vec!["gpt-5.4".to_string()],
        };

        assert!(is_remote_personal_oauth_upload_blocked(
            "https://connect.ombhrum.com",
            &codex_item,
            false
        ));
        assert!(!is_remote_personal_oauth_upload_blocked(
            "https://connect.ombhrum.com",
            &codex_item,
            true
        ));
        assert!(!is_remote_personal_oauth_upload_blocked(
            "http://127.0.0.1:8080",
            &codex_item,
            false
        ));
    }
}
