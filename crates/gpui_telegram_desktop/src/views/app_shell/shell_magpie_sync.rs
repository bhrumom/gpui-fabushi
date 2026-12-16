//! Synchronization and action dispatch between `AppShell`, `SettingsAiProvidersSections`,
//! `GlobalTasksWorkspace`, and the Magpie backend routes (`/api/v1/hermes/magpie/*`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use fabushi_harness::gateway::SubscriptionKind;
use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::providers::{ProviderConfig, classify_provider_auth_error_code};
use gpui_telegram_client::net::hermes_client::{
    MagpieGroupsRequest, MagpieProbeRequest, MagpieProviderDto, MagpieSaveProviderRequest,
    MagpieStateDto,
};
use gpui_telegram_proto::billing::BillingPlanId;

use crate::i18n::tr_str;
use crate::views::app_shell::local_subscription_bridge::{
    ActiveProviderReauth, LocalSubscriptionHealth,
    activate_subscription_with_local_fallback_pinned_with_policy, allocate_isolated_account_slot,
    apply_local_subscription_health_to_fabushi_for_user,
    apply_preferred_provider_to_fabushi_for_user, discover_all_local_subscriptions_in_home,
    discover_local_subscriptions_for_server, enrich_items_with_live_catalog,
    fetch_live_models_catalog_pinned, fetch_models_for_subscription_live_pinned,
    hydrate_local_subscriptions_into_fabushi_for_user, is_provider_router_usable,
    isolated_slot_dir_for_account_id, refresh_and_activate_provider_or_subscription_pinned,
    refresh_legacy_provider_token_once_pinned_with_policy, remove_isolated_account_slot,
    resolve_local_home_dir, sync_local_subscriptions_to_server_pinned,
    verify_discovered_subscriptions,
};
use crate::views::app_shell::provider_reauth::{
    ReauthError, cli_relogin_command_for_kind, fabushi_cloud_inference_base_url,
    fabushi_desktop_client_header, infer_subscription_kind, open_external_url_in_system_browser,
    run_interactive_subscription_reauth_in_dir,
};
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::drawer::InspectorAiModelCatalog;
use crate::views::settings::sections::SettingsAiProvidersEvent;
use crate::views::settings::sections::settings_ai_providers::SubscriptionAccountDto;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::AppShell;

/// Cached per-account Fabushi Cloud billing summary and hosted model catalog snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FabushiHostedSessionSnapshot {
    pub plan_tier: Option<BillingPlanId>,
    pub credit_balance_micros: i64,
    pub extra_usage_enabled: bool,
    pub hosted_gateway_ready: Option<bool>,
    pub hosted_models_count: u32,
    pub free_daily_used: u32,
    pub free_daily_limit: u32,
    pub model_ids: Vec<String>,
    pub model_tiers: BTreeMap<String, String>,
}

impl FabushiHostedSessionSnapshot {
    pub fn plan_badge_label(&self) -> Option<String> {
        let tier = self.plan_tier?;
        let name = match tier {
            BillingPlanId::Free => "Free",
            BillingPlanId::Go => "Go",
            BillingPlanId::GoPlus => "Go Plus",
            BillingPlanId::GoTeam => "Go Teams",
            BillingPlanId::Credits => "Credits",
        };
        let bal = crate::views::settings::sections::settings_billing::format_usd_micros(
            self.credit_balance_micros,
        );
        Some(format!("Fabushi {name} · {bal}"))
    }
}

fn fabushi_hosted_cache() -> &'static Mutex<HashMap<String, FabushiHostedSessionSnapshot>> {
    static CACHE: OnceLock<Mutex<HashMap<String, FabushiHostedSessionSnapshot>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fabushi_cache_key(base_url: &str, user_id: Option<u64>) -> String {
    format!(
        "{}::{}",
        base_url.trim().trim_end_matches('/'),
        user_id.unwrap_or(0)
    )
}

pub(crate) fn read_cached_fabushi_hosted_snapshot(
    base_url: &str,
    user_id: Option<u64>,
) -> Option<FabushiHostedSessionSnapshot> {
    let key = fabushi_cache_key(base_url, user_id);
    fabushi_hosted_cache()
        .lock()
        .ok()
        .and_then(|map| map.get(&key).cloned())
}

pub(crate) fn update_cached_fabushi_hosted_snapshot(
    base_url: &str,
    user_id: Option<u64>,
    updater: impl FnOnce(&mut FabushiHostedSessionSnapshot),
) -> FabushiHostedSessionSnapshot {
    let key = fabushi_cache_key(base_url, user_id);
    let mut guard = fabushi_hosted_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(key).or_default();
    updater(entry);
    entry.clone()
}

/// Returns `(default_model, ordered_models)` for first-party Fabushi Cloud derived directly from
/// the authoritative `fabushi_subscription::catalog::model_catalog()` (offline fallback).
pub fn default_fabushi_cloud_models(plan_tier: Option<BillingPlanId>) -> (String, Vec<String>) {
    let curated_priority = [
        "deepseek-v3.2",
        "qwen3-coder-plus",
        "claude-sonnet-4.5",
        "gpt-5",
        "gemini-2.5-pro",
        "fabushi-free-coder",
    ];
    let catalog = fabushi_subscription::catalog::model_catalog();
    let mut models = Vec::new();
    let mut seen = BTreeSet::new();
    for id in curated_priority {
        if catalog.iter().any(|m| m.model_id.eq_ignore_ascii_case(id))
            && seen.insert(id.to_ascii_lowercase())
        {
            models.push(id.to_string());
        }
    }
    for entry in catalog {
        if entry.model_id == "text-embedding-3-large" || entry.model_id == "system-one-decision" {
            continue;
        }
        if seen.insert(entry.model_id.to_ascii_lowercase()) {
            models.push(entry.model_id);
        }
    }
    let default_model = if plan_tier.is_some_and(|p| p.is_go_plan()) {
        "deepseek-v3.2".to_string()
    } else {
        "fabushi-free-coder".to_string()
    };
    (default_model, models)
}

/// Builds the zero-config first-party `"fabushi"` [`ProviderConfig`] pointing directly at
/// `{server_base_url}/api/v1/inference/openai/v1` with `Authorization: Bearer <session_token>`
/// and `x-fabushi-client: desktop/<version>`.
pub fn build_first_party_fabushi_provider_config(
    server_base_url: &str,
    session_token: &str,
    default_model: &str,
    fallback_models: &[String],
) -> ProviderConfig {
    let base_url = fabushi_cloud_inference_base_url(server_base_url, false);
    let model = if default_model.trim().is_empty() {
        "fabushi-free-coder"
    } else {
        default_model.trim()
    };
    let mut cfg = ProviderConfig::openai_compatible(
        "fabushi",
        "Fabushi Cloud / Go",
        base_url,
        model,
        session_token.trim(),
    );
    cfg.preset_id = Some("fabushi".to_string());
    cfg.is_subscription = true;
    cfg.fallback_models = fallback_models
        .iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case(model))
        .collect();
    cfg.headers
        .insert("x-fabushi-client".to_string(), fabushi_desktop_client_header());
    cfg
}

/// Registers (and optionally activates) the first-party `"fabushi"` provider directly inside the
/// local [`FabushiBotHost`] provider router so signed-in users work zero-setup out of the box.
#[allow(clippy::too_many_arguments)]
pub fn inject_first_party_fabushi_provider_into_host(
    host: &FabushiBotHost,
    user_id: Option<&str>,
    server_base_url: &str,
    session_token: &str,
    default_model: &str,
    fallback_models: &[String],
    force_activate: bool,
) -> bool {
    let token = session_token.trim();
    if token.is_empty() {
        return false;
    }
    let cfg = build_first_party_fabushi_provider_config(
        server_base_url,
        token,
        default_model,
        fallback_models,
    );
    let chosen_model = cfg.default_model.clone();
    let core = host.core_engine();
    let normalized_uid = user_id.map(str::trim).filter(|s| !s.is_empty());
    let router = match normalized_uid {
        Some(uid) => core.providers_for_user(uid),
        None => core.providers().clone(),
    };
    let already_usable = is_provider_router_usable(&router);
    router.register_provider(cfg);
    if force_activate || !already_usable {
        let _ = router.set_active("fabushi", Some(&chosen_model));
    }
    if let Some(uid) = normalized_uid {
        core.persist_user_providers_state(uid);
    }
    host.sync_all_providers();
    true
}

/// Synchronizes the server's `hosted_gateway_ready` signal into the local `ProviderRouter` so an
/// unconfigured Fabushi Cloud gateway is marked unavailable and excluded from `fallback_chain`.
pub fn sync_first_party_fabushi_router_readiness(
    router: &gpui_telegram_agent::hermes::providers::ProviderRouter,
    hosted_gateway_ready: Option<bool>,
) {
    match hosted_gateway_ready {
        Some(false) => {
            router.mark_provider_unavailable(
                "fabushi",
                "provider_not_configured",
                "服务端尚未配置托管推理上游 API Key，请联系管理员配置或使用自有服务商",
            );
            router.reconcile_active_provider();
        }
        Some(true) => {
            router.mark_provider_usable("fabushi");
        }
        None => {}
    }
}

/// Builds a canonical `"fabushi"` [`MagpieProviderDto`] reflecting live hosted model availability
/// and honest `hosted_gateway_ready` status.
pub fn build_first_party_fabushi_magpie_provider(
    server_base_url: &str,
    snap: Option<&FabushiHostedSessionSnapshot>,
    is_active: bool,
    lang: &str,
) -> MagpieProviderDto {
    let plan_tier = snap.and_then(|s| s.plan_tier);
    let (fallback_default, fallback_models) = default_fabushi_cloud_models(plan_tier);
    let models = snap
        .filter(|s| !s.model_ids.is_empty())
        .map(|s| s.model_ids.clone())
        .unwrap_or(fallback_models);
    let default_model = if models
        .iter()
        .any(|m| m.eq_ignore_ascii_case(&fallback_default))
    {
        fallback_default
    } else {
        models
            .first()
            .cloned()
            .unwrap_or_else(|| "fabushi-free-coder".to_string())
    };
    let gateway_unconfigured = snap.and_then(|s| s.hosted_gateway_ready) == Some(false);
    let usable = !gateway_unconfigured;
    let unavailable_code = (!usable).then(|| "provider_not_configured".to_string());
    let unavailable_reason = (!usable).then(|| {
        tr_str(
            lang,
            "服务端尚未配置托管推理上游 API Key，请联系管理员配置或使用自有服务商",
            "Hosted upstream API keys are not configured on this server yet",
        )
        .to_string()
    });
    MagpieProviderDto {
        provider_id: "fabushi".to_string(),
        name: "Fabushi Cloud / Go".to_string(),
        api_mode: "chat_completions".to_string(),
        base_url: Some(fabushi_cloud_inference_base_url(server_base_url, false)),
        default_model,
        models,
        enabled: true,
        has_api_key: true,
        masked_key: None,
        is_active: usable && is_active,
        preset_id: Some("fabushi".to_string()),
        region_id: None,
        is_subscription: true,
        no_key_required: false,
        routing_strategy: None,
        headers: HashMap::new(),
        usable,
        unavailable_code,
        unavailable_reason,
    }
}

/// Ensures the first-party `"fabushi"` provider is present and up-to-date in `state.providers`
/// for signed-in desktop sessions (unless explicitly disabled by the user).
pub fn ensure_first_party_fabushi_in_magpie_state(
    state: &mut MagpieStateDto,
    server_base_url: &str,
    snap: Option<&FabushiHostedSessionSnapshot>,
    disabled_providers: &BTreeSet<String>,
    lang: &str,
) {
    if disabled_providers.contains("fabushi") {
        state.providers.retain(|p| p.provider_id != "fabushi");
        return;
    }
    let is_active = state.active_provider.eq_ignore_ascii_case("fabushi");
    let dto = build_first_party_fabushi_magpie_provider(server_base_url, snap, is_active, lang);
    if let Some(existing) = state
        .providers
        .iter_mut()
        .find(|p| p.provider_id == "fabushi")
    {
        *existing = dto;
    } else {
        state.providers.insert(0, dto);
    }
}

fn is_cloud_synced_subscription_provider_id(pid: &str) -> bool {
    let lower = pid.trim().to_ascii_lowercase();
    lower.starts_with("codex:")
        || lower.starts_with("codex_acct:")
        || lower.starts_with("magpie_codex:")
        || lower.starts_with("claude_code:")
        || lower.starts_with("claude:")
        || lower.starts_with("claude_acct:")
        || lower.starts_with("google_vertex:")
        || lower.starts_with("gemini:")
        || lower.starts_with("gemini_acct:")
        || lower.starts_with("magpie_gemini:")
        || lower.starts_with("antigravity:")
        || lower.starts_with("antigravity_acct:")
        || lower.starts_with("github_copilot:")
        || lower.starts_with("grok:")
        || lower.starts_with("grok_acct:")
        || lower.starts_with("magpie_provider:google-vertex")
        || lower.starts_with("magpie_provider:codex")
        || lower.starts_with("magpie_provider:gemini")
}

/// Returns `true` when `pid` is a canonical server-bridged provider synced from
/// `/api/v1/integrations/*` (`sync_active_integration_to_magpie`), distinct from legacy
/// multi-machine cloud-scraped subscriptions (`codex:*`, `google_vertex:*`, `magpie_provider:*`).
fn is_canonical_integration_provider_id(pid: &str) -> bool {
    let lower = pid.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "fabushi"
            | "openai"
            | "chatgpt"
            | "anthropic"
            | "claude-agent"
            | "github-copilot"
            | "google-ai-plan"
            | "google-vertex"
            | "xai"
            | "opencode"
            | "opencode-go"
            | "openrouter"
            | "gitlab"
            | "azure"
            | "amazon-bedrock"
            | "poe"
            | "digitalocean"
            | "snowflake-cortex"
            | "ollama"
            | "lmstudio"
            | "vllm"
    ) || lower.starts_with("wellknown_")
}

fn is_personal_chatgpt_oauth_provider_id(pid: &str) -> bool {
    let lower = pid.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "chatgpt" | "openai")
}

/// Strips legacy cloud-synced OAuth subscriptions from `MagpieStateDto` so stale credentials from
/// other machines never leak into desktop state, while preserving user-configured Custom API-key
/// endpoints and canonical accounts explicitly linked through `/api/v1/integrations/*`.
///
/// When `allow_cloud_oauth_sync` is `false` (default), personal ChatGPT/OpenAI OAuth subscription
/// entries (`chatgpt`/`openai` with `is_subscription == true`) are NOT exempted and are stripped.
pub(crate) fn sanitize_remote_magpie_state(
    base_url: &str,
    state: MagpieStateDto,
) -> MagpieStateDto {
    sanitize_remote_magpie_state_with_policy(base_url, state, false)
}

pub(crate) fn sanitize_remote_magpie_state_with_policy(
    _base_url: &str,
    mut state: MagpieStateDto,
    allow_cloud_oauth_sync: bool,
) -> MagpieStateDto {
    state.subscriptions.clear();
    state.providers.retain(|p| {
        if is_cloud_synced_subscription_provider_id(&p.provider_id) {
            return false;
        }
        if !p.is_subscription {
            return true;
        }
        if !allow_cloud_oauth_sync && is_personal_chatgpt_oauth_provider_id(&p.provider_id) {
            return false;
        }
        is_canonical_integration_provider_id(&p.provider_id)
    });
    let active_pid = state.active_provider.trim().to_string();
    let active_stripped = !active_pid.is_empty()
        && active_pid != "local_hermes"
        && (is_cloud_synced_subscription_provider_id(&active_pid)
            || !state.providers.iter().any(|p| p.provider_id == active_pid));
    if active_stripped {
        state.active_provider.clear();
        state.active_model.clear();
    }
    state
}

fn model_belongs_to_subscription(sub: &SubscriptionAccountDto, model: &str) -> bool {
    let trimmed = model.trim();
    if trimmed.is_empty() || InspectorAiModelCatalog::is_placeholder_model(trimmed) {
        return false;
    }
    if trimmed.starts_with("group/") {
        return true;
    }
    sub.models.is_empty() || sub.models.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
}

fn default_model_for_subscription(sub: &SubscriptionAccountDto) -> String {
    sub.models
        .iter()
        .find(|m| !InspectorAiModelCatalog::is_placeholder_model(m))
        .map(|m| m.trim().to_string())
        .unwrap_or_default()
}

/// Reconciles sanitized remote `MagpieStateDto` (which retains custom API-key providers and
/// explicitly linked `/api/v1/integrations/*` accounts) against verified local desktop OAuth
/// subscriptions (`local_dtos`) and persisted local active provider/model preferences so desktop
/// views NEVER inherit stale cloud models from another machine.
pub(crate) fn reconcile_magpie_state_with_local_providers(
    state: &mut MagpieStateDto,
    local_dtos: &[SubscriptionAccountDto],
    preferred_local_provider: Option<&str>,
    preferred_local_model: Option<&str>,
    default_provider_key: &str,
) {
    let usable_locals: Vec<&SubscriptionAccountDto> =
        local_dtos.iter().filter(|s| s.is_selectable()).collect();
    let usable_customs: Vec<&gpui_telegram_client::net::hermes_client::MagpieProviderDto> = state
        .providers
        .iter()
        .filter(|p| {
            p.provider_id != "local_hermes"
                && p.is_selectable()
                && !is_cloud_synced_subscription_provider_id(&p.provider_id)
                && (!p.is_subscription || is_canonical_integration_provider_id(&p.provider_id))
        })
        .collect();

    let active_pid = state.active_provider.trim().to_string();
    let active_is_usable_custom =
        !active_pid.is_empty() && usable_customs.iter().any(|p| p.provider_id == active_pid);

    // 1. Honor explicit verified local subscription activation (e.g. user activated ChatGPT locally
    //    while connected to a remote server that doesn't store local OAuth credentials).
    if let Some(pref_pid) = preferred_local_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(sub) = usable_locals.iter().copied().find(|s| s.id == pref_pid) {
            state.active_provider = sub.id.clone();
            let chosen_model = preferred_local_model
                .filter(|m| model_belongs_to_subscription(sub, m))
                .map(|m| m.trim().to_string())
                .or_else(|| {
                    model_belongs_to_subscription(sub, &state.active_model)
                        .then(|| state.active_model.trim().to_string())
                })
                .unwrap_or_else(|| default_model_for_subscription(sub));
            state.active_model = chosen_model;
            state.needs_provider_selection = false;
            return;
        }
    }

    // 2. If a usable custom API-key provider is explicitly active on the server, keep it and ensure
    //    its active_model is valid for that provider.
    if active_is_usable_custom && !state.needs_provider_selection {
        if let Some(prov) = usable_customs
            .iter()
            .copied()
            .find(|p| p.provider_id == active_pid)
        {
            let trimmed = state.active_model.trim();
            let valid = !trimmed.is_empty()
                && !InspectorAiModelCatalog::is_placeholder_model(trimmed)
                && (trimmed.starts_with("group/")
                    || (prov.models.is_empty() && prov.default_model.trim().is_empty())
                    || prov.default_model.eq_ignore_ascii_case(trimmed)
                    || prov.models.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
                    || prov
                        .preset_id
                        .as_deref()
                        .and_then(|pid| state.presets.iter().find(|pr| pr.id == pid))
                        .is_some_and(|pr| {
                            pr.default_model.eq_ignore_ascii_case(trimmed)
                                || pr
                                    .suggested_models
                                    .iter()
                                    .any(|m| m.eq_ignore_ascii_case(trimmed))
                        }));
            if !valid {
                state.active_model = if !prov.default_model.trim().is_empty() {
                    prov.default_model.trim().to_string()
                } else {
                    prov.models.first().cloned().unwrap_or_default()
                };
            }
            return;
        }
    }

    // 3. If active_provider already matches a usable local subscription, ensure its model is valid.
    if let Some(sub) = usable_locals.iter().copied().find(|s| s.id == active_pid) {
        if !model_belongs_to_subscription(sub, &state.active_model) {
            state.active_model = default_model_for_subscription(sub);
        }
        state.needs_provider_selection = false;
        return;
    }

    // 4. Otherwise auto-select the best usable local subscription (preferring default_provider_key),
    //    or fall back to the first usable custom provider.
    let def_key = default_provider_key.trim().to_ascii_lowercase();
    let best_local = (!def_key.is_empty() && def_key != "custom")
        .then(|| {
            usable_locals.iter().copied().find(|s| {
                crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(&s.kind)
                    == Some(def_key.as_str())
            })
        })
        .flatten()
        .or_else(|| usable_locals.first().copied());

    if let Some(sub) = best_local {
        state.active_provider = sub.id.clone();
        if !model_belongs_to_subscription(sub, &state.active_model) {
            state.active_model = default_model_for_subscription(sub);
        }
        state.needs_provider_selection = false;
        return;
    }

    if let Some(prov) = usable_customs.first().copied() {
        state.active_provider = prov.provider_id.clone();
        state.active_model = if !prov.default_model.trim().is_empty() {
            prov.default_model.trim().to_string()
        } else {
            prov.models.first().cloned().unwrap_or_default()
        };
        state.needs_provider_selection = false;
        return;
    }

    // 5. No usable local subscription or custom provider exists.
    let allow_local_hermes = active_pid == "local_hermes"
        && state.allow_local_fallback
        && !state.needs_provider_selection;
    if !allow_local_hermes {
        state.active_provider.clear();
        state.active_model.clear();
        state.needs_provider_selection = true;
    }
}

async fn http_fetch_subscriptions(
    _client: &gpui_telegram_client::TelegramClient,
    _expected_epoch: u64,
    _base_url: &str,
    _token: &str,
) -> Result<Vec<SubscriptionAccountDto>, String> {
    // Cloud/server credential sync is permanently disabled: never pull server-cached or
    // cloud-stored OAuth subscriptions; desktop only uses verified canonical local credentials.
    Ok(Vec::new())
}

fn magpie_fence(shell: &AppShell) -> Option<ClientCallFence> {
    if shell.session_sync.user_id.is_none() {
        return None;
    }
    shell.capture_client_fence()
}

fn summarize_magpie_for_main(state: &MagpieStateDto, lang: &str) -> (Option<String>, bool) {
    let active_pid = state.active_provider.trim();
    let active_unusable = !active_pid.is_empty()
        && active_pid != "local_hermes"
        && (state
            .providers
            .iter()
            .find(|p| p.provider_id == active_pid)
            .is_some_and(|p| !p.is_selectable())
            || state
                .subscriptions
                .iter()
                .find(|s| s.id == active_pid)
                .is_some_and(|s| !s.is_selectable()));
    if state.needs_provider_selection || active_unusable {
        return (
            Some(tr_str(lang, "请选择供应商", "Choose Provider").to_string()),
            true,
        );
    }
    let active = if !active_pid.is_empty() && !state.active_model.is_empty() {
        format!("{} · {}", active_pid, state.active_model)
    } else if !active_pid.is_empty() {
        active_pid.to_string()
    } else if let Some(sub) = state
        .subscriptions
        .iter()
        .find(|s| s.active && s.is_selectable())
    {
        crate::views::app_shell::strip_legacy_gateway_brand(&sub.label)
    } else {
        tr_str(lang, "已配置", "Ready").to_string()
    };
    (Some(active), false)
}

impl AppShell {
    /// Opens Settings directly to `SettingsSectionType::AiProviders` and fetches fresh Magpie + Integrations state.
    pub fn open_ai_providers_settings(&mut self, cx: &mut Context<Self>) {
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
        self.sync_openbot_provider_stores_to_views(cx);
        self.refresh_magpie_state(cx);
        self.refresh_live_integrations_catalog(cx);
        self.probe_provider_runtimes_and_sync(cx);
    }

    /// Returns `true` when `provider_id` is NOT marked unavailable by either local verification
    /// or server state.
    pub(crate) fn is_provider_selectable_in_current_state(&self, provider_id: &str) -> bool {
        let pid = provider_id.trim();
        if pid.is_empty() {
            return false;
        }
        if !self.magpie_local.is_local_item_usable(pid) {
            return false;
        }
        if let Some(sub) = self
            .magpie_local
            .server_subscriptions
            .iter()
            .find(|s| s.id == pid)
        {
            if !sub.is_selectable() {
                return false;
            }
        }
        if let Some(ref st) = self.magpie_local.latest_state {
            if let Some(sub) = st.subscriptions.iter().find(|s| s.id == pid) {
                if !sub.is_selectable() {
                    return false;
                }
            }
            if let Some(prov) = st.providers.iter().find(|p| p.provider_id == pid) {
                if !prov.is_selectable() {
                    return false;
                }
            }
        }
        true
    }

    pub(crate) fn sync_local_health_to_fabushi(&self) {
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let uid_str = self.session_sync.user_id.map(|u| u.to_string());
            apply_local_subscription_health_to_fabushi_for_user(
                host,
                &self.magpie_local.discovered_health,
                uid_str.as_deref(),
            );
        }
    }

    pub(crate) fn sync_local_fabushi_provider_preferences(&self) {
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let uid_str = self.session_sync.user_id.map(|u| u.to_string());
            let pref_pid = self
                .magpie_local
                .active_local_provider_id
                .as_deref()
                .or(self
                    .magpie_local
                    .provider_prefs
                    .active_subscription_id
                    .as_deref())
                .or_else(|| {
                    self.magpie_local
                        .latest_state
                        .as_ref()
                        .map(|s| s.active_provider.as_str())
                        .filter(|p| !p.trim().is_empty() && *p != "local_hermes")
                });
            let pref_model = self.magpie_local.active_local_model.as_deref().or(self
                .magpie_local
                .provider_prefs
                .active_model
                .as_deref());
            let default_fam = self.magpie_local.provider_prefs.default_provider.as_str();
            let _ = apply_preferred_provider_to_fabushi_for_user(
                host,
                uid_str.as_deref(),
                pref_pid,
                pref_model,
                (!default_fam.trim().is_empty()).then_some(default_fam),
                &self.magpie_local.provider_prefs.disabled_providers,
            );
        }
    }

    /// Returns the live `InspectorAiModelCatalog` from cached Magpie state (or `ContextInspector` fallback).
    pub(crate) fn current_ai_model_catalog(&self, cx: &gpui::App) -> InspectorAiModelCatalog {
        if let Some(ref state) = self.magpie_local.latest_state {
            let local_dtos = self
                .magpie_local
                .cached_dtos(Some(state.active_provider.as_str()));
            InspectorAiModelCatalog::from_magpie_state(
                state,
                &self.magpie_local.server_subscriptions,
                &local_dtos,
            )
        } else {
            self.inspector.read(cx).ai_models.clone()
        }
    }

    /// Synchronizes the conversation header model picker with live Settings AI models and the active bot's
    /// real `preferred_model` / `thinking_level` (never falling back to hardcoded fake models).
    pub(crate) fn sync_model_picker_to_stage(&mut self, cx: &mut Context<Self>) {
        let catalog = self.current_ai_model_catalog(cx);
        let viewer_uid = self.session_sync.user_id;
        let active_fab = self
            .stage
            .read(cx)
            .active_fabushi_bot
            .clone()
            .or_else(|| self.inspector.read(cx).active_fabushi_bot.clone());
        let bot_id = active_fab
            .as_ref()
            .map(|b| b.bot_user_id.max(0) as u64)
            .filter(|&id| id > 0)
            .or_else(|| self.active_chat_bot_id(cx));
        let comp_override = bot_id
            .and_then(|bid| self.computers.bot_profiles.get(&bid))
            .map(|p| p.preferred_model.trim().to_string())
            .filter(|m| !InspectorAiModelCatalog::is_placeholder_model(m))
            .or_else(|| {
                let insp = self.inspector.read(cx);
                let matches_active = bot_id.is_none()
                    || insp.profile.bot_id == 0
                    || Some(insp.profile.bot_id) == bot_id;
                matches_active
                    .then(|| insp.effective_bot_preferred_model())
                    .flatten()
            });
        let fab_override = active_fab
            .as_ref()
            .map(|f| f.preferred_model.trim().to_string())
            .filter(|m| !InspectorAiModelCatalog::is_placeholder_model(m));
        let bot_override_model = comp_override.or(fab_override);

        let is_strict_fabushi_owner = active_fab.as_ref().is_some_and(|fab| {
            fab.owner_user_id > 0 && viewer_uid.is_some_and(|u| fab.owner_user_id as u64 == u)
        });
        let is_non_fabushi_owner = active_fab.is_none()
            && bot_id.is_some()
            && self.inspector.read(cx).profile.is_viewer_owner;
        let can_override_bot_model = is_strict_fabushi_owner || is_non_fabushi_owner;
        let can_edit_thinking_effort = active_fab.is_some();

        let thinking_effort = active_fab
            .as_ref()
            .map(|f| f.thinking_level.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();

        let (cmp_visible, cmp_model, cmp_effort, cmp_connected, cmp_open) =
            self.stage.update(cx, |st, st_cx| {
                st.sync_model_picker_context(
                    &catalog,
                    bot_override_model,
                    thinking_effort,
                    can_override_bot_model,
                    can_edit_thinking_effort,
                );
                let visible =
                    (st.is_bot_chat || st.active_fabushi_bot.is_some()) && !st.is_group_chat;
                let connected = !st.model_needs_provider_selection
                    && (!st.available_models.is_empty()
                        || !st.active_model_label.trim().is_empty());
                let res = (
                    visible,
                    st.active_model_label.clone(),
                    st.active_thinking_effort.clone(),
                    connected,
                    st.model_picker_open,
                );
                st_cx.notify();
                res
            });
        self.composer.update(cx, |c, ccx| {
            c.sync_model_selector(cmp_visible, cmp_model, cmp_effort, cmp_connected, cmp_open);
            ccx.notify();
        });
    }

    /// Switches the viewer's active Settings/Magpie model on the specified (or currently active)
    /// usable provider or subscription. Refuses selection if the target provider is unavailable.
    pub(crate) fn switch_active_settings_model(
        &mut self,
        provider_id: Option<String>,
        model: String,
        chat_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = model.trim().to_string();
        if trimmed.is_empty() {
            self.sync_model_picker_to_stage(cx);
            return;
        }
        let target_pid_raw = provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if target_pid_raw.is_some_and(|p| {
            matches!(
                p.to_ascii_lowercase().as_str(),
                "fabushi" | "fabushi-free" | "fabushi-go" | "fabushi_cloud" | "fabushi-cloud"
            )
        }) {
            self.activate_fabushi_cloud_zero_setup(Some(trimmed), cx);
            return;
        }
        let lang = self.active_lang_id().to_string();
        let Some(state) = self.magpie_local.latest_state.clone() else {
            self.refresh_magpie_state(cx);
            if let Some(cid) = chat_id {
                self.show_chat_toast(
                    cid,
                    tr_str(
                        &lang,
                        "正在同步模型设置，请稍后再试",
                        "Syncing model settings, please retry shortly",
                    )
                    .to_string(),
                    2000,
                    cx,
                );
            }
            return;
        };

        let target_pid = target_pid_raw
            .map(str::to_string)
            .unwrap_or_else(|| state.active_provider.trim().to_string());

        if matches!(
            target_pid.to_ascii_lowercase().as_str(),
            "fabushi" | "fabushi-free" | "fabushi-go" | "fabushi_cloud" | "fabushi-cloud"
        ) {
            self.activate_fabushi_cloud_zero_setup(Some(trimmed), cx);
            return;
        }

        if !target_pid.is_empty()
            && !trimmed.starts_with("group/")
            && !self.is_provider_selectable_in_current_state(&target_pid)
        {
            let msg = tr_str(
                &lang,
                "该服务商当前不可用，请检查凭据或重新登录后再试",
                "This provider is currently unavailable — check credentials or re-login",
            )
            .to_string();
            if let Some(cid) = chat_id {
                self.show_chat_toast(cid, msg, 2800, cx);
            } else {
                self.show_non_chat_toast(msg, 2800, cx);
            }
            self.sync_model_picker_to_stage(cx);
            return;
        }

        let matching_sub_id: Option<String> =
            if target_pid.is_empty() || trimmed.starts_with("group/") {
                None
            } else {
                self.magpie_local
                    .discovered_items
                    .iter()
                    .find(|i| {
                        i.account.id == target_pid
                            || (i.account.kind
                                == fabushi_harness::gateway::SubscriptionKind::GoogleVertex
                                && target_pid == "magpie_provider:google-vertex")
                    })
                    .map(|i| i.account.id.clone())
                    .or_else(|| {
                        self.magpie_local
                            .server_subscriptions
                            .iter()
                            .find(|s| {
                                s.id == target_pid
                                    || (s.kind == "google_vertex"
                                        && target_pid == "magpie_provider:google-vertex")
                            })
                            .map(|s| s.id.clone())
                    })
                    .or_else(|| {
                        state
                            .subscriptions
                            .iter()
                            .find(|s| {
                                s.id == target_pid
                                    || (s.kind == "google_vertex"
                                        && target_pid == "magpie_provider:google-vertex")
                            })
                            .map(|s| s.id.clone())
                    })
            };

        if let Some(sub_id) = matching_sub_id {
            self.activate_subscription(sub_id, Some(trimmed.clone()), cx);
            if let Some(cid) = chat_id {
                self.show_chat_toast(
                    cid,
                    format!(
                        "{}: {trimmed}",
                        tr_str(&lang, "正在切换模型", "Switching model")
                    ),
                    1800,
                    cx,
                );
            }
            return;
        }

        let target_provider_id = if !target_pid.is_empty() && target_pid != "local_hermes" {
            Some(target_pid)
        } else {
            state
                .providers
                .iter()
                .find(|p| p.is_active && p.is_selectable())
                .or_else(|| {
                    state
                        .providers
                        .iter()
                        .find(|p| p.provider_id != "local_hermes" && p.is_selectable())
                })
                .map(|p| p.provider_id.clone())
        };

        if let Some(pid) = target_provider_id {
            self.magpie_local.active_local_provider_id = None;
            self.magpie_local.active_local_model = None;
            if self
                .magpie_local
                .provider_prefs
                .active_subscription_id
                .is_some()
                || self.magpie_local.provider_prefs.active_model.is_some()
            {
                self.magpie_local.provider_prefs.active_subscription_id = None;
                self.magpie_local.provider_prefs.active_model = None;
                let data_dir = self.openbot_data_dir();
                let _ = self.magpie_local.provider_prefs.save(&data_dir);
            }
            let req = MagpieSaveProviderRequest {
                provider_id: Some(pid),
                default_model: Some(trimmed.clone()),
                activate: true,
                ..Default::default()
            };
            self.spawn_magpie_state_mutation(
                "已切换默认模型",
                "Active model updated",
                false,
                move |c, tok, epoch| async move {
                    c.hermes_magpie_save_provider_with_token(&tok, epoch, &req)
                        .await
                        .map(|r| r.state)
                        .map_err(|e| e.to_string())
                },
                cx,
            );
            if let Some(cid) = chat_id {
                self.show_chat_toast(
                    cid,
                    format!("{}: {trimmed}", tr_str(&lang, "已切换模型", "Model")),
                    1800,
                    cx,
                );
            }
        } else {
            self.sync_model_picker_to_stage(cx);
            self.open_ai_providers_settings(cx);
        }
    }

    /// Registers the first-party `"fabushi"` session provider into local `FabushiBotHost`
    /// whenever the user is authenticated (reusing the active session token with zero setup).
    pub(crate) fn ensure_first_party_fabushi_cloud_registered(
        &self,
        force_activate: bool,
        preferred_model: Option<&str>,
    ) -> Option<(String, String)> {
        if !self.is_authenticated {
            return None;
        }
        if self
            .magpie_local
            .provider_prefs
            .disabled_providers
            .contains("fabushi")
            && !force_activate
        {
            return None;
        }
        let token = self
            .session_sync
            .session_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())?;
        let base_url = self.client.http_client.base_url.as_str();
        let snap = read_cached_fabushi_hosted_snapshot(base_url, self.session_sync.user_id);
        let plan_tier = snap.as_ref().and_then(|s| s.plan_tier);
        let (fallback_default, fallback_models) = default_fabushi_cloud_models(plan_tier);
        let models = snap
            .as_ref()
            .filter(|s| !s.model_ids.is_empty())
            .map(|s| s.model_ids.clone())
            .unwrap_or(fallback_models);
        let chosen_model = preferred_model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if models
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&fallback_default))
                {
                    fallback_default
                } else {
                    models
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "fabushi-free-coder".to_string())
                }
            });

        if let Some(ref host) = self.bot_browser.local_fabushi {
            let uid_str = self.session_sync.user_id.map(|u| u.to_string());
            let gw_ready = snap.as_ref().and_then(|s| s.hosted_gateway_ready);
            let should_activate = force_activate && gw_ready != Some(false);
            let _ = inject_first_party_fabushi_provider_into_host(
                host,
                uid_str.as_deref(),
                base_url,
                token,
                &chosen_model,
                &models,
                should_activate,
            );
            let core = host.core_engine();
            let router = match uid_str.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(uid) => core.providers_for_user(uid),
                None => core.providers().clone(),
            };
            sync_first_party_fabushi_router_readiness(&router, gw_ready);
        }
        Some(("fabushi".to_string(), chosen_model))
    }

    /// Immediately activates the built-in first-party Fabushi Cloud session provider (zero-setup,
    /// no external Device Flow) and refreshes live billing/hosted catalog metadata.
    pub fn activate_fabushi_cloud_zero_setup(
        &mut self,
        preferred_model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        if !self.require_auth_or_prompt_login(
            "登录后即可启用 Fabushi 云端模型服务",
            "Sign in to activate Fabushi Cloud",
            cx,
        ) || self.session_sync.session_token.is_none()
        {
            return;
        }
        self.magpie_local
            .provider_prefs
            .disabled_providers
            .remove("fabushi");
        self.magpie_local.provider_prefs.default_provider = "fabushi".to_string();
        self.magpie_local.active_local_provider_id = None;
        self.magpie_local.active_local_model = None;
        self.magpie_local.provider_prefs.active_subscription_id = None;
        self.magpie_local.provider_prefs.active_model = preferred_model.clone();
        let data_dir = self.openbot_data_dir();
        let _ = self.magpie_local.provider_prefs.save(&data_dir);

        let Some((_pid, chosen_model)) =
            self.ensure_first_party_fabushi_cloud_registered(true, preferred_model.as_deref())
        else {
            return;
        };

        let mut next_state = self.magpie_local.latest_state.clone().unwrap_or_default();
        next_state.active_provider = "fabushi".to_string();
        next_state.active_model = chosen_model.clone();
        next_state.needs_provider_selection = false;
        self.apply_magpie_state_to_views(next_state, cx);

        let toast = if lang.starts_with("zh") {
            format!("已启用 Fabushi Cloud 官方云端会话（模型：{chosen_model}）")
        } else {
            format!("Fabushi Cloud activated (model: {chosen_model})")
        };
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    view.set_status(Some(toast.clone()), None);
                    vcx.notify();
                });
            }
        });
        self.show_non_chat_toast(toast, 2600, cx);
        self.refresh_live_billing_center(cx);
    }

    /// Propagates the cached Fabushi Cloud billing summary & hosted models snapshot into
    /// `SettingsAiProvidersSections`, `ConversationStage` Model Picker, `CreateManagedBotBox`,
    /// and the local `FabushiBotHost` provider router.
    pub(crate) fn sync_fabushi_cloud_snapshot_to_views(
        &mut self,
        snap: FabushiHostedSessionSnapshot,
        cx: &mut Context<Self>,
    ) {
        let plan_badge = snap.plan_badge_label();
        let model_tiers = snap.model_tiers.clone();
        let plan_tier_opt = snap.plan_tier;
        let credit_bal = snap.credit_balance_micros;
        let gw_ready = snap.hosted_gateway_ready;
        let models_count = if snap.hosted_models_count > 0 {
            snap.hosted_models_count
        } else {
            snap.model_ids.len() as u32
        };
        let free_used = snap.free_daily_used;
        let free_limit = snap.free_daily_limit;

        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    if let Some(tier) = plan_tier_opt {
                        view.sync_fabushi_cloud_status(
                            tier,
                            credit_bal,
                            gw_ready,
                            models_count,
                            free_used,
                            free_limit,
                        );
                    } else if gw_ready.is_some() {
                        view.fabushi_hosted_gateway_ready = gw_ready;
                        if models_count > 0 {
                            view.fabushi_hosted_models_count = models_count;
                        }
                    }
                    vcx.notify();
                });
            }
        });
        let tiers_for_creator = model_tiers.clone();
        let badge_for_creator = plan_badge.clone();
        if let Some(ref creator) = self.miniapps.create_bot_box.clone() {
            creator.update(cx, |b, bcx| {
                b.model_picker
                    .sync_fabushi_cloud_metadata(badge_for_creator, tiers_for_creator);
                bcx.notify();
            });
        }
        self.stage.update(cx, |st, stcx| {
            st.model_picker
                .sync_fabushi_cloud_metadata(plan_badge, model_tiers);
            stcx.notify();
        });
        if let Some(latest) = self.magpie_local.latest_state.clone() {
            self.apply_magpie_state_to_views(latest, cx);
        } else {
            let _ = self.ensure_first_party_fabushi_cloud_registered(false, None);
        }
    }

    /// Applies fetched `MagpieStateDto` and optional explicit `SubscriptionAccountDto` records to desktop views.
    pub(crate) fn apply_magpie_state_and_subscriptions_to_views(
        &mut self,
        state: MagpieStateDto,
        subs: Option<Vec<SubscriptionAccountDto>>,
        cx: &mut Context<Self>,
    ) {
        let base_url = self.client.http_client.base_url.clone();
        let allow_cloud_oauth_sync = self.preferences.allow_cloud_oauth_sync;
        let lang = self.active_lang_id().to_string();
        let mut state =
            sanitize_remote_magpie_state_with_policy(&base_url, state, allow_cloud_oauth_sync);
        let cached_fabushi =
            read_cached_fabushi_hosted_snapshot(&base_url, self.session_sync.user_id);
        if self.is_authenticated && self.session_sync.session_token.is_some() {
            ensure_first_party_fabushi_in_magpie_state(
                &mut state,
                &base_url,
                cached_fabushi.as_ref(),
                &self.magpie_local.provider_prefs.disabled_providers,
                &lang,
            );
        }
        let _ = subs;
        self.magpie_local.server_subscriptions.clear();
        let subs: Option<Vec<SubscriptionAccountDto>> = Some(Vec::new());
        for s in &state.subscriptions {
            if !s.is_selectable() {
                let reason = s.unavailable_reason.clone().unwrap_or_default();
                let code = s
                    .unavailable_code
                    .clone()
                    .unwrap_or_else(|| classify_provider_auth_error_code(&reason).to_string());
                self.magpie_local.discovered_health.insert(
                    s.id.clone(),
                    LocalSubscriptionHealth::unavailable(code, reason),
                );
            } else if self
                .magpie_local
                .discovered_health
                .get(&s.id)
                .is_some_and(|h| !h.usable)
            {
                self.magpie_local
                    .discovered_health
                    .insert(s.id.clone(), LocalSubscriptionHealth::usable());
            }
        }
        if let Some(ref s_list) = subs {
            for s in s_list {
                if !s.is_selectable() {
                    let reason = s.unavailable_reason.clone().unwrap_or_default();
                    let code = s
                        .unavailable_code
                        .clone()
                        .unwrap_or_else(|| classify_provider_auth_error_code(&reason).to_string());
                    self.magpie_local.discovered_health.insert(
                        s.id.clone(),
                        LocalSubscriptionHealth::unavailable(code, reason),
                    );
                } else if self
                    .magpie_local
                    .discovered_health
                    .get(&s.id)
                    .is_some_and(|h| !h.usable)
                {
                    self.magpie_local
                        .discovered_health
                        .insert(s.id.clone(), LocalSubscriptionHealth::usable());
                }
            }
        }
        self.sync_local_health_to_fabushi();
        let pre_local_dtos = self
            .magpie_local
            .cached_dtos(Some(state.active_provider.as_str()));
        let pref_local_pid = self
            .magpie_local
            .active_local_provider_id
            .clone()
            .or_else(|| {
                self.magpie_local
                    .provider_prefs
                    .active_subscription_id
                    .clone()
            });
        let pref_local_model = self
            .magpie_local
            .active_local_model
            .clone()
            .or_else(|| self.magpie_local.provider_prefs.active_model.clone());
        let default_prov_key = self.magpie_local.provider_prefs.default_provider.clone();
        reconcile_magpie_state_with_local_providers(
            &mut state,
            &pre_local_dtos,
            pref_local_pid.as_deref(),
            pref_local_model.as_deref(),
            &default_prov_key,
        );
        let (summary, needs_sel) = summarize_magpie_for_main(&state, &lang);
        let local_dtos = self
            .magpie_local
            .cached_dtos(Some(state.active_provider.as_str()));
        self.magpie_local.latest_state = Some(state.clone());
        let fabushi_active_model = state
            .active_provider
            .eq_ignore_ascii_case("fabushi")
            .then_some(state.active_model.as_str())
            .filter(|m| !m.trim().is_empty());
        let _ = self.ensure_first_party_fabushi_cloud_registered(
            state.active_provider.eq_ignore_ascii_case("fabushi"),
            fabushi_active_model,
        );
        self.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
        self.sync_local_fabushi_provider_preferences();
        if let Some(ref s) = subs {
            self.magpie_local.server_subscriptions = s.clone();
        }
        let inspector_catalog = InspectorAiModelCatalog::from_magpie_state(
            &state,
            &self.magpie_local.server_subscriptions,
            &local_dtos,
        );
        let catalog_for_creator = inspector_catalog.clone();
        let state_for_ws = state.clone();
        let state_for_pickers = state.clone();
        let server_subs_for_pickers = self.magpie_local.server_subscriptions.clone();
        let local_dtos_for_pickers = local_dtos.clone();
        let detected_coding = self.coding_host.detected_providers.clone();
        let probes_snap = self.magpie_local.runtime_probes.clone();
        let vis_snap = self.magpie_local.model_visibility.clone();
        let prefs_snap = self.magpie_local.provider_prefs.clone();
        let vis_for_stage = vis_snap.clone();
        let prefs_for_stage = prefs_snap.clone();
        let vis_for_creator = vis_snap.clone();
        let prefs_for_creator = prefs_snap.clone();
        let plan_badge_stage = cached_fabushi.as_ref().and_then(|s| s.plan_badge_label());
        let model_tiers_stage = cached_fabushi
            .as_ref()
            .map(|s| s.model_tiers.clone())
            .unwrap_or_default();
        let plan_badge_creator = plan_badge_stage.clone();
        let model_tiers_creator = model_tiers_stage.clone();
        let fabushi_snap_for_ap = cached_fabushi.clone();
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    if let Some(s) = subs {
                        view.sync_subscriptions(s);
                    }
                    view.sync_local_subscriptions(local_dtos);
                    view.sync_runtime_probes(probes_snap);
                    view.sync_model_visibility(vis_snap);
                    view.sync_provider_prefs(prefs_snap);
                    if let Some(ref snap) = fabushi_snap_for_ap {
                        if let Some(tier) = snap.plan_tier {
                            let mc = if snap.hosted_models_count > 0 {
                                snap.hosted_models_count
                            } else {
                                snap.model_ids.len() as u32
                            };
                            view.sync_fabushi_cloud_status(
                                tier,
                                snap.credit_balance_micros,
                                snap.hosted_gateway_ready,
                                mc,
                                snap.free_daily_used,
                                snap.free_daily_limit,
                            );
                        }
                    }
                    view.sync_state(state.clone());
                    vcx.notify();
                });
            }
            if let Some(ref sm) = sr.settings_main {
                sm.update(scx, |main, mcx| {
                    main.sync_ai_providers_status(summary.clone(), needs_sel);
                    mcx.notify();
                });
            }
        });
        self.tasks_workspace.update(cx, |ws, wcx| {
            ws.sync_magpie_state(state_for_ws);
            wcx.notify();
        });
        self.inspector.update(cx, |insp, icx| {
            insp.sync_ai_models(inspector_catalog);
            icx.notify();
        });
        if let Some(ref creator) = self.miniapps.create_bot_box.clone() {
            creator.update(cx, |b, bcx| {
                b.model_picker
                    .sync_visibility_and_prefs(&vis_for_creator, &prefs_for_creator);
                b.model_picker
                    .sync_fabushi_cloud_metadata(plan_badge_creator, model_tiers_creator);
                b.sync_ai_models(catalog_for_creator);
                b.sync_magpie_catalog(
                    &state_for_pickers,
                    &server_subs_for_pickers,
                    &local_dtos_for_pickers,
                );
                bcx.notify();
            });
        }
        self.sync_model_picker_to_stage(cx);
        self.stage.update(cx, |st, stcx| {
            st.model_picker
                .sync_visibility_and_prefs(&vis_for_stage, &prefs_for_stage);
            st.model_picker
                .sync_fabushi_cloud_metadata(plan_badge_stage, model_tiers_stage);
            st.sync_magpie_model_catalog(
                &state_for_pickers,
                &server_subs_for_pickers,
                &local_dtos_for_pickers,
                &detected_coding,
            );
            stcx.notify();
        });
        self.sync_provider_recovery_progress_to_views(cx);
        self.sync_active_bot_execution_hud_to_stage(cx);
        cx.notify();
    }

    /// Pushes cached Settings/Magpie AI model catalog into `ContextInspector`, `ConversationStage`,
    /// and `CreateManagedBotBoxPeers`, or fetches it if absent.
    pub fn sync_cached_ai_models_to_inspector(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.magpie_local.latest_state.clone() {
            let local_dtos = self
                .magpie_local
                .cached_dtos(Some(state.active_provider.as_str()));
            let catalog = InspectorAiModelCatalog::from_magpie_state(
                &state,
                &self.magpie_local.server_subscriptions,
                &local_dtos,
            );
            let catalog_for_creator = catalog.clone();
            self.inspector.update(cx, |insp, icx| {
                insp.sync_ai_models(catalog);
                icx.notify();
            });
            if let Some(ref creator) = self.miniapps.create_bot_box {
                creator.update(cx, |b, bcx| {
                    b.sync_ai_models(catalog_for_creator);
                    bcx.notify();
                });
            }
            self.sync_model_picker_to_stage(cx);
        } else if self.is_authenticated {
            self.sync_model_picker_to_stage(cx);
            self.refresh_magpie_state(cx);
        } else {
            self.sync_model_picker_to_stage(cx);
        }
    }

    /// Applies fetched `MagpieStateDto` to `SettingsAiProvidersSections`, `SettingsMainSections`, and `GlobalTasksWorkspace`.
    pub(crate) fn apply_magpie_state_to_views(
        &mut self,
        state: MagpieStateDto,
        cx: &mut Context<Self>,
    ) {
        self.apply_magpie_state_and_subscriptions_to_views(state, None, cx);
    }

    /// Fetches `/api/v1/hermes/magpie/state` and `/api/v1/hermes/magpie/subscriptions`, while
    /// refreshing client-side local AI subscription discovery on the desktop machine.
    pub fn refresh_magpie_state(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();
        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let client_task = client.clone();
            let Ok(Some((res, subs_res, local_items, local_health))) = client
                .runtime()
                .spawn(async move {
                    if client_task
                        .ensure_pinned_session(expected_epoch, &tok_task)
                        .is_err()
                    {
                        return None;
                    }
                    let res = client_task
                        .hermes_magpie_state_with_token(&tok_task, expected_epoch)
                        .await;
                    let subs_res = http_fetch_subscriptions(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                    )
                    .await;
                    let scan_base = base_tok.clone();
                    let local_items = tokio::task::spawn_blocking(move || {
                        discover_local_subscriptions_for_server(&scan_base)
                    })
                    .await
                    .unwrap_or_default();
                    let local_health = verify_discovered_subscriptions(&local_items).await;
                    Some((res, subs_res, local_items, local_health))
                })
                .await
            else {
                return;
            };
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let usable_local: Vec<_> = local_items
                    .into_iter()
                    .filter(|i| {
                        i.account.active && local_health.get(&i.account.id).is_none_or(|h| h.usable)
                    })
                    .collect();
                shell.magpie_local.discovered_items = usable_local;
                shell.magpie_local.discovered_health = local_health;
                match res {
                    Ok(state) => {
                        let subs = subs_res.ok();
                        shell.apply_magpie_state_and_subscriptions_to_views(state, subs, cx);
                    }
                    Err(e) => {
                        shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                        shell.sync_active_bot_execution_hud_to_stage(cx);
                        let msg = format!("AI provider sync error: {e}");
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Automatically runs once per authenticated session after startup/login: discovers local AI
    /// subscriptions on this desktop machine, syncs them to the backend server, and auto-activates
    /// the best available subscription if no real provider is active yet so the app works out-of-the-box.
    pub fn bootstrap_local_subscriptions_on_startup(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        if self.magpie_local.bootstrapped_auth_generation == Some(fence.auth_generation) {
            return;
        }
        self.magpie_local.bootstrapped_auth_generation = Some(fence.auth_generation);
        self.bot_browser.local_subscriptions_bootstrap_in_progress = true;
        self.sync_active_bot_execution_hud_to_stage(cx);

        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();

        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.bot_browser.local_subscriptions_bootstrap_in_progress = false;
                        shell.sync_active_bot_execution_hud_to_stage(cx);
                    }
                });
                return;
            }
            let scan_base = base_url.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let client_task = client.clone();
            let bootstrap_res = client
                .runtime()
                .spawn(async move {
                    let mut local_items = tokio::task::spawn_blocking(move || {
                        discover_local_subscriptions_for_server(&scan_base)
                    })
                    .await
                    .unwrap_or_default();
                    if client_task
                        .ensure_pinned_session(expected_epoch, &tok_task)
                        .is_err()
                    {
                        return None;
                    }
                    if let Ok(cat) = fetch_live_models_catalog_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        false,
                    )
                    .await
                    {
                        enrich_items_with_live_catalog(&mut local_items, &cat);
                    }

                    let outcome = sync_local_subscriptions_to_server_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        local_items,
                        true,
                    )
                    .await
                    .ok()?;
                    let subs_res =
                        http_fetch_subscriptions(&client_task, expected_epoch, &base_tok, &tok_task)
                            .await;
                    Some((outcome, subs_res))
                })
                .await
                .ok()
                .flatten();

            let Some((outcome, subs_res)) = bootstrap_res else {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.bot_browser.local_subscriptions_bootstrap_in_progress = false;
                        shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                        shell.sync_active_bot_execution_hud_to_stage(cx);
                        cx.notify();
                    }
                });
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.bot_browser.local_subscriptions_bootstrap_in_progress = false;
                shell.magpie_local.discovered_items = outcome.local_items;
                shell.magpie_local.discovered_health = outcome.local_health;
                if let Some(state) = outcome.state {
                    let subs = subs_res.ok();
                    shell.apply_magpie_state_and_subscriptions_to_views(state, subs, cx);
                } else {
                    let _ = shell.ensure_first_party_fabushi_cloud_registered(false, None);
                    shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                    shell.sync_local_health_to_fabushi();
                    shell.sync_active_bot_execution_hud_to_stage(cx);
                }
                // Immediately fetch real upstream rate limits + Fabushi Cloud billing/hosted models.
                shell.refresh_live_billing_center(cx);
                shell.refresh_live_provider_usage_rings(cx);
                shell.probe_provider_runtimes_and_sync(cx);
                let poll_fence = fence.clone();
                cx.spawn(async move |w_poll: WeakEntity<AppShell>, poll_app: &mut AsyncApp| {
                    loop {
                        poll_app
                            .background_executor()
                            .timer(Duration::from_secs(
                                crate::views::app_shell::provider_usage_poller::USAGE_POLL_INTERVAL_SECS,
                            ))
                            .await;
                        let keep_going = w_poll
                            .update(poll_app, |sh, sh_cx| {
                                if !poll_fence.is_valid(sh) {
                                    return false;
                                }
                                sh.refresh_live_provider_usage_rings(sh_cx);
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                })
                .detach();
                if let Some(act_id) = outcome.auto_activated_id {
                    if outcome.used_legacy_fallback {
                        shell.schedule_legacy_token_keepalive(
                            act_id.clone(),
                            outcome.auto_activated_model.clone(),
                            cx,
                        );
                    }
                    let lang = shell.active_lang_id().to_string();
                    let display = outcome.auto_activated_label.unwrap_or(act_id);
                    let toast = if lang.starts_with("zh") {
                        format!("已自动发现并接入本机 AI 订阅：{display}")
                    } else {
                        format!("Auto-connected local AI subscription: {display}")
                    };
                    shell.show_non_chat_toast(toast, 3000, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a lightweight background keep-alive refresher when an OAuth-backed local subscription
    /// is synced to a legacy v1.3.0 server (which does not store refresh tokens server-side).
    pub(crate) fn schedule_legacy_token_keepalive(
        &mut self,
        sub_id: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        self.magpie_local.legacy_keepalive_generation = self
            .magpie_local
            .legacy_keepalive_generation
            .wrapping_add(1);
        let keepalive_gen = self.magpie_local.legacy_keepalive_generation;
        self.magpie_local.active_legacy_subscription_id = Some(sub_id.clone());
        self.magpie_local.active_legacy_model = model.clone();

        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let allow_cloud_oauth_sync = self.preferences.allow_cloud_oauth_sync;
        if !fabushi_harness::gateway::is_loopback_server_url(&base_url) && !allow_cloud_oauth_sync {
            return;
        }
        let client = fence.client.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(40 * 60))
                    .await;
                let still_valid = weak
                    .update(app, |shell, _| {
                        fence.is_valid(shell)
                            && (fabushi_harness::gateway::is_loopback_server_url(&base_url)
                                || shell.preferences.allow_cloud_oauth_sync)
                            && shell.magpie_local.legacy_keepalive_generation == keepalive_gen
                            && shell.magpie_local.active_legacy_subscription_id.as_deref()
                                == Some(sub_id.as_str())
                    })
                    .unwrap_or(false);
                if !still_valid {
                    break;
                }
                let client_task = client.clone();
                let base_tok = base_url.clone();
                let tok_task = token.clone();
                let sub_task = sub_id.clone();
                let model_task = model.clone();
                let _ = client
                    .runtime()
                    .spawn(async move {
                        refresh_legacy_provider_token_once_pinned_with_policy(
                            &client_task,
                            expected_epoch,
                            &base_tok,
                            &tok_task,
                            &sub_task,
                            model_task.as_deref(),
                            allow_cloud_oauth_sync,
                        )
                        .await
                    })
                    .await;
            }
        })
        .detach();
    }

    fn spawn_magpie_state_mutation<F>(
        &mut self,
        zh_ok: &'static str,
        en_ok: &'static str,
        close_editor_on_ok: bool,
        fut_fn: impl FnOnce(std::sync::Arc<gpui_telegram_client::TelegramClient>, String, u64) -> F
        + 'static,
        cx: &mut Context<Self>,
    ) where
        F: Future<Output = Result<MagpieStateDto, String>> + 'static,
    {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let client = fence.client.clone();
        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let res = fut_fn(client, token, expected_epoch).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok(state) => {
                        let status_msg = tr_str(&lang, zh_ok, en_ok).to_string();
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    if close_editor_on_ok {
                                        view.editor_open = false;
                                        view.active_field =
                                            crate::views::settings::sections::AiProviderField::None;
                                    }
                                    view.set_status(Some(status_msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.apply_magpie_state_to_views(state, cx);
                        shell.show_non_chat_toast(status_msg, 2400, cx);
                        shell.refresh_tasks_and_mcp(cx);
                    }
                    Err(err) => {
                        let msg = format!("{}: {err}", tr_str(&lang, "操作失败", "Action failed"));
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.refresh_magpie_state(cx);
                        shell.sync_model_picker_to_stage(cx);
                        shell.show_non_chat_toast(msg, 2800, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn run_magpie_subscription_scan(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();
        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let scan_base = base_url.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let client_task = client.clone();
            let Ok(Some((server_scan_count, outcome, subs_res, state_opt))) = client
                .runtime()
                .spawn(async move {
                    let mut local_items = tokio::task::spawn_blocking(move || {
                        discover_local_subscriptions_for_server(&scan_base)
                    })
                    .await
                    .unwrap_or_default();
                    if client_task
                        .ensure_pinned_session(expected_epoch, &tok_task)
                        .is_err()
                    {
                        return None;
                    }
                    if let Ok(cat) = fetch_live_models_catalog_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        true,
                    )
                    .await
                    {
                        enrich_items_with_live_catalog(&mut local_items, &cat);
                    }

                    if client_task
                        .ensure_pinned_session(expected_epoch, &tok_task)
                        .is_err()
                    {
                        return None;
                    }
                    let is_local_server = fabushi_harness::gateway::is_loopback_server_url(&base_tok);
                    let server_scan_count = if is_local_server {
                        client_task
                            .hermes_magpie_scan_subscriptions_with_token(&tok_task, expected_epoch)
                            .await
                            .map(|r| {
                                r.subscriptions
                                    .iter()
                                    .filter(|s| s.active && s.is_selectable())
                                    .count()
                            })
                            .unwrap_or(0)
                    } else {
                        0
                    };

                    let outcome = sync_local_subscriptions_to_server_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        local_items,
                        true,
                    )
                    .await
                    .ok()?;
                    let subs_res =
                        http_fetch_subscriptions(&client_task, expected_epoch, &base_tok, &tok_task)
                            .await;
                    let state_opt = match outcome.state {
                        Some(ref st) => Some(st.clone()),
                        None => client_task
                            .hermes_magpie_state_with_token(&tok_task, expected_epoch)
                            .await
                            .ok(),
                    };
                    Some((server_scan_count, outcome, subs_res, state_opt))
                })
                .await
            else {
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let local_usable = outcome
                    .local_items
                    .iter()
                    .filter(|s| {
                        s.account.active
                            && outcome
                                .local_health
                                .get(&s.account.id)
                                .is_none_or(|h| h.usable)
                    })
                    .count();
                let local_unavailable = outcome
                    .local_items
                    .iter()
                    .filter(|s| {
                        outcome
                            .local_health
                            .get(&s.account.id)
                            .is_some_and(|h| !h.usable)
                    })
                    .count();
                let total_found = local_usable.max(server_scan_count);
                shell.magpie_local.discovered_items = outcome.local_items;
                shell.magpie_local.discovered_health = outcome.local_health;

                let lang = shell.active_lang_id().to_string();
                let toast = if let Some(ref act_id) = outcome.auto_activated_id {
                    let display = outcome
                        .auto_activated_label
                        .as_deref()
                        .unwrap_or(act_id.as_str());
                    if lang.starts_with("zh") {
                        format!("扫描完成：发现 {total_found} 个可用本机凭据，已自动激活「{display}」")
                    } else {
                        format!("Scan complete: found {total_found} usable local credential(s), auto-activated \"{display}\"")
                    }
                } else if total_found > 0 {
                    if lang.starts_with("zh") {
                        format!("扫描完成：检测到 {total_found} 个可用本机 AI 订阅凭据")
                    } else {
                        format!("Scan complete: detected {total_found} usable local AI credential(s)")
                    }
                } else if local_unavailable > 0 {
                    if lang.starts_with("zh") {
                        format!(
                            "扫描完成：检测到 {local_unavailable} 个本机凭据但均已失效/不可用，请重新登录或切换其他服务商"
                        )
                    } else {
                        format!(
                            "Scan complete: {local_unavailable} local credential(s) found but expired/invalid — please re-login or choose another provider"
                        )
                    }
                } else if let Some(ref warn) = outcome.warning {
                    format!("Subscription sync warning: {warn}")
                } else {
                    tr_str(
                        &lang,
                        "扫描完成：未发现已登录的本地凭据，请在下方选择供应商预设",
                        "Scan complete: no active local credentials found — select a provider preset below",
                    )
                    .to_string()
                };

                if let Some(state) = state_opt {
                    let subs = subs_res.ok();
                    shell.apply_magpie_state_and_subscriptions_to_views(state, subs, cx);
                } else {
                    shell.sync_local_health_to_fabushi();
                }
                if let Some(act_id) = outcome.auto_activated_id {
                    if outcome.used_legacy_fallback {
                        shell.schedule_legacy_token_keepalive(
                            act_id,
                            outcome.auto_activated_model,
                            cx,
                        );
                    }
                }
                shell.settings_router.update(cx, |sr, scx| {
                    if let Some(ref ap) = sr.settings_ai_providers {
                        ap.update(scx, |view, vcx| {
                            if total_found == 0 && local_unavailable > 0 {
                                view.set_status(None, Some(toast.clone()));
                            } else {
                                view.set_status(Some(toast.clone()), None);
                            }
                            vcx.notify();
                        });
                    }
                });
                shell.show_non_chat_toast(toast, 3000, cx);
                shell.probe_provider_runtimes_and_sync(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Activates a discovered local AI subscription as the primary provider.
    pub(crate) fn activate_subscription(
        &mut self,
        subscription_id: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();
        let sub_id = subscription_id.clone();
        let req_model = model.clone();
        let cached_local = self.magpie_local.discovered_items.clone();
        let allow_cloud_oauth_sync = self.preferences.allow_cloud_oauth_sync;

        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let client_task = client.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let sub_task = sub_id.clone();
            let Ok(Some((act_res, subs_res))) = client
                .runtime()
                .spawn(async move {
                    if client_task
                        .ensure_pinned_session(expected_epoch, &tok_task)
                        .is_err()
                    {
                        return None;
                    }
                    let act_res = activate_subscription_with_local_fallback_pinned_with_policy(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        &sub_task,
                        req_model.as_deref(),
                        &cached_local,
                        allow_cloud_oauth_sync,
                    )
                    .await;
                    let subs_res = http_fetch_subscriptions(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                    )
                    .await;
                    Some((act_res, subs_res))
                })
                .await
            else {
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let lang = shell.active_lang_id().to_string();
                match act_res {
                    Ok(resp) => {
                        let activated_pid = resp.active_provider_id.clone();
                        let activated_model = resp.active_model.clone();
                        shell.magpie_local.active_local_provider_id = Some(activated_pid.clone());
                        shell.magpie_local.active_local_model =
                            (!activated_model.trim().is_empty()).then(|| activated_model.clone());
                        shell.magpie_local.provider_prefs.active_subscription_id =
                            Some(activated_pid.clone());
                        shell.magpie_local.provider_prefs.active_model =
                            (!activated_model.trim().is_empty()).then(|| activated_model.clone());
                        let data_dir = shell.openbot_data_dir();
                        let _ = shell.magpie_local.provider_prefs.save(&data_dir);
                        shell.sync_local_fabushi_provider_preferences();
                        shell.refresh_live_provider_usage_rings(cx);

                        let display_name = shell
                            .magpie_local
                            .discovered_items
                            .iter()
                            .find(|i| i.account.id == activated_pid)
                            .map(|i| {
                                crate::views::app_shell::strip_legacy_gateway_brand(
                                    &i.account.label,
                                )
                            })
                            .or_else(|| {
                                resp.state.as_ref().and_then(|st| {
                                    st.providers
                                        .iter()
                                        .find(|p| p.provider_id == activated_pid)
                                        .map(|p| {
                                            crate::views::app_shell::strip_legacy_gateway_brand(
                                                &p.name,
                                            )
                                        })
                                })
                            })
                            .unwrap_or_else(|| activated_pid.clone());
                        let toast = if lang.starts_with("zh") {
                            format!(
                                "已成功激活「{}」为主要模型供应商 (模型: {})",
                                display_name, activated_model
                            )
                        } else {
                            format!(
                                "Activated \"{}\" as primary provider ({})",
                                display_name, activated_model
                            )
                        };
                        let state_to_apply = resp.state.unwrap_or_else(|| {
                            shell.magpie_local.latest_state.clone().unwrap_or_default()
                        });
                        let subs = subs_res.ok();
                        shell.apply_magpie_state_and_subscriptions_to_views(
                            state_to_apply,
                            subs,
                            cx,
                        );
                        if resp.used_legacy_fallback {
                            shell.schedule_legacy_token_keepalive(
                                activated_pid,
                                Some(activated_model),
                                cx,
                            );
                        }
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(Some(toast.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(toast, 2800, cx);
                        shell.refresh_tasks_and_mcp(cx);
                    }
                    Err(err) => {
                        let code = classify_provider_auth_error_code(&err);
                        shell.magpie_local.discovered_health.insert(
                            sub_id.clone(),
                            LocalSubscriptionHealth::unavailable(code, err.clone()),
                        );
                        shell.sync_local_health_to_fabushi();
                        let msg = format!(
                            "{}: {err}",
                            tr_str(&lang, "激活智能体失败", "Failed to activate AI agent")
                        );
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.refresh_magpie_state(cx);
                        shell.sync_model_picker_to_stage(cx);
                        shell.show_non_chat_toast(msg, 3000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn run_magpie_probe(
        &mut self,
        provider_id: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let client = fence.client.clone();
        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let req = MagpieProbeRequest {
                model,
                prompt: Some("Reply with OK".to_string()),
            };
            let res = client
                .hermes_magpie_probe_provider_with_token(
                    &token,
                    expected_epoch,
                    &provider_id,
                    Some(&req),
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok(probe) => {
                        let toast = if probe.ok {
                            format!("Probe OK ({} · {}ms)", probe.provider_id, probe.latency_ms)
                        } else {
                            format!(
                                "{}: {}",
                                tr_str(&lang, "连通性测试失败", "Probe failed"),
                                probe.error.as_deref().unwrap_or("error")
                            )
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.loading = false;
                                    view.probe_result = Some(probe.clone());
                                    vcx.notify();
                                });
                            }
                        });
                        shell.refresh_magpie_state(cx);
                        shell.show_non_chat_toast(toast, 2800, cx);
                    }
                    Err(e) => {
                        let msg = format!("Probe error: {e}");
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.refresh_magpie_state(cx);
                        shell.show_non_chat_toast(msg, 2800, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Live-fetches the latest models for a specific discovered subscription card from the
    /// upstream provider API + `models.dev`, updates the card immediately, and notifies the user.
    pub(crate) fn fetch_subscription_models_live(
        &mut self,
        subscription_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let cached = self.magpie_local.discovered_items.clone();
        let client = fence.client.clone();
        let target_id = subscription_id.clone();

        let fence_pre = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let tid_task = target_id.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let client_task = client.clone();
            let fetch_res = client
                .runtime()
                .spawn(async move {
                    let item_opt = cached
                        .into_iter()
                        .find(|i| i.account.id == tid_task)
                        .or_else(|| {
                            discover_local_subscriptions_for_server(&base_tok)
                                .into_iter()
                                .find(|i| i.account.id == tid_task)
                        });
                    if let Err(e) = client_task.ensure_pinned_session(expected_epoch, &tok_task) {
                        return Err(format!("Session changed before fetching models: {e}"));
                    }
                    match item_opt {
                        Some(item) => {
                            fetch_models_for_subscription_live_pinned(
                                &client_task,
                                expected_epoch,
                                &base_tok,
                                &tok_task,
                                &item,
                            )
                            .await
                        }
                        None => Err(format!("Subscription '{tid_task}' not found locally")),
                    }
                })
                .await
                .unwrap_or_else(|e| Err(format!("tokio join error: {e}")));

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let lang = shell.active_lang_id().to_string();
                match fetch_res {
                    Ok(outcome) => {
                        let count = outcome.models.len();
                        if let Some(entry) = shell
                            .magpie_local
                            .discovered_items
                            .iter_mut()
                            .find(|i| i.account.id == target_id)
                        {
                            entry.available_models = outcome.models.clone();
                        }
                        let active_pid = shell
                            .settings_router
                            .read(cx)
                            .settings_ai_providers
                            .as_ref()
                            .and_then(|ap| {
                                ap.read(cx)
                                    .state
                                    .as_ref()
                                    .map(|s| s.active_provider.clone())
                            });
                        let local_dtos = shell.magpie_local.cached_dtos(active_pid.as_deref());
                        let toast = if lang.starts_with("zh") {
                            format!("已从 {} 获取 {count} 个最新模型", outcome.source_label_zh)
                        } else {
                            format!(
                                "Fetched {count} live models from {}",
                                outcome.source_label_en
                            )
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.sync_local_subscriptions(local_dtos);
                                    view.set_status(Some(toast.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.sync_cached_ai_models_to_inspector(cx);
                        shell.show_non_chat_toast(toast, 2800, cx);
                    }
                    Err(err) => {
                        let msg = if lang.starts_with("zh") {
                            format!("获取模型失败: {err}")
                        } else {
                            format!("Failed to fetch models: {err}")
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(msg, 3000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Pushes active re-authentication and refresh-in-progress state to Settings, ConversationStage,
    /// and CreateManagedBotBoxPeers so every UI surface reflects live recovery progress.
    pub(crate) fn sync_provider_recovery_progress_to_views(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let reauth_pid = self
            .magpie_local
            .reauth_in_progress
            .as_ref()
            .map(|r| r.provider_id.clone());
        let reauth_msg = self.magpie_local.reauth_in_progress.as_ref().map(|r| {
            if is_zh {
                r.status_zh.clone()
            } else {
                r.status_en.clone()
            }
        });
        let refreshing_set = self.magpie_local.refreshing_provider_ids.clone();
        let refreshing_vec: Vec<String> = refreshing_set.iter().cloned().collect();

        let reauth_pid_settings = reauth_pid.clone();
        let reauth_msg_settings = reauth_msg.clone();
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    view.sync_recovery_progress(
                        reauth_pid_settings,
                        reauth_msg_settings,
                        refreshing_set,
                    );
                    vcx.notify();
                });
            }
        });

        let reauth_pid_stage = reauth_pid.clone();
        let refreshing_stage = refreshing_vec.clone();
        self.stage.update(cx, |st, stcx| {
            st.sync_provider_recovery_progress(reauth_pid_stage, refreshing_stage);
            stcx.notify();
        });

        if let Some(ref creator) = self.miniapps.create_bot_box.clone() {
            creator.update(cx, |b, bcx| {
                b.sync_provider_recovery_progress(reauth_pid, refreshing_vec);
                bcx.notify();
            });
        }
    }

    /// Opens Settings directly to `SettingsSectionType::AiProviders` focused on recovering `provider_id`.
    pub fn open_ai_provider_for_recovery(&mut self, provider_id: String, cx: &mut Context<Self>) {
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
        let pid = provider_id.trim().to_string();
        if !pid.is_empty() {
            self.settings_router.update(cx, |sr, scx| {
                if let Some(ref ap) = sr.settings_ai_providers {
                    ap.update(scx, |view, vcx| {
                        view.open_provider_for_recovery(&pid);
                        vcx.notify();
                    });
                }
            });
        }
        self.refresh_magpie_state(cx);
        self.probe_provider_runtimes_and_sync(cx);
    }

    /// Cancels any active interactive browser/CLI re-authentication session.
    pub fn cancel_provider_reauth(&mut self, cx: &mut Context<Self>) {
        let cancelled = self.magpie_local.cancel_active_reauth();
        self.sync_provider_recovery_progress_to_views(cx);
        if cancelled {
            let lang = self.active_lang_id().to_string();
            let msg = tr_str(&lang, "已取消重新登录", "Sign-in cancelled").to_string();
            self.settings_router.update(cx, |sr, scx| {
                if let Some(ref ap) = sr.settings_ai_providers {
                    ap.update(scx, |view, vcx| {
                        view.set_status(Some(msg.clone()), None);
                        vcx.notify();
                    });
                }
            });
            self.show_non_chat_toast(msg, 2200, cx);
        }
        cx.notify();
    }

    /// Adds an additional isolated account (`+ 添加账号`, up to 20 per provider, matching OpenBot's
    /// `ProviderAccounts`). When the provider already has at least one connected account, allocates
    /// a dedicated `a<16hex>` slot directory so existing credentials (e.g. `~/.codex/auth.json`)
    /// are preserved intact.
    pub fn add_provider_account(&mut self, provider_id: String, cx: &mut Context<Self>) {
        let kind_hint =
            crate::views::settings::sections::openbot_providers_catalog::builtin_provider_def(
                &provider_id,
            )
            .and_then(|d| d.subscription_kind_hint)
            .map(str::to_string);
        let canon =
            crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(
                &provider_id,
            )
            .unwrap_or(provider_id.as_str());
        let existing_count = self
            .magpie_local
            .discovered_items
            .iter()
            .filter(|i| {
                i.account.active
                    && self.magpie_local.is_local_item_usable(&i.account.id)
                    && crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(
                        i.account.kind.as_str(),
                    ) == Some(canon)
            })
            .count();
        if existing_count >= 20 {
            let lang = self.active_lang_id().to_string();
            let msg = tr_str(
                &lang,
                "每个服务商最多支持添加 20 个账号",
                "Up to 20 accounts are supported per provider",
            )
            .to_string();
            self.show_non_chat_toast(msg, 2800, cx);
            return;
        }
        // Only allocate an isolated slot when at least 1 account already exists for this provider;
        // the very first sign-in populates the canonical default home (`~/.codex`, `~/.claude`, ...).
        let create_isolated = existing_count > 0;
        self.reauthenticate_provider_or_subscription_in_mode(
            provider_id,
            kind_hint,
            create_isolated,
            cx,
        );
    }

    /// Removes an app-managed isolated account (`*_acct:<slot>`) and immediately refreshes all views.
    pub fn remove_provider_account(
        &mut self,
        _provider_id: String,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let acct_id = account_id.trim().to_string();
        if acct_id.is_empty() {
            return;
        }
        let acct_task = acct_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .runtime()
                .spawn(async move {
                    let removed = tokio::task::spawn_blocking(move || {
                        remove_isolated_account_slot(&acct_task)
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Remove account task failed: {e}")))?;
                    let all_local_items =
                        tokio::task::spawn_blocking(discover_all_local_subscriptions_in_home)
                            .await
                            .unwrap_or_default();
                    let all_local_health = verify_discovered_subscriptions(&all_local_items).await;
                    Ok::<_, String>((removed, all_local_items, all_local_health))
                })
                .await
                .unwrap_or_else(|e| Err(format!("Remove account failed: {e}")));

            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok((removed, all_local_items, all_local_health)) => {
                        if let Some(ref host) = shell.bot_browser.local_fabushi {
                            let uid_str = shell.session_sync.user_id.map(|u| u.to_string());
                            hydrate_local_subscriptions_into_fabushi_for_user(
                                host,
                                &all_local_items,
                                uid_str.as_deref(),
                            );
                            apply_local_subscription_health_to_fabushi_for_user(
                                host,
                                &all_local_health,
                                uid_str.as_deref(),
                            );
                            host.sync_all_providers();
                        }
                        let usable_local_items: Vec<_> = all_local_items
                            .iter()
                            .filter(|item| {
                                item.account.active
                                    && all_local_health
                                        .get(&item.account.id)
                                        .is_none_or(|h| h.usable)
                            })
                            .cloned()
                            .collect();
                        shell.magpie_local.discovered_items = usable_local_items;
                        shell.magpie_local.discovered_health = all_local_health;

                        if shell.magpie_local.active_local_provider_id.as_deref()
                            == Some(acct_id.as_str())
                        {
                            shell.magpie_local.active_local_provider_id = None;
                            shell.magpie_local.active_local_model = None;
                        }
                        if shell
                            .magpie_local
                            .provider_prefs
                            .active_subscription_id
                            .as_deref()
                            == Some(acct_id.as_str())
                        {
                            shell.magpie_local.provider_prefs.active_subscription_id = None;
                            shell.magpie_local.provider_prefs.active_model = None;
                            let data_dir = shell.openbot_data_dir();
                            let _ = shell.magpie_local.provider_prefs.save(&data_dir);
                        }
                        let next_state =
                            shell.magpie_local.latest_state.clone().unwrap_or_default();
                        shell.apply_magpie_state_and_subscriptions_to_views(next_state, None, cx);
                        shell.refresh_live_provider_usage_rings(cx);
                        let msg = if removed {
                            tr_str(&lang, "已移除该账号", "Removed account").to_string()
                        } else {
                            tr_str(
                                &lang,
                                "该账号不可移除（请在本机 CLI 中登出）",
                                "This account cannot be removed here",
                            )
                            .to_string()
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(Some(msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(msg, 2400, cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Launches interactive browser OAuth2 PKCE or managed CLI re-login for a subscription provider
    /// (Codex/ChatGPT, Google Vertex AI, Claude Code, GitHub Copilot, Gemini), then automatically
    /// re-discovers credentials, verifies live availability, hydrates local Fabushi, and activates it.
    pub fn reauthenticate_provider_or_subscription(
        &mut self,
        provider_id: String,
        kind_hint: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.reauthenticate_provider_or_subscription_in_mode(provider_id, kind_hint, false, cx);
    }

    fn reauthenticate_provider_or_subscription_in_mode(
        &mut self,
        provider_id: String,
        kind_hint: Option<String>,
        create_isolated_slot: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = infer_subscription_kind(&provider_id, kind_hint.as_deref()) else {
            self.open_ai_provider_for_recovery(provider_id, cx);
            return;
        };
        if kind == SubscriptionKind::FabushiCloud {
            self.activate_fabushi_cloud_zero_setup(None, cx);
            return;
        }
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let Some(home) = resolve_local_home_dir() else {
            let lang = self.active_lang_id().to_string();
            self.show_non_chat_toast(
                tr_str(
                    &lang,
                    "无法定位用户主目录，请在终端完成登录后点击「刷新激活」",
                    "Cannot resolve home directory — sign in via terminal then click Refresh",
                )
                .to_string(),
                3000,
                cx,
            );
            return;
        };

        // Determine whether to allocate a fresh isolated slot (`+ 添加账号`), reuse an existing
        // isolated slot (`codex_acct:<slot>`), or sign into the canonical default home directory.
        let (isolated_dir, effective_target_id, created_slot_dir_for_cleanup) =
            if create_isolated_slot {
                let canon_key = match kind {
                    SubscriptionKind::CodexChatGpt => "codex",
                    SubscriptionKind::ClaudeCode => "claude",
                    SubscriptionKind::GrokSuperGrok => "grok",
                    SubscriptionKind::Antigravity => "antigravity",
                    SubscriptionKind::GeminiCodeAssist => "gemini",
                    _ => "",
                };
                if canon_key.is_empty() {
                    (None, provider_id.clone(), None)
                } else {
                    match allocate_isolated_account_slot(canon_key) {
                        Ok((slot_account_id, _slot_name, slot_dir)) => {
                            (Some(slot_dir.clone()), slot_account_id, Some(slot_dir))
                        }
                        Err(err) => {
                            self.show_non_chat_toast(err, 3200, cx);
                            return;
                        }
                    }
                }
            } else if let Some(existing_slot_dir) = isolated_slot_dir_for_account_id(&provider_id) {
                (Some(existing_slot_dir), provider_id.clone(), None)
            } else {
                (None, provider_id.clone(), None)
            };

        let display_name = match kind {
            SubscriptionKind::CodexChatGpt => "ChatGPT / Codex",
            SubscriptionKind::GoogleVertex => "Google Vertex AI",
            SubscriptionKind::ClaudeCode => "Claude Code",
            SubscriptionKind::GitHubCopilot => "GitHub Copilot",
            SubscriptionKind::GeminiCodeAssist => "Gemini Code Assist",
            SubscriptionKind::Antigravity => "Antigravity",
            SubscriptionKind::GrokSuperGrok => "SuperGrok",
            SubscriptionKind::FabushiCloud => "Fabushi Cloud",
            SubscriptionKind::OpenCodeGo => "OpenCode Go",
        }
        .to_string();

        let _ = self.magpie_local.cancel_active_reauth();
        self.magpie_local.reauth_generation = self.magpie_local.reauth_generation.wrapping_add(1);
        let reauth_gen = self.magpie_local.reauth_generation;
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

        let status_zh = if create_isolated_slot {
            format!("正在浏览器中登录新的 {display_name} 账号，完成授权后将自动添加到账号列表…")
        } else {
            format!("正在浏览器中登录 {display_name}，完成授权后将自动刷新并激活…")
        };
        let status_en = if create_isolated_slot {
            format!("Waiting for new {display_name} account sign-in in your browser…")
        } else {
            format!(
                "Waiting for {display_name} sign-in in your browser — will auto-verify and activate…"
            )
        };
        self.magpie_local.reauth_in_progress = Some(ActiveProviderReauth {
            provider_id: effective_target_id.clone(),
            display_name: display_name.clone(),
            status_zh: status_zh.clone(),
            status_en: status_en.clone(),
            generation: reauth_gen,
            cancel_tx,
        });
        self.sync_provider_recovery_progress_to_views(cx);

        let lang = self.active_lang_id().to_string();
        let start_toast = if lang.starts_with("zh") {
            status_zh.clone()
        } else {
            status_en.clone()
        };
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    view.set_status(Some(start_toast.clone()), None);
                    vcx.notify();
                });
            }
        });
        self.show_non_chat_toast(start_toast, 3000, cx);

        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();
        let target_pid = effective_target_id.clone();
        let data_dir = self.openbot_data_dir();
        let fence_pre = fence.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                if let Some(ref cleanup_dir) = created_slot_dir_for_cleanup {
                    let _ = std::fs::remove_dir_all(cleanup_dir);
                }
                return;
            }
            let client_task = client.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let pid_task = target_pid.clone();
            let cleanup_dir_task = created_slot_dir_for_cleanup.clone();
            let Ok(reauth_res) = client
                .runtime()
                .spawn(async move {
                    let login_res = run_interactive_subscription_reauth_in_dir(
                        kind,
                        &home,
                        isolated_dir.as_deref(),
                        Some(&data_dir),
                        cancel_rx,
                    )
                    .await;
                    let login_ok = match login_res {
                        Ok(ok) => ok,
                        Err(err) => {
                            if let Some(ref cleanup_dir) = cleanup_dir_task {
                                let _ = std::fs::remove_dir_all(cleanup_dir);
                            }
                            return Err(err);
                        }
                    };
                    // Discover ALL local subscriptions (including isolated multi-account slots).
                    let all_local_items = tokio::task::spawn_blocking(
                        discover_all_local_subscriptions_in_home,
                    )
                    .await
                    .unwrap_or_default();

                    // If we allocated a new isolated slot and `dedup_syncable_items` collapsed it
                    // into an already-existing identical account (same email + same workspace),
                    // remove the redundant directory so no orphan slot remains on disk.
                    let mut was_duplicate_account = false;
                    if let Some(ref cleanup_dir) = cleanup_dir_task {
                        if !all_local_items.iter().any(|i| i.account.id == pid_task) {
                            let _ = std::fs::remove_dir_all(cleanup_dir);
                            was_duplicate_account = true;
                        }
                    }

                    let all_local_health = verify_discovered_subscriptions(&all_local_items).await;
                    let refresh_res = refresh_and_activate_provider_or_subscription_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        &pid_task,
                        Some(kind),
                        None,
                    )
                    .await;
                    let subs_res = http_fetch_subscriptions(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                    )
                    .await
                    .ok();
                    let fallback_state = if refresh_res
                        .as_ref()
                        .ok()
                        .and_then(|o| o.state.as_ref())
                        .is_none()
                    {
                        client_task
                            .hermes_magpie_state_with_token(&tok_task, expected_epoch)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    Ok::<_, ReauthError>((
                        login_ok,
                        was_duplicate_account,
                        all_local_items,
                        all_local_health,
                        refresh_res,
                        subs_res,
                        fallback_state,
                    ))
                })
                .await
            else {
                let _ = weak.update(app, |shell, cx| {
                    if shell
                        .magpie_local
                        .reauth_in_progress
                        .as_ref()
                        .is_some_and(|r| r.generation == reauth_gen)
                    {
                        shell.magpie_local.reauth_in_progress = None;
                        shell.sync_provider_recovery_progress_to_views(cx);
                    }
                });
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let is_current_gen = shell
                    .magpie_local
                    .reauth_in_progress
                    .as_ref()
                    .is_some_and(|r| r.generation == reauth_gen);
                if is_current_gen {
                    shell.magpie_local.reauth_in_progress = None;
                }

                let lang = shell.active_lang_id().to_string();
                let is_zh = lang.starts_with("zh");
                match reauth_res {
                    Ok((
                        login_ok,
                        was_duplicate_account,
                        all_local_items,
                        all_local_health,
                        refresh_res,
                        subs_opt,
                        fallback_state,
                    )) => {
                        // Immediately hydrate local Fabushi with fresh local credentials (including Codex/Claude & isolated slots).
                        if let Some(ref host) = shell.bot_browser.local_fabushi {
                            let uid_str = shell.session_sync.user_id.map(|u| u.to_string());
                            hydrate_local_subscriptions_into_fabushi_for_user(
                                host,
                                &all_local_items,
                                uid_str.as_deref(),
                            );
                            apply_local_subscription_health_to_fabushi_for_user(
                                host,
                                &all_local_health,
                                uid_str.as_deref(),
                            );
                            host.sync_all_providers();
                            host.refresh_http_clients(uid_str.as_deref());
                        }

                        // Retain only verified usable local accounts after sign-in.
                        let usable_local_items: Vec<_> = all_local_items
                            .iter()
                            .filter(|item| {
                                item.account.active
                                    && all_local_health
                                        .get(&item.account.id)
                                        .is_none_or(|h| h.usable)
                            })
                            .cloned()
                            .collect();
                        let matched_usable = usable_local_items
                            .iter()
                            .find(|item| item.account.id == effective_target_id)
                            .or_else(|| {
                                usable_local_items
                                    .iter()
                                    .find(|item| item.account.kind == kind)
                            })
                            .cloned();

                        // Persist newly signed-in / added account as the preferred active local provider
                        // so `reconcile_magpie_state_with_local_providers` immediately selects it.
                        if let Some(ref m) = matched_usable {
                            shell.magpie_local.active_local_provider_id =
                                Some(m.account.id.clone());
                            shell.magpie_local.provider_prefs.active_subscription_id =
                                Some(m.account.id.clone());
                            let data_dir = shell.openbot_data_dir();
                            let _ = shell.magpie_local.provider_prefs.save(&data_dir);
                            shell.sync_local_fabushi_provider_preferences();
                        }

                        let friendly_acct_name = matched_usable
                            .as_ref()
                            .and_then(|m| m.account.email.clone())
                            .unwrap_or_else(|| display_name.clone());

                        let (status_ok, status_err) = match refresh_res {
                            Ok(outcome) => {
                                shell.magpie_local.discovered_items = usable_local_items.clone();
                                shell.magpie_local.discovered_health = outcome.local_health;
                                for (k, v) in &all_local_health {
                                    if v.usable {
                                        shell
                                            .magpie_local
                                            .discovered_health
                                            .insert(k.clone(), v.clone());
                                    }
                                }
                                let next_state = outcome
                                    .state
                                    .or(fallback_state)
                                    .or_else(|| shell.magpie_local.latest_state.clone())
                                    .unwrap_or_default();
                                shell.apply_magpie_state_and_subscriptions_to_views(
                                    next_state, subs_opt, cx,
                                );

                                if outcome.usable && outcome.activated {
                                    if outcome.used_legacy_fallback {
                                        shell.schedule_legacy_token_keepalive(
                                            outcome.provider_id.clone(),
                                            outcome.active_model.clone(),
                                            cx,
                                        );
                                    }
                                    let mdl_suffix = outcome
                                        .active_model
                                        .as_deref()
                                        .map(|m| format!(" ({m})"))
                                        .unwrap_or_default();
                                    let ok_msg = if create_isolated_slot && was_duplicate_account {
                                        if is_zh {
                                            format!("账号「{friendly_acct_name}」已存在，已刷新其凭据")
                                        } else {
                                            format!("Account \"{friendly_acct_name}\" already exists — credentials refreshed")
                                        }
                                    } else if create_isolated_slot {
                                        if is_zh {
                                            format!("已添加账号「{friendly_acct_name}」并设为当前{mdl_suffix}")
                                        } else {
                                            format!("Added account \"{friendly_acct_name}\"{mdl_suffix}")
                                        }
                                    } else if is_zh {
                                        format!("登录成功，已自动激活「{friendly_acct_name}」{mdl_suffix}")
                                    } else {
                                        format!("Signed in & activated \"{friendly_acct_name}\"{mdl_suffix}")
                                    };
                                    (Some(ok_msg), None)
                                } else if matched_usable.is_some() {
                                    let ok_msg = if create_isolated_slot && !was_duplicate_account {
                                        if is_zh {
                                            format!("已添加账号「{friendly_acct_name}」")
                                        } else {
                                            format!("Added account \"{friendly_acct_name}\"")
                                        }
                                    } else if is_zh {
                                        format!("{}，本机服务已就绪", login_ok.detail_zh)
                                    } else {
                                        format!("{}, ready locally", login_ok.detail_en)
                                    };
                                    (Some(ok_msg), None)
                                } else {
                                    let reason = outcome.unavailable_reason.unwrap_or_else(|| {
                                        tr_str(
                                            &lang,
                                            "重新登录后校验仍未通过，请点击「刷新激活」重试",
                                            "Verification still failed after sign-in — click Refresh to retry",
                                        )
                                        .to_string()
                                    });
                                    (None, Some(reason))
                                }
                            }
                            Err(err) => {
                                shell.magpie_local.discovered_items = usable_local_items.clone();
                                shell.magpie_local.discovered_health = all_local_health.clone();
                                let next_state = fallback_state
                                    .or_else(|| shell.magpie_local.latest_state.clone())
                                    .unwrap_or_default();
                                shell.apply_magpie_state_and_subscriptions_to_views(
                                    next_state, subs_opt, cx,
                                );
                                if matched_usable.is_some() {
                                    let ok_msg = if create_isolated_slot && !was_duplicate_account {
                                        if is_zh {
                                            format!("已添加账号「{friendly_acct_name}」")
                                        } else {
                                            format!("Added account \"{friendly_acct_name}\"")
                                        }
                                    } else if is_zh {
                                        format!("{}，本机凭据已更新并激活", login_ok.detail_zh)
                                    } else {
                                        format!("{}, local credentials updated", login_ok.detail_en)
                                    };
                                    (Some(ok_msg), None)
                                } else {
                                    let err_msg = if is_zh {
                                        format!("登录已完成，但同步激活失败：{err}")
                                    } else {
                                        format!("Sign-in succeeded, but activation failed: {err}")
                                    };
                                    (None, Some(err_msg))
                                }
                            }
                        };

                        let toast_msg = status_ok
                            .clone()
                            .or_else(|| status_err.clone())
                            .unwrap_or_default();
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(status_ok.clone(), status_err.clone());
                                    vcx.notify();
                                });
                            }
                        });
                        shell.sync_provider_recovery_progress_to_views(cx);
                        if !toast_msg.is_empty() {
                            shell.show_non_chat_toast(toast_msg, 3400, cx);
                        }
                        if status_ok.is_some() {
                            shell.refresh_tasks_and_mcp(cx);
                            shell.refresh_live_provider_usage_rings(cx);
                        }
                    }
                    Err(ReauthError::Cancelled) => {
                        let msg = tr_str(&lang, "已取消登录", "Sign-in cancelled").to_string();
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(Some(msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.sync_provider_recovery_progress_to_views(cx);
                        shell.show_non_chat_toast(msg, 2000, cx);
                    }
                    Err(ReauthError::CliNotInstalled {
                        binary,
                        command_hint,
                    }) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(command_hint.clone()));
                        let msg = if is_zh {
                            format!(
                                "未检测到 `{binary}` CLI，已复制命令 `{command_hint}`，请安装并在终端登录后点击「刷新激活」"
                            )
                        } else {
                            format!(
                                "`{binary}` CLI not found. Copied `{command_hint}` — install, sign in, then click Refresh"
                            )
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.sync_provider_recovery_progress_to_views(cx);
                        shell.show_non_chat_toast(msg, 4200, cx);
                    }
                    Err(other_err) => {
                        let cmd_suffix = cli_relogin_command_for_kind(kind)
                            .map(|c| format!(" (也可运行 `{c}` 后点击刷新)"))
                            .unwrap_or_default();
                        let msg = if is_zh {
                            format!("登录失败：{other_err}{cmd_suffix}")
                        } else {
                            format!("Sign-in failed: {other_err}")
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(msg.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.sync_provider_recovery_progress_to_views(cx);
                        shell.show_non_chat_toast(msg, 3800, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Force-refreshes credentials/connectivity for a provider or subscription, clears stale
    /// failure state when verified usable, and atomically activates it without app restart.
    pub fn refresh_and_activate_provider(
        &mut self,
        provider_id: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let pid = provider_id.trim().to_string();
        if pid.is_empty() {
            self.run_magpie_subscription_scan(cx);
            return;
        }
        let Some(fence) = magpie_fence(self) else {
            return;
        };
        let kind_hint = infer_subscription_kind(&pid, None);
        self.magpie_local
            .refreshing_provider_ids
            .insert(pid.clone());
        self.sync_provider_recovery_progress_to_views(cx);

        let token = fence.token.clone();
        let expected_epoch = fence.client_epoch;
        let base_url = fence.client.http_client.base_url.clone();
        let client = fence.client.clone();
        let req_model = model.clone();
        let fence_pre = fence.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence_pre.preflight_ui(&weak, app).await {
                return;
            }
            let client_task = client.clone();
            let base_tok = base_url.clone();
            let tok_task = token.clone();
            let pid_task = pid.clone();
            let Ok(task_res) = client
                .runtime()
                .spawn(async move {
                    let all_local_items = tokio::task::spawn_blocking(
                        discover_all_local_subscriptions_in_home,
                    )
                    .await
                    .unwrap_or_default();
                    let all_local_health = verify_discovered_subscriptions(&all_local_items).await;
                    let refresh_res = refresh_and_activate_provider_or_subscription_pinned(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                        &pid_task,
                        kind_hint,
                        req_model.as_deref(),
                    )
                    .await;
                    let subs_res = http_fetch_subscriptions(
                        &client_task,
                        expected_epoch,
                        &base_tok,
                        &tok_task,
                    )
                    .await
                    .ok();
                    let fallback_state = if refresh_res
                        .as_ref()
                        .ok()
                        .and_then(|o| o.state.as_ref())
                        .is_none()
                    {
                        client_task
                            .hermes_magpie_state_with_token(&tok_task, expected_epoch)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    (
                        all_local_items,
                        all_local_health,
                        refresh_res,
                        subs_res,
                        fallback_state,
                    )
                })
                .await
            else {
                let _ = weak.update(app, |shell, cx| {
                    shell.magpie_local.refreshing_provider_ids.remove(&pid);
                    shell.sync_provider_recovery_progress_to_views(cx);
                });
                return;
            };

            let _ = weak.update(app, |shell, cx| {
                shell.magpie_local.refreshing_provider_ids.remove(&pid);
                if !fence.is_valid(shell) {
                    return;
                }
                let (
                    all_local_items,
                    all_local_health,
                    refresh_res,
                    subs_opt,
                    fallback_state,
                ) = task_res;

                if let Some(ref host) = shell.bot_browser.local_fabushi {
                    let uid_str = shell.session_sync.user_id.map(|u| u.to_string());
                    hydrate_local_subscriptions_into_fabushi_for_user(
                        host,
                        &all_local_items,
                        uid_str.as_deref(),
                    );
                    apply_local_subscription_health_to_fabushi_for_user(
                        host,
                        &all_local_health,
                        uid_str.as_deref(),
                    );
                    host.sync_all_providers();
                    host.refresh_http_clients(uid_str.as_deref());
                }

                let lang = shell.active_lang_id().to_string();
                let is_zh = lang.starts_with("zh");
                let (status_ok, status_err) = match refresh_res {
                    Ok(outcome) => {
                        shell.magpie_local.discovered_items = outcome.local_items;
                        shell.magpie_local.discovered_health = outcome.local_health;
                        if let Some(state) = outcome.state.or(fallback_state) {
                            shell.apply_magpie_state_and_subscriptions_to_views(
                                state, subs_opt, cx,
                            );
                        } else {
                            shell.sync_local_health_to_fabushi();
                            shell.sync_local_fabushi_provider_preferences();
                        }
                        if outcome.usable {
                            if outcome.used_legacy_fallback {
                                shell.schedule_legacy_token_keepalive(
                                    outcome.provider_id.clone(),
                                    outcome.active_model.clone(),
                                    cx,
                                );
                            }
                            let mdl = outcome
                                .active_model
                                .as_deref()
                                .map(|m| format!(" ({m})"))
                                .unwrap_or_default();
                            let msg = if outcome.activated {
                                if is_zh {
                                    format!("刷新成功，已重新激活「{}」{mdl}", outcome.provider_id)
                                } else {
                                    format!("Refreshed & activated \"{}\"{mdl}", outcome.provider_id)
                                }
                            } else if is_zh {
                                format!("「{}」校验通过，现已可用", outcome.provider_id)
                            } else {
                                format!("\"{}\" verified usable", outcome.provider_id)
                            };
                            (Some(msg), None)
                        } else {
                            let reason = outcome.unavailable_reason.unwrap_or_else(|| {
                                tr_str(
                                    &lang,
                                    "凭据或连接仍不可用，请重新登录或检查配置",
                                    "Credentials or connection still unavailable — please re-login or check config",
                                )
                                .to_string()
                            });
                            let msg = if is_zh {
                                format!("刷新失败：{reason}")
                            } else {
                                format!("Refresh failed: {reason}")
                            };
                            (None, Some(msg))
                        }
                    }
                    Err(err) => {
                        if let Some(state) = fallback_state {
                            shell.apply_magpie_state_and_subscriptions_to_views(
                                state, subs_opt, cx,
                            );
                        }
                        // If local subscription matching `pid` is usable in local Fabushi even on remote server
                        let local_ok = all_local_items.iter().any(|item| {
                            (item.account.id == pid || kind_hint == Some(item.account.kind))
                                && all_local_health
                                    .get(&item.account.id)
                                    .is_none_or(|h| h.usable)
                        });
                        if local_ok {
                            let msg = if is_zh {
                                format!("本机「{pid}」凭据已刷新并就绪")
                            } else {
                                format!("Local \"{pid}\" credentials refreshed and ready")
                            };
                            (Some(msg), None)
                        } else {
                            let msg = if is_zh {
                                format!("刷新激活失败：{err}")
                            } else {
                                format!("Refresh & activate failed: {err}")
                            };
                            (None, Some(msg))
                        }
                    }
                };

                let toast = status_ok
                    .clone()
                    .or_else(|| status_err.clone())
                    .unwrap_or_default();
                shell.settings_router.update(cx, |sr, scx| {
                    if let Some(ref ap) = sr.settings_ai_providers {
                        ap.update(scx, |view, vcx| {
                            view.set_status(status_ok.clone(), status_err.clone());
                            vcx.notify();
                        });
                    }
                });
                shell.sync_provider_recovery_progress_to_views(cx);
                if !toast.is_empty() {
                    shell.show_non_chat_toast(toast, 3200, cx);
                }
                if status_ok.is_some() {
                    shell.refresh_tasks_and_mcp(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles events emitted by `SettingsAiProvidersSections` via `SettingsRouter`.
    pub fn handle_ai_providers_settings_event(
        &mut self,
        ev: &SettingsAiProvidersEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SettingsAiProvidersEvent::RefreshState => {
                self.refresh_magpie_state(cx);
                self.refresh_live_integrations_catalog(cx);
            }
            SettingsAiProvidersEvent::ScanSubscriptions => self.run_magpie_subscription_scan(cx),
            SettingsAiProvidersEvent::FetchSubscriptionModels(sub_id) => {
                self.fetch_subscription_models_live(sub_id.clone(), cx);
            }
            SettingsAiProvidersEvent::ActivateSubscription {
                subscription_id,
                model,
            } => {
                self.activate_subscription(subscription_id.clone(), model.clone(), cx);
            }
            SettingsAiProvidersEvent::ReauthenticateProvider {
                provider_id,
                kind_hint,
            } => {
                self.reauthenticate_provider_or_subscription(
                    provider_id.clone(),
                    kind_hint.clone(),
                    cx,
                );
            }
            SettingsAiProvidersEvent::CancelReauthenticate => {
                self.cancel_provider_reauth(cx);
            }
            SettingsAiProvidersEvent::RefreshAndActivateProvider { provider_id, model } => {
                self.refresh_and_activate_provider(provider_id.clone(), model.clone(), cx);
            }
            SettingsAiProvidersEvent::OpenExternalUrl(url) => {
                let lang = self.active_lang_id().to_string();
                if let Err(err) = open_external_url_in_system_browser(url) {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    let msg = if lang.starts_with("zh") {
                        format!("打开浏览器失败（已复制链接）：{err}")
                    } else {
                        format!("Failed to open browser (URL copied): {err}")
                    };
                    self.show_non_chat_toast(msg, 3000, cx);
                }
            }
            SettingsAiProvidersEvent::CopyText(txt) => {
                cx.write_to_clipboard(ClipboardItem::new_string(txt.clone()));
                self.show_non_chat_toast(
                    format!(
                        "{}: {txt}",
                        tr_str(self.active_lang_id(), "已复制", "Copied")
                    ),
                    2200,
                    cx,
                );
            }
            SettingsAiProvidersEvent::SaveProvider(req) => {
                let req = req.clone();
                self.spawn_magpie_state_mutation(
                    "AI 供应商已保存并激活",
                    "AI provider saved & activated",
                    true,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_save_provider_with_token(&tok, epoch, &req)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::DeleteProvider(pid) => {
                let pid = pid.clone();
                self.spawn_magpie_state_mutation(
                    "已移除供应商",
                    "Provider removed",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_delete_provider_with_token(&tok, epoch, &pid)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::ProbeProvider { provider_id, model } => {
                self.run_magpie_probe(provider_id.clone(), model.clone(), cx);
            }
            SettingsAiProvidersEvent::ToggleAllowLocalFallback(allow) => {
                let target_pid = self
                    .settings_router
                    .read(cx)
                    .settings_ai_providers
                    .as_ref()
                    .and_then(|ap| {
                        ap.read(cx)
                            .state
                            .as_ref()
                            .map(|s| s.active_provider.clone())
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "local_hermes".to_string());
                let req = MagpieSaveProviderRequest {
                    provider_id: Some(target_pid),
                    activate: false,
                    allow_local_fallback: Some(*allow),
                    ..Default::default()
                };
                self.spawn_magpie_state_mutation(
                    "本地回退策略已更新",
                    "Local fallback setting updated",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_save_provider_with_token(&tok, epoch, &req)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::SetRoutingStrategy(strategy) => {
                let req = MagpieGroupsRequest {
                    group: None,
                    routing_strategy: Some(strategy.clone()),
                };
                self.spawn_magpie_state_mutation(
                    "全局路由策略已更新",
                    "Routing strategy updated",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_upsert_group_with_token(&tok, epoch, &req)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::UpsertRoutingGroup(group) => {
                let req = MagpieGroupsRequest {
                    group: Some(group.clone()),
                    routing_strategy: None,
                };
                self.spawn_magpie_state_mutation(
                    "模型路由组已保存",
                    "Routing group saved",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_upsert_group_with_token(&tok, epoch, &req)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::DeleteRoutingGroup(gid) => {
                let gid = gid.clone();
                self.spawn_magpie_state_mutation(
                    "已删除模型路由组",
                    "Routing group deleted",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_delete_group_with_token(&tok, epoch, &gid)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::UpdateMasking(cfg) => {
                let cfg = cfg.clone();
                self.spawn_magpie_state_mutation(
                    "隐私脱敏规则已保存",
                    "Privacy masking updated",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_update_masking_with_token(&tok, epoch, &cfg)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::PreviewMasking(req) => {
                let Some(fence) = magpie_fence(self) else {
                    return;
                };
                let token = fence.token.clone();
                let expected_epoch = fence.client_epoch;
                let client = fence.client.clone();
                let req = req.clone();
                let fence_pre = fence.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence_pre.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = client
                        .hermes_magpie_preview_masking_with_token(&token, expected_epoch, &req)
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        if let Ok(preview) = res {
                            shell.settings_router.update(cx, |sr, scx| {
                                if let Some(ref ap) = sr.settings_ai_providers {
                                    ap.update(scx, |view, vcx| {
                                        view.masking_preview_result = Some(preview);
                                        vcx.notify();
                                    });
                                }
                            });
                        }
                    });
                })
                .detach();
            }
            SettingsAiProvidersEvent::ImportConfig(req) => {
                let req = req.clone();
                self.spawn_magpie_state_mutation(
                    "配置导入成功",
                    "AI provider config imported",
                    false,
                    move |c, tok, epoch| async move {
                        c.hermes_magpie_import_with_token(&tok, epoch, &req)
                            .await
                            .map(|r| r.state)
                            .map_err(|e| e.to_string())
                    },
                    cx,
                );
            }
            SettingsAiProvidersEvent::ProbeProviderRuntimes => {
                self.probe_provider_runtimes_and_sync(cx);
            }
            SettingsAiProvidersEvent::DownloadProviderRuntime { provider_id }
            | SettingsAiProvidersEvent::UpdateProviderRuntime { provider_id } => {
                self.start_provider_runtime_download(provider_id.clone(), cx);
            }
            SettingsAiProvidersEvent::CancelProviderRuntimeDownload { provider_id } => {
                let cancelled = self.magpie_local.cancel_runtime_download(provider_id);
                if cancelled {
                    let lang = self.active_lang_id().to_string();
                    self.show_non_chat_toast(
                        tr_str(&lang, "已取消运行时下载", "Runtime download cancelled").to_string(),
                        2200,
                        cx,
                    );
                }
                self.probe_provider_runtimes_and_sync(cx);
            }
            SettingsAiProvidersEvent::UpdateAllProviderRuntimes => {
                let targets: Vec<String> = self
                    .magpie_local
                    .runtime_probes
                    .values()
                    .filter(|p| {
                        p.has_update && self.magpie_local.provider_prefs.is_enabled(&p.provider_id)
                    })
                    .map(|p| p.provider_id.clone())
                    .collect();
                if targets.is_empty() {
                    self.probe_provider_runtimes_and_sync(cx);
                } else {
                    for pid in targets {
                        self.start_provider_runtime_download(pid, cx);
                    }
                }
            }
            SettingsAiProvidersEvent::RestartProviderRuntime { provider_id } => {
                let lang = self.active_lang_id().to_string();
                let pid = provider_id.clone();
                self.probe_provider_runtimes_and_sync(cx);
                self.run_magpie_subscription_scan(cx);
                self.refresh_live_provider_usage_rings(cx);
                let msg = if lang.starts_with("zh") {
                    format!("已重新检测并刷新 {pid} 运行时状态")
                } else {
                    format!("Restarted & re-probed {pid} runtime")
                };
                self.show_non_chat_toast(msg, 2400, cx);
            }
            SettingsAiProvidersEvent::RemoveProviderRuntime { provider_id } => {
                self.remove_provider_runtime(provider_id.clone(), cx);
            }
            SettingsAiProvidersEvent::AddProviderAccount { provider_id } => {
                self.add_provider_account(provider_id.clone(), cx);
            }
            SettingsAiProvidersEvent::RemoveProviderAccount {
                provider_id,
                account_id,
            } => {
                self.remove_provider_account(provider_id.clone(), account_id.clone(), cx);
            }
            SettingsAiProvidersEvent::SaveBuiltInProviderApiKey {
                provider_id,
                api_key,
            } => {
                let data_dir = self.openbot_data_dir();
                let pid = provider_id.trim().to_ascii_lowercase();
                let key = api_key.trim().to_string();
                if !key.is_empty() {
                    self.magpie_local
                        .provider_prefs
                        .provider_api_keys
                        .insert(pid.clone(), key.clone());
                    let _ = self.magpie_local.provider_prefs.save(&data_dir);
                    self.sync_openbot_provider_stores_to_views(cx);
                    let lang = self.active_lang_id().to_string();
                    let msg = if lang.starts_with("zh") {
                        format!("已在本机保存 {pid} API 密钥")
                    } else {
                        format!("Saved local API key for {pid}")
                    };
                    self.settings_router.update(cx, |sr, scx| {
                        if let Some(ref ap) = sr.settings_ai_providers {
                            ap.update(scx, |view, vcx| {
                                view.set_status(Some(msg.clone()), None);
                                vcx.notify();
                            });
                        }
                    });
                    self.show_non_chat_toast(msg, 2400, cx);
                }
            }
            SettingsAiProvidersEvent::RemoveBuiltInProviderApiKey { provider_id } => {
                let data_dir = self.openbot_data_dir();
                let pid = provider_id.trim().to_ascii_lowercase();
                self.magpie_local
                    .provider_prefs
                    .provider_api_keys
                    .remove(&pid);
                let _ = self.magpie_local.provider_prefs.save(&data_dir);
                self.sync_openbot_provider_stores_to_views(cx);
                let lang = self.active_lang_id().to_string();
                self.show_non_chat_toast(
                    tr_str(&lang, "已移除本机 API 密钥", "Removed local API key").to_string(),
                    2200,
                    cx,
                );
            }
            SettingsAiProvidersEvent::SetProviderModelVisible {
                provider_id,
                model_id,
                visible,
            } => {
                let data_dir = self.openbot_data_dir();
                self.magpie_local.model_visibility.set_model_visible(
                    provider_id,
                    model_id,
                    *visible,
                );
                let _ = self.magpie_local.model_visibility.save(&data_dir);
                self.sync_openbot_provider_stores_to_views(cx);
            }
            SettingsAiProvidersEvent::SetAllProviderModelsVisible {
                provider_id,
                model_ids,
                visible,
            } => {
                let data_dir = self.openbot_data_dir();
                if *visible {
                    self.magpie_local.model_visibility.show_all(provider_id);
                } else {
                    self.magpie_local
                        .model_visibility
                        .hide_all(provider_id, model_ids);
                }
                let _ = self.magpie_local.model_visibility.save(&data_dir);
                self.sync_openbot_provider_stores_to_views(cx);
            }
            SettingsAiProvidersEvent::ResetProviderModelsVisibility { provider_id } => {
                let data_dir = self.openbot_data_dir();
                self.magpie_local
                    .model_visibility
                    .reset_provider(provider_id);
                let _ = self.magpie_local.model_visibility.save(&data_dir);
                self.sync_openbot_provider_stores_to_views(cx);
            }
            SettingsAiProvidersEvent::SetDefaultBuiltInProvider { provider_id } => {
                let data_dir = self.openbot_data_dir();
                let pid = provider_id.trim().to_ascii_lowercase();
                if pid == "fabushi" {
                    self.activate_fabushi_cloud_zero_setup(None, cx);
                    return;
                }
                self.magpie_local.provider_prefs.default_provider = pid.clone();
                if pid == "custom" {
                    self.magpie_local.active_local_provider_id = None;
                    self.magpie_local.active_local_model = None;
                    self.magpie_local.provider_prefs.active_subscription_id = None;
                    self.magpie_local.provider_prefs.active_model = None;
                }
                let _ = self.magpie_local.provider_prefs.save(&data_dir);
                self.sync_local_fabushi_provider_preferences();
                self.sync_openbot_provider_stores_to_views(cx);
                // Also activate matching local subscription or custom provider when present
                if pid == "custom" {
                    if let Some(first_custom_id) = self
                        .magpie_local
                        .latest_state
                        .as_ref()
                        .and_then(|st| {
                            st.providers
                                .iter()
                                .find(|p| !p.is_subscription && p.provider_id != "local_hermes" && p.is_selectable())
                                .map(|p| p.provider_id.clone())
                        })
                    {
                        let req = MagpieSaveProviderRequest {
                            provider_id: Some(first_custom_id),
                            enabled: Some(true),
                            activate: true,
                            ..Default::default()
                        };
                        self.spawn_magpie_state_mutation(
                            "已切换默认服务商",
                            "Default provider updated",
                            false,
                            move |c, tok, epoch| async move {
                                c.hermes_magpie_save_provider_with_token(&tok, epoch, &req)
                                    .await
                                    .map(|r| r.state)
                                    .map_err(|e| e.to_string())
                            },
                            cx,
                        );
                    }
                } else if let Some(sub_id) = self
                    .magpie_local
                    .discovered_items
                    .iter()
                    .find(|i| {
                        let k = i.account.kind.as_str();
                        crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id(k) == Some(pid.as_str())
                            && self.magpie_local.is_local_item_usable(&i.account.id)
                    })
                    .map(|i| i.account.id.clone())
                {
                    self.activate_subscription(sub_id, None, cx);
                }
            }
            SettingsAiProvidersEvent::SetBuiltInProviderEnabled {
                provider_id,
                enabled,
            } => {
                let data_dir = self.openbot_data_dir();
                self.magpie_local
                    .provider_prefs
                    .set_enabled(provider_id, *enabled);
                let _ = self.magpie_local.provider_prefs.save(&data_dir);
                self.sync_local_fabushi_provider_preferences();
                self.sync_openbot_provider_stores_to_views(cx);
            }
            SettingsAiProvidersEvent::DiscoverCustomEndpointModels {
                base_url,
                api_key,
                api_mode,
            } => {
                self.discover_custom_endpoint_models_live(
                    base_url.clone(),
                    api_key.clone(),
                    api_mode.clone(),
                    cx,
                );
            }
            SettingsAiProvidersEvent::OpenBillingCenter => {
                self.navigate_settings_to(SettingsSectionType::Billing, cx);
                self.refresh_live_billing_center(cx);
            }
            SettingsAiProvidersEvent::SetAllowCloudOAuthSync(enabled) => {
                let enabled = *enabled;
                self.preferences.allow_cloud_oauth_sync = enabled;
                if !enabled
                    && self.preferences.cloud_hosting_credential_mode
                        == crate::app::preferences::CloudHostingCredentialMode::ExplicitOAuthOptIn
                {
                    self.preferences.cloud_hosting_credential_mode =
                        crate::app::preferences::CloudHostingCredentialMode::PlatformGateway;
                }
                let effective_mode = self.preferences.effective_cloud_hosting_credential_mode();
                let prefs_dir = self.preferences_dir.clone();
                let _ = crate::app::preferences::AppPreferences::update_file_in_dir(
                    &prefs_dir,
                    |prefs| {
                        prefs.allow_cloud_oauth_sync = enabled;
                        prefs.cloud_hosting_credential_mode = effective_mode;
                        Ok(((), true))
                    },
                );
                self.sync_openbot_provider_stores_to_views(cx);
                self.sync_active_bot_execution_hud_to_stage(cx);
                let lang = self.active_lang_id().to_string();
                let msg = if enabled {
                    tr_str(
                        &lang,
                        "已开启本机 OAuth 云端同步授权（请谨慎使用）",
                        "Cloud OAuth sync opt-in enabled",
                    )
                    .to_string()
                } else {
                    tr_str(
                        &lang,
                        "已关闭本机 OAuth 云端同步：凭据仅留存本机",
                        "Cloud OAuth sync disabled: credentials stay local-only",
                    )
                    .to_string()
                };
                self.show_non_chat_toast(msg, 2600, cx);
            }
            SettingsAiProvidersEvent::SetCloudHostingCredentialMode(mode) => {
                let mode = *mode;
                let effective_mode = if mode
                    == crate::app::preferences::CloudHostingCredentialMode::ExplicitOAuthOptIn
                    && !self.preferences.allow_cloud_oauth_sync
                {
                    crate::app::preferences::CloudHostingCredentialMode::PlatformGateway
                } else {
                    mode
                };
                self.preferences.cloud_hosting_credential_mode = effective_mode;
                let prefs_dir = self.preferences_dir.clone();
                let _ = crate::app::preferences::AppPreferences::update_file_in_dir(
                    &prefs_dir,
                    |prefs| {
                        prefs.cloud_hosting_credential_mode = effective_mode;
                        Ok(((), true))
                    },
                );
                self.sync_openbot_provider_stores_to_views(cx);
                self.sync_active_bot_execution_hud_to_stage(cx);
                let lang = self.active_lang_id().to_string();
                let msg = tr_str(
                    &lang,
                    "已更新云端托管凭证策略",
                    "Updated cloud hosting credential mode",
                )
                .to_string();
                self.show_non_chat_toast(msg, 2200, cx);
            }
            SettingsAiProvidersEvent::ActivateFabushiCloud => {
                self.activate_fabushi_cloud_zero_setup(None, cx);
            }
        }
    }

    /// Probes all 13 managed CLI runtimes on disk + loads local model visibility & provider prefs,
    /// then synchronizes them across Settings, Stage Model Picker, and Bot Creator, followed by
    /// a non-blocking live upstream release check (1:1 OpenBot `有可用更新` / `全部更新`).
    pub(crate) fn probe_provider_runtimes_and_sync(&mut self, cx: &mut Context<Self>) {
        let data_dir = self.openbot_data_dir();
        let client = self.client.clone();
        let client_live = client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let Ok((probes, vis, prefs)) = client
                .runtime()
                .spawn_blocking(move || {
                    let probes =
                        fabushi_harness::runtime_downloads::probe_all_provider_runtimes(&data_dir);
                    let vis =
                        fabushi_harness::runtime_downloads::ProviderModelVisibilityStore::load(
                            &data_dir,
                        );
                    let prefs = fabushi_harness::runtime_downloads::LocalProviderPrefsStore::load(
                        &data_dir,
                    );
                    (probes, vis, prefs)
                })
                .await
            else {
                return;
            };
            let probes_for_live = probes.clone();
            let _ = weak.update(app, |shell, cx| {
                // Preserve any active streaming download progress and previously discovered live updates
                for (pid, mut state) in probes {
                    let keep_downloading = shell
                        .magpie_local
                        .runtime_download_cancels
                        .contains_key(&pid);
                    if keep_downloading {
                        continue;
                    }
                    if let Some(prev) = shell.magpie_local.runtime_probes.get(&pid) {
                        if let (Some(inst), Some(prev_avail)) = (
                            state.installed_version.as_deref(),
                            prev.available_version.as_deref(),
                        ) {
                            if fabushi_harness::runtime_downloads::is_older_version(
                                inst, prev_avail,
                            ) && state.available_version.as_deref().is_none_or(|a| {
                                fabushi_harness::runtime_downloads::is_older_version(a, prev_avail)
                            }) {
                                state.available_version = Some(prev_avail.to_string());
                                state.has_update = true;
                            }
                        }
                    }
                    shell.magpie_local.runtime_probes.insert(pid, state);
                }
                shell.magpie_local.model_visibility = vis;
                if shell.magpie_local.active_local_provider_id.is_none() {
                    shell.magpie_local.active_local_provider_id =
                        prefs.active_subscription_id.clone();
                }
                if shell.magpie_local.active_local_model.is_none() {
                    shell.magpie_local.active_local_model = prefs.active_model.clone();
                }
                shell.magpie_local.provider_prefs = prefs;
                if let Some(latest) = shell.magpie_local.latest_state.clone() {
                    shell.apply_magpie_state_to_views(latest, cx);
                } else {
                    shell.sync_local_fabushi_provider_preferences();
                    shell.sync_openbot_provider_stores_to_views(cx);
                }
            });

            // Phase 2: non-blocking upstream release check for installed runtimes (mirrors OpenBot).
            let live_updates = client_live
                .runtime()
                .spawn(async move {
                    fabushi_harness::runtime_downloads::fetch_live_runtime_updates(&probes_for_live)
                        .await
                })
                .await
                .unwrap_or_default();
            if live_updates.is_empty() {
                return;
            }
            let _ = weak.update(app, |shell, cx| {
                let mut changed = false;
                for (pid, latest_ver) in live_updates {
                    if shell
                        .magpie_local
                        .runtime_download_cancels
                        .contains_key(&pid)
                    {
                        continue;
                    }
                    if let Some(entry) = shell.magpie_local.runtime_probes.get_mut(&pid) {
                        let is_newer = entry.installed_version.as_deref().is_some_and(|inst| {
                            fabushi_harness::runtime_downloads::is_older_version(inst, &latest_ver)
                        });
                        if is_newer
                            && (entry.available_version.as_deref() != Some(latest_ver.as_str())
                                || !entry.has_update)
                        {
                            entry.available_version = Some(latest_ver);
                            entry.has_update = true;
                            changed = true;
                        }
                    }
                }
                if changed {
                    shell.sync_openbot_provider_stores_to_views(cx);
                }
            });
        })
        .detach();
    }

    /// Pushes current `runtime_probes`, `model_visibility`, and `provider_prefs` into Settings,
    /// ConversationStage model picker, and Bot Creator model picker.
    pub(crate) fn sync_openbot_provider_stores_to_views(&mut self, cx: &mut Context<Self>) {
        let probes = self.magpie_local.runtime_probes.clone();
        let vis = self.magpie_local.model_visibility.clone();
        let prefs = self.magpie_local.provider_prefs.clone();
        let allow_cloud_oauth_sync = self.preferences.allow_cloud_oauth_sync;
        let cloud_cred_mode = self.preferences.effective_cloud_hosting_credential_mode();
        let is_remote_server =
            !fabushi_harness::gateway::is_loopback_server_url(&self.client.http_client.base_url);
        let vis_stage = vis.clone();
        let prefs_stage = prefs.clone();
        let vis_creator = vis.clone();
        let prefs_creator = prefs.clone();
        let latest_state = self.magpie_local.latest_state.clone();
        let server_subs = self.magpie_local.server_subscriptions.clone();
        let local_dtos = latest_state
            .as_ref()
            .map(|st| {
                self.magpie_local
                    .cached_dtos(Some(st.active_provider.as_str()))
            })
            .unwrap_or_else(|| self.magpie_local.cached_dtos(None));
        let detected_coding = self.coding_host.detected_providers.clone();

        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    view.sync_runtime_probes(probes);
                    view.sync_model_visibility(vis);
                    view.sync_provider_prefs(prefs);
                    view.sync_oauth_cloud_boundary_prefs(
                        allow_cloud_oauth_sync,
                        cloud_cred_mode,
                        is_remote_server,
                    );
                    vcx.notify();
                });
            }
        });
        self.stage.update(cx, |st, stcx| {
            st.model_picker
                .sync_visibility_and_prefs(&vis_stage, &prefs_stage);
            if let Some(ref state) = latest_state {
                st.sync_magpie_model_catalog(state, &server_subs, &local_dtos, &detected_coding);
            }
            stcx.notify();
        });
        if let Some(ref creator) = self.miniapps.create_bot_box.clone() {
            creator.update(cx, |b, bcx| {
                b.model_picker
                    .sync_visibility_and_prefs(&vis_creator, &prefs_creator);
                if let Some(ref state) = latest_state {
                    b.sync_magpie_catalog(state, &server_subs, &local_dtos);
                }
                bcx.notify();
            });
        }
        cx.notify();
    }

    /// Streams, SHA-256 verifies, extracts, and installs a managed OpenBot provider runtime.
    pub(crate) fn start_provider_runtime_download(
        &mut self,
        provider_id: String,
        cx: &mut Context<Self>,
    ) {
        let pid = provider_id.trim().to_ascii_lowercase();
        let _ = self.magpie_local.cancel_runtime_download(&pid);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        self.magpie_local
            .runtime_download_cancels
            .insert(pid.clone(), cancel_tx);

        // Immediately set UI state to Downloading (0%)
        let mut initial = self
            .magpie_local
            .runtime_probes
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| {
                fabushi_harness::runtime_downloads::probe_provider_runtime(
                    &self.openbot_data_dir(),
                    &pid,
                )
            });
        initial.phase = fabushi_harness::runtime_downloads::RuntimeInstallPhase::Downloading;
        initial.progress_percent = 0;
        initial.error = None;
        self.magpie_local
            .runtime_probes
            .insert(pid.clone(), initial.clone());
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref ap) = sr.settings_ai_providers {
                ap.update(scx, |view, vcx| {
                    view.update_runtime_probe(initial);
                    vcx.notify();
                });
            }
        });

        let data_dir = self.openbot_data_dir();
        let client = self.client.clone();
        let pid_task = pid.clone();
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<
            fabushi_harness::runtime_downloads::RuntimeDownloadProgress,
        >();

        let dl_handle = client.runtime().spawn(async move {
            fabushi_harness::runtime_downloads::download_and_install_provider_runtime(
                &data_dir,
                &pid_task,
                cancel_rx,
                move |p| {
                    let _ = prog_tx.send(p);
                },
            )
            .await
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(prog) = prog_rx.recv().await {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(entry) = shell.magpie_local.runtime_probes.get_mut(&prog.provider_id)
                    {
                        entry.phase = prog.phase;
                        entry.progress_percent = prog.percent;
                        entry.downloaded_bytes = prog.downloaded_bytes;
                        if prog.total_bytes > 0 {
                            entry.download_bytes = prog.total_bytes;
                        }
                        let snap = entry.clone();
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.update_runtime_probe(snap);
                                    vcx.notify();
                                });
                            }
                        });
                    }
                });
            }

            let res = dl_handle
                .await
                .unwrap_or_else(|e| Err(format!("Runtime download task failed: {e}")));
            let _ = weak.update(app, |shell, cx| {
                shell.magpie_local.runtime_download_cancels.remove(&pid);
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok(probed) => {
                        let ver = probed
                            .installed_version
                            .as_deref()
                            .map(|v| format!(" v{v}"))
                            .unwrap_or_default();
                        shell
                            .magpie_local
                            .runtime_probes
                            .insert(pid.clone(), probed.clone());
                        let msg = if lang.starts_with("zh") {
                            format!("{pid} 运行时{ver} 下载并安装完成")
                        } else {
                            format!("Installed {pid} runtime{ver}")
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.update_runtime_probe(probed);
                                    view.set_status(Some(msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(msg, 3000, cx);
                    }
                    Err(err) => {
                        let is_cancel = err.to_ascii_lowercase().contains("cancelled");
                        if let Some(entry) = shell.magpie_local.runtime_probes.get_mut(&pid) {
                            entry.phase = if is_cancel {
                                fabushi_harness::runtime_downloads::RuntimeInstallPhase::NotInstalled
                            } else {
                                fabushi_harness::runtime_downloads::RuntimeInstallPhase::Failed
                            };
                            entry.progress_percent = 0;
                            entry.error = (!is_cancel).then_some(err.clone());
                            let snap = entry.clone();
                            shell.settings_router.update(cx, |sr, scx| {
                                if let Some(ref ap) = sr.settings_ai_providers {
                                    ap.update(scx, |view, vcx| {
                                        view.update_runtime_probe(snap);
                                        if !is_cancel {
                                            view.set_status(None, Some(err.clone()));
                                        }
                                        vcx.notify();
                                    });
                                }
                            });
                        }
                        if !is_cancel {
                            shell.show_non_chat_toast(err, 3600, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Removes our app-managed downloaded runtime copy (`删除运行时`) and re-probes status.
    pub(crate) fn remove_provider_runtime(&mut self, provider_id: String, cx: &mut Context<Self>) {
        let pid = provider_id.trim().to_ascii_lowercase();
        let _ = self.magpie_local.cancel_runtime_download(&pid);
        let data_dir = self.openbot_data_dir();
        let client = self.client.clone();
        let pid_task = pid.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .runtime()
                .spawn_blocking(move || {
                    let removed =
                        fabushi_harness::runtime_downloads::remove_downloaded_provider_runtime(
                            &data_dir, &pid_task,
                        )?;
                    let probed = fabushi_harness::runtime_downloads::probe_provider_runtime(
                        &data_dir, &pid_task,
                    );
                    Ok::<_, String>((removed, probed))
                })
                .await
                .unwrap_or_else(|e| Err(format!("Remove runtime task failed: {e}")));
            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok((_, probed)) => {
                        shell
                            .magpie_local
                            .runtime_probes
                            .insert(pid.clone(), probed.clone());
                        let msg = if lang.starts_with("zh") {
                            format!("已删除 {pid} 本地运行时副本")
                        } else {
                            format!("Removed {pid} runtime download")
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.update_runtime_probe(probed);
                                    view.set_status(Some(msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(msg, 2600, cx);
                    }
                    Err(err) => {
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_status(None, Some(err.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Queries `GET {base_url}/models` for a custom API-key or local endpoint to populate live models.
    pub(crate) fn discover_custom_endpoint_models_live(
        &mut self,
        base_url: String,
        api_key: String,
        api_mode: String,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client
                .runtime()
                .spawn(async move {
                    let base = base_url.trim().trim_end_matches('/');
                    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
                        Some(Duration::from_secs(10)),
                        Some(Duration::from_secs(15)),
                    );
                    let is_gemini = api_mode.trim() == "gemini_generate_content";
                    let is_anthropic = api_mode.trim() == "anthropic_messages";
                    let url = if is_gemini {
                        if api_key.trim().is_empty() {
                            format!("{base}/models")
                        } else {
                            format!("{base}/models?key={}", api_key.trim())
                        }
                    } else if base.ends_with("/models") {
                        base.to_string()
                    } else {
                        format!("{base}/models")
                    };
                    let mut req = http.get(&url);
                    if !api_key.trim().is_empty() && !is_gemini {
                        if is_anthropic {
                            req = req
                                .header("x-api-key", api_key.trim())
                                .header("anthropic-version", "2023-06-01");
                        } else {
                            req = req.header(
                                reqwest::header::AUTHORIZATION,
                                format!("Bearer {}", api_key.trim()),
                            );
                        }
                    }
                    let resp = req
                        .send()
                        .await
                        .map_err(|e| format!("GET {url} failed: {e}"))?;
                    let status = resp.status();
                    if !status.is_success() {
                        return Err(format!("Endpoint returned HTTP {}", status.as_u16()));
                    }
                    let body: serde_json::Value = resp
                        .json()
                        .await
                        .map_err(|e| format!("Invalid JSON from /models: {e}"))?;
                    let mut ids = Vec::new();
                    let mut seen = std::collections::HashSet::new();
                    if let Some(arr) = body.get("data").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(id) = item
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                if seen.insert(id.to_ascii_lowercase()) {
                                    ids.push(id.to_string());
                                }
                            }
                        }
                    }
                    if ids.is_empty() {
                        if let Some(arr) = body.get("models").and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(raw) = item
                                    .get("name")
                                    .or_else(|| item.get("id"))
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    let cleaned = raw.strip_prefix("models/").unwrap_or(raw);
                                    if seen.insert(cleaned.to_ascii_lowercase()) {
                                        ids.push(cleaned.to_string());
                                    }
                                }
                            }
                        }
                    }
                    ids.sort();
                    Ok::<Vec<String>, String>(ids)
                })
                .await
                .unwrap_or_else(|e| Err(format!("Model discovery task failed: {e}")));

            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                match res {
                    Ok(models) => {
                        let count = models.len();
                        let msg = if lang.starts_with("zh") {
                            format!("已从端点获取到 {count} 个模型")
                        } else {
                            format!("Discovered {count} models from endpoint")
                        };
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.set_discovered_custom_models(models);
                                    view.set_status(Some(msg.clone()), None);
                                    vcx.notify();
                                });
                            }
                        });
                    }
                    Err(err) => {
                        shell.settings_router.update(cx, |sr, scx| {
                            if let Some(ref ap) = sr.settings_ai_providers {
                                ap.update(scx, |view, vcx| {
                                    view.discovering_custom_models = false;
                                    view.set_status(None, Some(err.clone()));
                                    vcx.notify();
                                });
                            }
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod sanitize_remote_magpie_state_tests {
    use super::*;
    use gpui_telegram_client::net::hermes_client::{MagpieProviderDto, MagpieSubscriptionDto};

    #[std::prelude::v1::test]
    fn sanitize_strips_cloud_and_loopback_subscriptions_but_keeps_custom_api_key_providers() {
        let raw = MagpieStateDto {
            active_provider: "codex:cloud-ghost".to_string(),
            active_model: "gpt-5".to_string(),
            subscriptions: vec![MagpieSubscriptionDto {
                id: "codex:cloud-ghost".to_string(),
                kind: "codex_chatgpt".to_string(),
                label: "ChatGPT (ghost)".to_string(),
                ..Default::default()
            }],
            providers: vec![
                MagpieProviderDto {
                    provider_id: "codex:cloud-ghost".to_string(),
                    name: "ChatGPT".to_string(),
                    is_subscription: true,
                    ..Default::default()
                },
                MagpieProviderDto {
                    provider_id: "google_vertex:adc".to_string(),
                    name: "Vertex".to_string(),
                    is_subscription: false,
                    ..Default::default()
                },
                MagpieProviderDto {
                    provider_id: "custom-deepseek".to_string(),
                    name: "DeepSeek Custom".to_string(),
                    is_subscription: false,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        for url in ["https://api.fabushi.ai", "http://127.0.0.1:8080"] {
            let clean = sanitize_remote_magpie_state(url, raw.clone());
            assert!(
                clean.subscriptions.is_empty(),
                "server subscriptions must be stripped for {url}"
            );
            assert_eq!(clean.providers.len(), 1);
            assert_eq!(clean.providers[0].provider_id, "custom-deepseek");
            assert!(
                clean.active_provider.is_empty(),
                "stripped cloud subscription active_provider must be cleared"
            );
            assert!(
                clean.active_model.is_empty(),
                "stripped cloud subscription active_model must be cleared"
            );
        }
    }

    #[std::prelude::v1::test]
    fn sanitize_and_reconcile_replaces_stale_cloud_gemini_with_local_chatgpt_model() {
        let remote_raw = MagpieStateDto {
            active_provider: "magpie_provider:google-vertex".to_string(),
            active_model: "gemini-2.5-flash".to_string(),
            needs_provider_selection: false,
            subscriptions: vec![MagpieSubscriptionDto {
                id: "google_vertex:other-machine@gmail.com".to_string(),
                kind: "google_vertex".to_string(),
                label: "Google Vertex AI".to_string(),
                active: true,
                default_model: Some("gemini-2.5-flash".to_string()),
                ..Default::default()
            }],
            providers: vec![MagpieProviderDto {
                provider_id: "magpie_provider:google-vertex".to_string(),
                name: "Google Vertex AI".to_string(),
                is_subscription: true,
                default_model: "gemini-2.5-flash".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut clean = sanitize_remote_magpie_state("http://34.46.77.133:8080", remote_raw);
        assert!(clean.active_provider.is_empty());
        assert!(clean.active_model.is_empty());

        let local_chatgpt = vec![SubscriptionAccountDto {
            id: "codex:user@example.com".to_string(),
            kind: "codex_chatgpt".to_string(),
            label: "ChatGPT".to_string(),
            models: vec![
                "gpt-6.2-sol".to_string(),
                "gpt-6.2-astra".to_string(),
                "gpt-6.1-terra".to_string(),
            ],
            active: true,
            usable: true,
            ..Default::default()
        }];

        // Reconciling against verified local ChatGPT selects ChatGPT + gpt-6.2-sol (never gemini-2.5-flash).
        reconcile_magpie_state_with_local_providers(
            &mut clean,
            &local_chatgpt,
            None,
            None,
            "codex",
        );
        assert_eq!(clean.active_provider, "codex:user@example.com");
        assert_eq!(clean.active_model, "gpt-6.2-sol");
        assert!(!clean.needs_provider_selection);

        // Explicit local user preference survives subsequent remote refreshes.
        let mut refreshed = sanitize_remote_magpie_state(
            "http://34.46.77.133:8080",
            MagpieStateDto {
                active_provider: "magpie_provider:google-vertex".to_string(),
                active_model: "gemini-2.5-flash".to_string(),
                ..Default::default()
            },
        );
        reconcile_magpie_state_with_local_providers(
            &mut refreshed,
            &local_chatgpt,
            Some("codex:user@example.com"),
            Some("gpt-6.2-astra"),
            "codex",
        );
        assert_eq!(refreshed.active_provider, "codex:user@example.com");
        assert_eq!(refreshed.active_model, "gpt-6.2-astra");
        assert!(!refreshed.needs_provider_selection);

        // With zero usable local or custom providers, needs_provider_selection becomes true and active_model is empty.
        let mut empty_machine = sanitize_remote_magpie_state(
            "http://34.46.77.133:8080",
            MagpieStateDto {
                active_provider: "magpie_provider:google-vertex".to_string(),
                active_model: "gemini-2.5-flash".to_string(),
                ..Default::default()
            },
        );
        reconcile_magpie_state_with_local_providers(&mut empty_machine, &[], None, None, "");
        assert!(empty_machine.needs_provider_selection);
        assert!(empty_machine.active_provider.is_empty());
        assert!(empty_machine.active_model.is_empty());
    }

    #[std::prelude::v1::test]
    fn sanitize_preserves_canonical_integration_bridged_providers() {
        let raw = MagpieStateDto {
            active_provider: "fabushi".to_string(),
            active_model: "gpt-5.4".to_string(),
            needs_provider_selection: false,
            providers: vec![
                MagpieProviderDto {
                    provider_id: "fabushi".to_string(),
                    name: "Fabushi Cloud / Go".to_string(),
                    is_subscription: true,
                    default_model: "gpt-5.4".to_string(),
                    usable: true,
                    ..Default::default()
                },
                MagpieProviderDto {
                    provider_id: "openai".to_string(),
                    name: "OpenAI (Personal OAuth)".to_string(),
                    is_subscription: true,
                    default_model: "gpt-5.4".to_string(),
                    usable: true,
                    ..Default::default()
                },
                MagpieProviderDto {
                    provider_id: "chatgpt".to_string(),
                    name: "ChatGPT (Personal OAuth)".to_string(),
                    is_subscription: true,
                    default_model: "gpt-5.4".to_string(),
                    usable: true,
                    ..Default::default()
                },
                MagpieProviderDto {
                    provider_id: "codex:cloud-ghost".to_string(),
                    name: "Legacy Ghost".to_string(),
                    is_subscription: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        // Default (allow_cloud_oauth_sync = false): keeps `fabushi`, strips personal `openai`/`chatgpt` OAuth & legacy ghost.
        let mut clean = sanitize_remote_magpie_state("https://connect.ombhrum.com", raw.clone());
        assert_eq!(clean.providers.len(), 1);
        assert!(clean.providers.iter().any(|p| p.provider_id == "fabushi"));
        assert!(!clean.providers.iter().any(|p| p.provider_id == "openai"));
        assert!(!clean.providers.iter().any(|p| p.provider_id == "chatgpt"));
        assert_eq!(clean.active_provider, "fabushi");

        reconcile_magpie_state_with_local_providers(&mut clean, &[], None, None, "fabushi");
        assert_eq!(clean.active_provider, "fabushi");
        assert_eq!(clean.active_model, "gpt-5.4");
        assert!(!clean.needs_provider_selection);

        // Explicit opt-in (allow_cloud_oauth_sync = true): preserves canonical `openai`/`chatgpt` while still stripping legacy ghost.
        let opted_in = sanitize_remote_magpie_state_with_policy(
            "https://connect.ombhrum.com",
            raw,
            true,
        );
        assert_eq!(opted_in.providers.len(), 3);
        assert!(opted_in.providers.iter().any(|p| p.provider_id == "fabushi"));
        assert!(opted_in.providers.iter().any(|p| p.provider_id == "openai"));
        assert!(opted_in.providers.iter().any(|p| p.provider_id == "chatgpt"));

        // Non-subscription API-key `openai` provider is ALWAYS preserved even when allow_cloud_oauth_sync = false.
        let api_key_raw = MagpieStateDto {
            active_provider: "openai".to_string(),
            active_model: "gpt-5.4".to_string(),
            providers: vec![MagpieProviderDto {
                provider_id: "openai".to_string(),
                name: "OpenAI API Key".to_string(),
                is_subscription: false,
                default_model: "gpt-5.4".to_string(),
                usable: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let api_key_clean =
            sanitize_remote_magpie_state("https://connect.ombhrum.com", api_key_raw);
        assert_eq!(api_key_clean.providers.len(), 1);
        assert_eq!(api_key_clean.active_provider, "openai");
    }

    #[std::prelude::v1::test]
    fn first_party_fabushi_zero_config_provider_and_honest_gateway_state() {
        let (free_default, models) = default_fabushi_cloud_models(Some(BillingPlanId::Free));
        assert_eq!(free_default, "fabushi-free-coder");
        for expected in [
            "deepseek-v3.2",
            "qwen3-coder-plus",
            "claude-sonnet-4.5",
            "gpt-5",
            "gemini-2.5-pro",
            "fabushi-free-coder",
        ] {
            assert!(
                models.iter().any(|m| m == expected),
                "expected catalog model {expected}"
            );
        }
        let (go_default, _) = default_fabushi_cloud_models(Some(BillingPlanId::Go));
        assert_eq!(go_default, "deepseek-v3.2");

        let cfg = build_first_party_fabushi_provider_config(
            "https://api.fabushi.ai/",
            "sess_tok_live_123",
            "deepseek-v3.2",
            &models,
        );
        assert_eq!(cfg.id, "fabushi");
        assert_eq!(cfg.base_url, "https://api.fabushi.ai/api/v1/inference/openai/v1");
        assert_eq!(cfg.default_model, "deepseek-v3.2");
        assert!(cfg.is_subscription);
        assert_eq!(cfg.credentials.entries.len(), 1);
        assert_eq!(cfg.credentials.entries[0].api_key, "sess_tok_live_123");
        assert!(
            cfg.headers
                .get("x-fabushi-client")
                .is_some_and(|v| v.starts_with("desktop/"))
        );

        // When hosted_gateway_ready == Some(false), Fabushi Cloud is honestly marked unavailable
        let unready_snap = FabushiHostedSessionSnapshot {
            plan_tier: Some(BillingPlanId::Free),
            hosted_gateway_ready: Some(false),
            ..Default::default()
        };
        let mut st = MagpieStateDto::default();
        ensure_first_party_fabushi_in_magpie_state(
            &mut st,
            "https://api.fabushi.ai",
            Some(&unready_snap),
            &BTreeSet::new(),
            "zh-CN",
        );
        let fab = st.providers.iter().find(|p| p.provider_id == "fabushi").unwrap();
        assert!(!fab.usable);
        assert_eq!(fab.unavailable_code.as_deref(), Some("provider_not_configured"));

        // Local ProviderRouter must honestly mark unconfigured `fabushi` unavailable so
        // `ProviderRouter::complete` never falls back onto an unconfigured hosted gateway.
        let router = gpui_telegram_agent::hermes::providers::ProviderRouter::new();
        let primary = gpui_telegram_agent::hermes::providers::ProviderConfig::openai_compatible(
            "codex:alice@example.com",
            "Codex",
            "https://chatgpt.com/backend-api/codex",
            "gpt-6.2-sol",
            "sk-codex",
        );
        router.register_provider(primary);
        router.register_provider(cfg);
        router
            .set_active("codex:alice@example.com", Some("gpt-6.2-sol"))
            .unwrap();
        assert!(
            gpui_telegram_agent::hermes::providers::ProviderRouter::provider_availability_in_state(
                &router.snapshot(),
                "fabushi",
            )
            .usable,
            "fabushi is initially usable before readiness sync"
        );
        sync_first_party_fabushi_router_readiness(&router, Some(false));
        let unready_avail =
            gpui_telegram_agent::hermes::providers::ProviderRouter::provider_availability_in_state(
                &router.snapshot(),
                "fabushi",
            );
        assert!(
            !unready_avail.usable,
            "unconfigured fabushi gateway must be marked unavailable in local router"
        );
        assert_eq!(
            unready_avail.error_code.as_deref(),
            Some("provider_not_configured")
        );
        sync_first_party_fabushi_router_readiness(&router, Some(true));
        assert!(
            gpui_telegram_agent::hermes::providers::ProviderRouter::provider_availability_in_state(
                &router.snapshot(),
                "fabushi",
            )
            .usable,
            "ready fabushi gateway should become usable again"
        );
    }
}
