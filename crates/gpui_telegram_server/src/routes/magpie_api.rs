use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use fabushi_harness::gateway::{
    ImportedProviderSpec, MaskingConfig, MaskingEngine, RoutingGroup, RoutingStrategy,
    UnifiedImageAttachment, UnifiedMessage, UnifiedRequest, UnifiedResponse, UnifiedRole,
    UnifiedToolCall, UnifiedToolSpec, UnifiedUsage, all_presets,
    build_gemini_generate_content_payload, inbound_anthropic_to_unified,
    inbound_chat_completions_to_unified, inbound_responses_to_unified,
    parse_anthropic_response_json, parse_anthropic_sse_event, parse_chat_completions_response_json,
    parse_dotenv_providers, parse_gemini_response_json, parse_gemini_sse_data,
    parse_magpie_import_link, parse_openai_sse_chunk, parse_responses_response_json,
    resolve_anthropic_messages_url, resolve_gemini_endpoint_url, unified_to_anthropic_json,
    unified_to_anthropic_request_json, unified_to_chat_completions_json,
    unified_to_chat_completions_request_json, unified_to_responses_json,
    unified_to_responses_request_json,
};
use fabushi_subscription::actor_jwt::{
    ACTOR_JWT_HEADER_NAME, ActorJwtInput, is_spoofed_opencode_header,
};
use fabushi_subscription::catalog::{
    ModelCostOverride, calculate_token_cost_micros, lookup_model,
};
use fabushi_subscription::fx::{compute_upstream_cost_micros, estimate_partial_stream_tokens};
use fabushi_subscription::routing::{
    HostedRoutingPool, HostedUpstreamKind, ResolvedUpstreamRoute, UpstreamHealthTracker,
};
use futures::{StreamExt, stream};
use gpui_telegram_agent::hermes::providers::{
    ApiMode, ClientSubscriptionSyncItem, CredentialEntry, CredentialPool, MagpiePresetApplyInput,
    ModelProfile, ProviderChatMessage, ProviderConfig, ProviderError, ProviderMessageRole,
    ProviderRequest, ProviderResponse, ProviderRouter, ProviderRouterState, ProviderStreamEvent,
    ProviderToolCall, ProviderToolSpec, SubscriptionAccount, SubscriptionKind, TokenUsage,
    classify_provider_auth_error_code, format_provider_unavailable_reason,
    is_forbidden_internal_provider_header,
};
use gpui_telegram_core::types::{ChatId, UserId};
use gpui_telegram_proto::{
    ApiKeyResourceScope, BillingSource, OpenCodeTokenBreakdown, UsageCostEnvelope,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::db::billing_store::{
    BillingByokProviderRecord, BillingRejection, CaptureUsageRequest, ReserveQuotaRequest,
};
use crate::routes::billing::{BillingCaller, resolve_billing_caller};
use crate::routes::{check_active_membership, err_resp};
use crate::server::{AppState, AuthBearer};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MagpieProviderView {
    pub provider_id: String,
    pub name: String,
    pub api_mode: String,
    pub base_url: Option<String>,
    pub default_model: String,
    pub models: Vec<String>,
    pub enabled: bool,
    pub has_api_key: bool,
    pub masked_key: Option<String>,
    pub is_active: bool,
    pub preset_id: Option<String>,
    pub region_id: Option<String>,
    pub is_subscription: bool,
    pub no_key_required: bool,
    pub routing_strategy: Option<String>,
    pub headers: HashMap<String, String>,
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

fn redact_provider_headers(headers: &HashMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                fabushi_harness::gateway::redact_header_value(k, v),
            )
        })
        .collect()
}

fn sanitize_subscription_account(sub: &SubscriptionAccount) -> SubscriptionAccount {
    let mut sanitized = sub.clone();
    let hdr_map: HashMap<String, String> = sanitized
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    sanitized.headers = redact_provider_headers(&hdr_map).into_iter().collect();
    sanitized
}

fn subscription_to_state_json(sub: &SubscriptionAccount, snap: &ProviderRouterState) -> Value {
    let sanitized = sanitize_subscription_account(sub);
    let avail = ProviderRouter::provider_availability_in_state(snap, &sanitized.id);
    let mut val = serde_json::to_value(&sanitized).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("usable".to_string(), json!(avail.usable));
        if let Some(code) = avail.error_code {
            obj.insert("unavailable_code".to_string(), json!(code));
        }
        if let Some(reason) = avail.reason {
            obj.insert("unavailable_reason".to_string(), json!(reason));
        }
        if !avail.usable {
            obj.insert("active".to_string(), json!(false));
        }
    }
    val
}

fn provider_to_magpie_view(cfg: &ProviderConfig, snap: &ProviderRouterState) -> MagpieProviderView {
    let mut models = Vec::new();
    if !cfg.default_model.trim().is_empty() {
        models.push(cfg.default_model.clone());
    }
    for m in &cfg.fallback_models {
        if !models.contains(m) {
            models.push(m.clone());
        }
    }
    for prof in snap.model_profiles.values() {
        if prof.provider_id == cfg.id && !models.contains(&prof.model) {
            models.push(prof.model.clone());
        }
    }
    let masked_key = cfg.credentials.entries.first().map(|e| e.masked_key());
    let avail = ProviderRouter::provider_availability_in_state(snap, &cfg.id);
    MagpieProviderView {
        provider_id: cfg.id.clone(),
        name: cfg.name.clone(),
        api_mode: cfg.api_mode.as_str().to_string(),
        base_url: if cfg.base_url.trim().is_empty() {
            None
        } else {
            Some(cfg.base_url.clone())
        },
        default_model: cfg.default_model.clone(),
        models,
        enabled: cfg.enabled,
        has_api_key: !cfg.credentials.is_empty(),
        masked_key,
        is_active: avail.usable && cfg.id == snap.active_provider_id,
        preset_id: cfg.preset_id.clone(),
        region_id: cfg.region_id.clone(),
        is_subscription: cfg.is_subscription,
        no_key_required: cfg.no_key_required,
        routing_strategy: cfg.routing_strategy.map(|s| s.as_str().to_string()),
        headers: redact_provider_headers(&cfg.headers),
        usable: avail.usable,
        unavailable_code: avail.error_code,
        unavailable_reason: avail.reason,
    }
}

/// Explicit opt-in header required from clients to permit personal ChatGPT/Codex OAuth
/// storage or sync on non-loopback multi-tenant cloud servers.
pub const HEADER_ALLOW_CLOUD_OAUTH_SYNC: &str = "x-fabushi-allow-cloud-oauth-sync";

/// Credential metadata key stamped strictly by the server when `HEADER_ALLOW_CLOUD_OAUTH_SYNC`
/// was explicitly sent at OAuth start.
pub const CLOUD_OAUTH_SYNC_METADATA_KEY: &str = "cloud_oauth_sync_opted_in";

pub fn is_loopback_bind_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1")
}

pub fn is_server_multi_tenant_cloud_host(host: &str) -> bool {
    !is_loopback_bind_host(host)
}

pub fn header_allows_cloud_oauth_sync(headers: &HeaderMap) -> bool {
    headers
        .get(HEADER_ALLOW_CLOUD_OAUTH_SYNC)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

pub fn metadata_has_cloud_oauth_opt_in(
    metadata: &std::collections::BTreeMap<String, Value>,
) -> bool {
    metadata
        .get(CLOUD_OAUTH_SYNC_METADATA_KEY)
        .and_then(Value::as_bool)
        == Some(true)
}

pub fn is_personal_chatgpt_oauth_integration(integration_id: &str, method_id: &str) -> bool {
    let id_l = integration_id.trim().to_ascii_lowercase();
    let m_l = method_id.trim().to_ascii_lowercase();
    id_l == "chatgpt"
        || id_l == "openai-chatgpt"
        || (id_l == "openai" && m_l.starts_with("chatgpt-"))
}

pub fn is_personal_codex_provider_request(
    api_mode: Option<ApiMode>,
    base_url: Option<&str>,
    provider_id: Option<&str>,
) -> bool {
    if api_mode == Some(ApiMode::CodexResponses) {
        return true;
    }
    if base_url.is_some_and(|u| u.trim().to_ascii_lowercase().contains("chatgpt.com/backend-api/codex")) {
        return true;
    }
    if let Some(pid) = provider_id {
        let id_l = pid.trim().to_ascii_lowercase();
        if id_l == "codex_oauth"
            || id_l.starts_with("codex:")
            || id_l.starts_with("codex_acct:")
            || id_l.starts_with("magpie_codex:")
        {
            return true;
        }
    }
    false
}

pub fn cloud_oauth_sync_disabled_response() -> Response {
    err_resp(
        StatusCode::FORBIDDEN,
        "cloud_oauth_sync_disabled",
        "Personal ChatGPT / Codex OAuth stays strictly local-only on Desktop by default. Use Fabushi Cloud Gateway or a Cloud API Key for cloud hosting, or pass explicit X-Fabushi-Allow-Cloud-OAuth-Sync: 1 opt-in.",
    )
}

fn reject_forbidden_provider_headers(headers: &HashMap<String, String>) -> Result<(), Response> {
    for key in headers.keys() {
        if is_forbidden_internal_provider_header(key) {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "forbidden_provider_header",
                &format!(
                    "Header '{}' is reserved for internal use and is not permitted",
                    key.trim()
                ),
            ));
        }
    }
    Ok(())
}

fn user_router(state: &AppState, user_id: UserId) -> ProviderRouter {
    let router = state
        .fabushi_core()
        .providers_for_user(&user_id.0.to_string());
    router.set_multi_tenant_server_mode(true);
    router
}

fn build_magpie_state_json_for_user(state: &AppState, user_id: UserId) -> Value {
    let router = user_router(state, user_id);
    let snap = router.snapshot();
    let mut provider_list: Vec<&ProviderConfig> = snap.providers.values().collect();
    provider_list.sort_by(|a, b| a.id.cmp(&b.id));
    let providers: Vec<MagpieProviderView> = provider_list
        .into_iter()
        .map(|cfg| provider_to_magpie_view(cfg, &snap))
        .collect();

    let mut groups: Vec<&RoutingGroup> = snap.routing_groups.values().collect();
    groups.sort_by(|a, b| a.id.cmp(&b.id));
    let subscriptions: Vec<Value> = snap
        .subscriptions
        .iter()
        .map(|s| subscription_to_state_json(s, &snap))
        .collect();

    json!({
        "presets": all_presets(),
        "providers": providers,
        "active_provider": snap.active_provider_id,
        "active_model": snap.active_model,
        "allow_local_fallback": snap.allow_local_fallback,
        "has_active_subscription": router.has_active_subscription(),
        "has_configured_provider": router.has_configured_provider(),
        "needs_provider_selection": router.needs_provider_selection(),
        "subscriptions": subscriptions,
        "routing_groups": groups,
        "routing_strategy": snap.routing_strategy,
        "masking": snap.masking,
        "recent_route_traces": snap.recent_route_traces,
        "user_scoped": true,
    })
}

fn persist_user_router(state: &AppState, user_id: UserId) {
    state
        .fabushi_core()
        .persist_user_providers_state(&user_id.0.to_string());
}

fn magpie_provider_id_for_integration(canonical_id: &str) -> String {
    let trimmed = canonical_id.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let slug: String = trimmed
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let compact = slug.trim_matches('_');
        if compact.is_empty() {
            "wellknown_org".to_string()
        } else {
            format!("wellknown_{compact}")
        }
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn integration_defaults(
    canonical_id: &str,
) -> (
    Option<&'static str>,
    &'static str,
    ApiMode,
    &'static str,
    &'static str,
    bool,
) {
    match canonical_id {
        "openai" => (
            Some("openai"),
            "OpenAI",
            ApiMode::ChatCompletions,
            "https://api.openai.com/v1",
            "gpt-4o",
            false,
        ),
        "chatgpt" => (
            None,
            "ChatGPT",
            ApiMode::CodexResponses,
            "https://chatgpt.com/backend-api/codex",
            "gpt-5.3-codex",
            false,
        ),
        "anthropic" => (
            Some("anthropic"),
            "Anthropic Claude",
            ApiMode::AnthropicMessages,
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-20250514",
            false,
        ),
        "claude-agent" => (
            Some("anthropic"),
            "Claude Code",
            ApiMode::AnthropicMessages,
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-20250514",
            false,
        ),
        "xai" => (
            Some("xai"),
            "xAI Grok",
            ApiMode::ChatCompletions,
            "https://api.x.ai/v1",
            "grok-3-beta",
            false,
        ),
        "openrouter" => (
            Some("openrouter"),
            "OpenRouter",
            ApiMode::ChatCompletions,
            "https://openrouter.ai/api/v1",
            "anthropic/claude-sonnet-4",
            false,
        ),
        "google-vertex" => (
            Some("google-vertex"),
            "Google Vertex AI",
            ApiMode::GeminiGenerateContent,
            "https://us-central1-aiplatform.googleapis.com/v1",
            "gemini-2.5-flash",
            false,
        ),
        "google-ai-plan" => (
            Some("google"),
            "Google AI Plan",
            ApiMode::GeminiGenerateContent,
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-flash",
            false,
        ),
        "opencode" => (
            Some("opencode-zen"),
            "OpenCode",
            ApiMode::ChatCompletions,
            "https://opencode.ai/zen/v1",
            "big-pickle",
            false,
        ),
        "opencode-go" => (
            Some("opencode-zen"),
            "OpenCode Go",
            ApiMode::ChatCompletions,
            "https://opencode.ai/zen/v1",
            "big-pickle",
            false,
        ),
        "fabushi" => (
            None,
            "Fabushi Cloud",
            ApiMode::ChatCompletions,
            "https://connect.ombhrum.com/api/v1/inference/openai/v1",
            "deepseek-v3.2",
            true,
        ),
        "github-copilot" => (
            None,
            "GitHub Copilot",
            ApiMode::ChatCompletions,
            "https://api.githubcopilot.com",
            "gpt-4o",
            false,
        ),
        "ollama" => (
            Some("ollama"),
            "Ollama (Local)",
            ApiMode::ChatCompletions,
            "http://127.0.0.1:11434/v1",
            "qwen3:8b",
            true,
        ),
        "lmstudio" => (
            Some("lmstudio"),
            "LM Studio",
            ApiMode::ChatCompletions,
            "http://127.0.0.1:1234/v1",
            "local-model",
            true,
        ),
        "vllm" => (
            None,
            "vLLM (Local)",
            ApiMode::ChatCompletions,
            "http://127.0.0.1:8000/v1",
            "default",
            true,
        ),
        "poe" => (
            None,
            "Poe",
            ApiMode::ChatCompletions,
            "https://api.poe.com/v1",
            "Claude-Sonnet-4",
            false,
        ),
        "gitlab" => (
            None,
            "GitLab Duo",
            ApiMode::ChatCompletions,
            "https://gitlab.com/api/v4/ai",
            "duo-chat",
            false,
        ),
        "digitalocean" => (
            None,
            "DigitalOcean Gradient",
            ApiMode::ChatCompletions,
            "https://inference.do-ai.run/v1",
            "llama3.3-70b-instruct",
            false,
        ),
        "snowflake-cortex" => (
            None,
            "Snowflake Cortex",
            ApiMode::ChatCompletions,
            "https://snowflakecomputing.com/api/v2/cortex",
            "claude-3-7-sonnet",
            false,
        ),
        "azure" => (
            None,
            "Azure OpenAI",
            ApiMode::ChatCompletions,
            "https://models.inference.ai.azure.com",
            "gpt-4o",
            false,
        ),
        "amazon-bedrock" => (
            None,
            "Amazon Bedrock",
            ApiMode::AnthropicMessages,
            "https://bedrock-runtime.us-east-1.amazonaws.com",
            "anthropic.claude-sonnet-4",
            false,
        ),
        _ => (
            None,
            "",
            ApiMode::ChatCompletions,
            "https://api.openai.com/v1",
            "gpt-4o-mini",
            false,
        ),
    }
}

/// Resolves the live first-party Fabushi Cloud OpenAI-compatible inference base URL from
/// the server's configured `public_base_url`.
pub(crate) fn first_party_fabushi_inference_base_url(state: &AppState) -> String {
    format!(
        "{}/api/v1/inference/openai/v1",
        state.config.normalized_public_base_url()
    )
}

/// Resolves the default outbound base URL for `integration_id` (from `integration_defaults`,
/// matching Magpie preset endpoints, or a well-known HTTP(S) origin ID).
pub(crate) fn resolved_integration_default_base_url(integration_id: &str) -> Option<String> {
    let canonical_id =
        crate::routes::integrations_api::store::normalize_stored_integration_id(integration_id);
    if canonical_id.is_empty() {
        return None;
    }
    if canonical_id.starts_with("http://") || canonical_id.starts_with("https://") {
        return Some(canonical_id);
    }
    let (preset_opt, _, _, default_base_url, _, _) = integration_defaults(&canonical_id);
    let resolved_preset_id = preset_opt
        .map(ToOwned::to_owned)
        .or_else(|| fabushi_harness::gateway::find_preset(&canonical_id).map(|p| p.id.clone()));
    if let Some(ref preset_id) = resolved_preset_id {
        if let Some(resolved) =
            fabushi_harness::gateway::resolve_preset_endpoints(preset_id, None, None)
        {
            let trimmed = resolved.base_url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let trimmed = default_base_url.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Bridges the user's active encrypted credential for `integration_id` in V51 `provider_credentials`
/// straight into the user's live Magpie [`ProviderRouter`] (`state.fabushi_core().providers_for_user`)
/// and persists the encrypted router snapshot so accounts linked via `/api/v1/integrations/*`
/// immediately appear in Magpie/Hermes routing and `GET /api/v1/hermes/magpie/state`.
///
/// When all credentials for `integration_id` have been removed (or when the resolved provider
/// `base_url` violates outbound SSRF policy), evicts the corresponding provider from the user's
/// `ProviderRouter` and reconciles the active provider cleanly.
pub async fn sync_active_integration_to_magpie(
    state: &AppState,
    user_id: UserId,
    integration_id: &str,
) {
    use crate::routes::integrations_api::store::{
        derive_credential_key, get_credential_decrypted, list_credentials,
        normalize_stored_integration_id,
    };
    use fabushi_harness::gateway::CredentialValue;

    let canonical_id = normalize_stored_integration_id(integration_id);
    if canonical_id.is_empty() || canonical_id.eq_ignore_ascii_case("local_hermes") {
        return;
    }
    let Ok(key) = derive_credential_key(state) else {
        return;
    };
    let creds = match list_credentials(&state.db, &key, user_id, Some(&canonical_id)) {
        Ok(list) => list,
        Err(_) => return,
    };
    let provider_id = magpie_provider_id_for_integration(&canonical_id);
    if provider_id.eq_ignore_ascii_case("local_hermes") {
        return;
    }
    let router = user_router(state, user_id);

    let Some(active_summary) = creds.iter().find(|c| c.active).or_else(|| creds.first()) else {
        if router.remove_provider(&provider_id) {
            router.reconcile_active_provider();
            persist_user_router(state, user_id);
        }
        return;
    };

    let Ok(Some(decrypted)) =
        get_credential_decrypted(&state.db, &key, user_id, &active_summary.credential_id)
    else {
        return;
    };

    let mut extra_headers: HashMap<String, String> = HashMap::new();
    let mut meta_base_url = active_summary
        .metadata
        .get("baseUrl")
        .or_else(|| active_summary.metadata.get("base_url"))
        .or_else(|| active_summary.metadata.get("endpoint"))
        .or_else(|| active_summary.metadata.get("instanceUrl"))
        .or_else(|| active_summary.metadata.get("server"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut meta_model = active_summary
        .metadata
        .get("default_model")
        .or_else(|| active_summary.metadata.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if meta_base_url.is_none()
        && (canonical_id.starts_with("http://") || canonical_id.starts_with("https://"))
    {
        let user_wk = state
            .integrations_runtime
            .wellknown_registry_for_user(user_id.0, state.wellknown_registry.cache_dir());
        if let Some(entry) = user_wk.get_cached_entry(&canonical_id) {
            if let Some(url_str) = entry
                .resolved_config
                .as_ref()
                .and_then(|v| v.get("baseUrl").or_else(|| v.get("base_url")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                meta_base_url = Some(url_str.to_string());
            } else {
                meta_base_url = Some(entry.origin);
            }
        } else {
            meta_base_url = Some(canonical_id.clone());
        }
    }

    let mut cloud_oauth_opted_in = false;
    let (secret_opt, no_key_required, is_subscription) = match &decrypted.value {
        CredentialValue::Key { api_key } => (Some(api_key.clone()), false, false),
        CredentialValue::OAuth {
            access_token,
            account_id,
            ..
        } => {
            if canonical_id == "chatgpt" || canonical_id == "openai" {
                let opted_in = active_summary
                    .metadata
                    .get(CLOUD_OAUTH_SYNC_METADATA_KEY)
                    .and_then(Value::as_bool)
                    == Some(true);
                if is_server_multi_tenant_cloud_host(&state.config.host) && !opted_in {
                    if router.remove_provider(&provider_id) {
                        router.reconcile_active_provider();
                        persist_user_router(state, user_id);
                    }
                    return;
                }
                if opted_in {
                    cloud_oauth_opted_in = true;
                }
                if let Some(acct) = account_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    extra_headers.insert("ChatGPT-Account-Id".to_string(), acct.to_string());
                }
            }
            (Some(access_token.clone()), false, true)
        }
        CredentialValue::External {
            method_id,
            settings,
        } => {
            if meta_base_url.is_none() {
                meta_base_url = settings
                    .get("baseUrl")
                    .or_else(|| settings.get("base_url"))
                    .or_else(|| settings.get("endpoint"))
                    .or_else(|| settings.get("instanceUrl"))
                    .or_else(|| settings.get("server"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
            if meta_model.is_none() {
                meta_model = settings
                    .get("default_model")
                    .or_else(|| settings.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
            let ext_secret = settings
                .get("apiKey")
                .or_else(|| settings.get("api_key"))
                .or_else(|| settings.get("token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let is_first_party_session = canonical_id == "fabushi"
                && (method_id.eq_ignore_ascii_case("session")
                    || settings
                        .get("first_party")
                        .and_then(Value::as_bool)
                        .unwrap_or(false));
            let no_key = ext_secret.is_none() || is_first_party_session;
            (ext_secret, no_key, is_first_party_session)
        }
    };

    let evict_unsafe_provider = |router: &ProviderRouter, provider_id: &str| {
        if router.remove_provider(provider_id) {
            router.reconcile_active_provider();
            persist_user_router(state, user_id);
        }
    };

    if let Some(ref url) = meta_base_url {
        if validate_provider_base_url(state, url).await.is_err() {
            evict_unsafe_provider(&router, &provider_id);
            return;
        }
    }

    let (preset_opt, default_name, default_mode, default_base_url, default_model, default_no_key) =
        integration_defaults(&canonical_id);
    let fabushi_dynamic_base_url =
        (canonical_id == "fabushi").then(|| first_party_fabushi_inference_base_url(state));
    let is_server_derived_fabushi = canonical_id == "fabushi" && meta_base_url.is_none();
    let resolved_preset_id: Option<String> = preset_opt
        .map(ToOwned::to_owned)
        .or_else(|| fabushi_harness::gateway::find_preset(&canonical_id).map(|p| p.id.clone()));
    let region_opt = active_summary
        .metadata
        .get("region")
        .or_else(|| active_summary.metadata.get("region_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    // Pre-validate the effective resolved base_url BEFORE mutating `router` via `apply_magpie_preset`,
    // preventing loopback-default presets (`ollama`, `lmstudio`, `vllm`, etc.) from ever being
    // registered when `ssrf_allow_private_nets == false`.
    let candidate_base_url = meta_base_url
        .clone()
        .or_else(|| fabushi_dynamic_base_url.clone())
        .or_else(|| {
            resolved_preset_id.as_deref().and_then(|pid| {
                fabushi_harness::gateway::resolve_preset_endpoints(pid, region_opt.as_deref(), None)
                    .map(|r| r.base_url)
                    .filter(|s| !s.trim().is_empty())
            })
        })
        .unwrap_or_else(|| default_base_url.to_string());
    if default_mode != ApiMode::LocalHermes {
        let candidate_ok = if is_server_derived_fabushi {
            crate::security::ssrf::validate_url_syntax(&candidate_base_url, true).is_ok()
        } else {
            validate_provider_base_url(state, &candidate_base_url)
                .await
                .is_ok()
        };
        if !candidate_ok {
            evict_unsafe_provider(&router, &provider_id);
            return;
        }
    }

    let display_name = if !default_name.is_empty() {
        if active_summary.label.trim().is_empty() {
            default_name.to_string()
        } else {
            format!("{} ({})", default_name, active_summary.label.trim())
        }
    } else if !active_summary.label.trim().is_empty() {
        active_summary.label.trim().to_string()
    } else {
        canonical_id.clone()
    };

    extra_headers.retain(|k, _| !is_forbidden_internal_provider_header(k));

    let mut cfg = if let Some(preset_id) = resolved_preset_id {
        let input = MagpiePresetApplyInput {
            preset_id,
            region_id: region_opt,
            api_key: secret_opt.clone(),
            model_override: meta_model.clone(),
            base_url_override: meta_base_url.clone(),
            protocol_override: None,
            custom_headers: extra_headers.clone(),
            provider_id_override: Some(provider_id.clone()),
            display_name_override: Some(display_name.clone()),
            activate: false,
        };
        router
            .apply_magpie_preset(input)
            .unwrap_or_else(|_| ProviderConfig {
                id: provider_id.clone(),
                name: display_name.clone(),
                api_mode: default_mode,
                base_url: meta_base_url
                    .clone()
                    .or_else(|| fabushi_dynamic_base_url.clone())
                    .unwrap_or_else(|| default_base_url.to_string()),
                default_model: meta_model
                    .clone()
                    .unwrap_or_else(|| default_model.to_string()),
                ..Default::default()
            })
    } else {
        ProviderConfig {
            id: provider_id.clone(),
            name: display_name,
            api_mode: default_mode,
            base_url: meta_base_url
                .or(fabushi_dynamic_base_url)
                .unwrap_or_else(|| default_base_url.to_string()),
            default_model: meta_model.unwrap_or_else(|| default_model.to_string()),
            headers: extra_headers,
            ..Default::default()
        }
    };

    if cfg.id.eq_ignore_ascii_case("local_hermes")
        && (cfg.api_mode != ApiMode::LocalHermes || !cfg.base_url.trim().is_empty())
    {
        return;
    }

    // Belt-and-suspenders post-resolution validation on the final `cfg.base_url` before registering
    // or activating in the user's ProviderRouter (evicting any stale/applied entry on failure).
    if cfg.api_mode != ApiMode::LocalHermes {
        let final_ok = if is_server_derived_fabushi {
            crate::security::ssrf::validate_url_syntax(&cfg.base_url, true).is_ok()
        } else {
            validate_provider_base_url(state, &cfg.base_url)
                .await
                .is_ok()
        };
        if !final_ok {
            evict_unsafe_provider(&router, &cfg.id);
            return;
        }
    }

    cfg.headers
        .retain(|k, _| !is_forbidden_internal_provider_header(k));
    cfg.enabled = true;
    cfg.is_subscription = is_subscription;
    cfg.no_key_required = no_key_required || default_no_key;
    cfg.cloud_oauth_opted_in = cloud_oauth_opted_in;
    if canonical_id == "fabushi" {
        for model_id in [
            "fabushi-free-coder",
            "deepseek-v3.2",
            "qwen3-coder-plus",
            "claude-sonnet-4.5",
            "gpt-5",
            "gemini-2.5-pro",
        ] {
            if model_id != cfg.default_model
                && !cfg.fallback_models.iter().any(|m| m == model_id)
            {
                cfg.fallback_models.push(model_id.to_string());
            }
        }
    }
    if let Some(secret) = secret_opt.filter(|s| !s.trim().is_empty()) {
        cfg.credentials = CredentialPool::with_single_key(
            format!("{provider_id}_{}", active_summary.credential_id),
            secret,
        );
    }

    let chosen_model = cfg.default_model.clone();
    let mode = cfg.api_mode;
    router.register_provider(cfg.clone());
    if !chosen_model.trim().is_empty() {
        router.register_model_profile(ModelProfile {
            id: chosen_model.clone(),
            provider_id: provider_id.clone(),
            model: chosen_model.clone(),
            api_mode: mode,
            input_cost_per_1m: 0.0,
            output_cost_per_1m: 0.0,
            context_window: 128_000,
            supports_tools: true,
            supports_reasoning: true,
            supports_caching: true,
        });
    }
    if canonical_id == "fabushi" {
        for fallback_model in &cfg.fallback_models {
            if !fallback_model.trim().is_empty() {
                router.register_model_profile(ModelProfile {
                    id: fallback_model.clone(),
                    provider_id: provider_id.clone(),
                    model: fallback_model.clone(),
                    api_mode: mode,
                    input_cost_per_1m: 0.0,
                    output_cost_per_1m: 0.0,
                    context_window: 128_000,
                    supports_tools: true,
                    supports_reasoning: true,
                    supports_caching: true,
                });
            }
        }
    }

    let snap = router.snapshot();
    if router.needs_provider_selection()
        || snap.active_provider_id.is_empty()
        || snap.active_provider_id == "local_hermes"
        || snap.active_provider_id == provider_id
    {
        let _ = router.set_active(&provider_id, Some(&chosen_model));
    }

    persist_user_router(state, user_id);
}

/// GET /api/v1/hermes/magpie/state
pub async fn magpie_state_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let router = user_router(&state, auth.user_id);
    if router.verify_all_providers_availability(false).await {
        persist_user_router(&state, auth.user_id);
    }
    (
        StatusCode::OK,
        Json(build_magpie_state_json_for_user(&state, auth.user_id)),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct MagpieUpsertProviderRequest {
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default, alias = "id")]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub region_id: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_mode: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub custom_headers: HashMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub no_key_required: Option<bool>,
    #[serde(default = "default_true", alias = "set_active")]
    pub activate: bool,
    #[serde(default)]
    pub allow_local_fallback: Option<bool>,
}

fn default_true() -> bool {
    true
}

fn apply_custom_or_existing_provider(
    router: &ProviderRouter,
    req: &MagpieUpsertProviderRequest,
    path_id_override: Option<&str>,
) -> Result<ProviderConfig, Response> {
    let pid = path_id_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.provider_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_string();
    if pid.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "preset_id or provider_id is required",
        ));
    }

    let snap_before = router.snapshot();
    let mut cfg = snap_before
        .providers
        .get(&pid)
        .cloned()
        .unwrap_or_else(|| ProviderConfig {
            id: pid.clone(),
            name: pid.clone(),
            api_mode: ApiMode::ChatCompletions,
            base_url: "https://api.openai.com/v1".to_string(),
            default_model: "gpt-4o-mini".to_string(),
            ..Default::default()
        });

    if let Some(name) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.name = name.to_string();
    }
    if let Some(raw_mode) = req.api_mode.as_deref() {
        let Some(mode) = ApiMode::parse(raw_mode) else {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_api_mode",
                &format!("Unsupported api_mode '{raw_mode}'"),
            ));
        };
        cfg.api_mode = mode;
    }
    if let Some(base_url) = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cfg.base_url = base_url.to_string();
    }
    if let Some(model) = req
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cfg.default_model = model.to_string();
    }
    if let Some(enabled) = req.enabled {
        cfg.enabled = enabled;
    }
    if let Some(no_key) = req.no_key_required {
        cfg.no_key_required = no_key;
    }
    if let Some(region_id) = req
        .region_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cfg.region_id = Some(region_id.to_string());
    }
    reject_forbidden_provider_headers(&req.custom_headers)?;
    for (hk, hv) in &req.custom_headers {
        let k = hk.trim();
        let v = hv.trim();
        if !k.is_empty() && !v.is_empty() && !is_forbidden_internal_provider_header(k) {
            cfg.headers.insert(k.to_string(), v.to_string());
        }
    }
    cfg.headers
        .retain(|k, _| !is_forbidden_internal_provider_header(k));
    if let Some(api_key) = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cfg.credentials =
            CredentialPool::with_single_key(format!("{pid}_api_key"), api_key.to_string());
    }

    if pid.eq_ignore_ascii_case("local_hermes")
        && (pid != "local_hermes"
            || cfg.api_mode != ApiMode::LocalHermes
            || !cfg.base_url.trim().is_empty())
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Built-in local_hermes provider cannot be reassigned to an external API mode or base_url",
        ));
    }

    let chosen_model = cfg.default_model.clone();
    let mode = cfg.api_mode;
    router.register_provider(cfg.clone());
    if !chosen_model.trim().is_empty() {
        router.register_model_profile(ModelProfile {
            id: chosen_model.clone(),
            provider_id: pid.clone(),
            model: chosen_model,
            api_mode: mode,
            input_cost_per_1m: 0.0,
            output_cost_per_1m: 0.0,
            context_window: 128_000,
            supports_tools: true,
            supports_reasoning: true,
            supports_caching: true,
        });
    }
    if req.activate {
        if let Err(err) = router.set_active(&pid, Some(&cfg.default_model)) {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "provider_activation_error",
                &err.to_string(),
            ));
        }
    }
    Ok(cfg)
}

pub(crate) async fn validate_provider_base_url(
    state: &AppState,
    raw_url: &str,
) -> Result<crate::security::ssrf::ValidatedOutboundUrl, Response> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_base_url",
            "Provider base_url cannot be empty",
        ));
    }
    crate::security::ssrf::validate_outbound_url(trimmed, state.config.ssrf_allow_private_nets)
        .await
        .map_err(|reason| err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason))
}

/// Belt-and-suspenders execution-time SSRF guard for any `ProviderRouter` turn/completion.
///
/// Validates EVERY non-`LocalHermes` provider that could be invoked during execution:
/// - Explicitly requested `provider_id` or provider resolved from `explicit_model` (including
///   `provider/model` prefixes, `model_profiles`, and `group/<id>` routing group members),
/// - Active provider (`active_provider_id`),
/// - Every provider referenced in `fallback_chain`,
/// - Auto-selected subscription or extra fallback provider when applicable.
pub(crate) async fn validate_router_providers_for_execution(
    state: &AppState,
    router: &ProviderRouter,
    explicit_provider_id: Option<&str>,
    explicit_model: Option<&str>,
) -> Result<(), Response> {
    router.set_multi_tenant_server_mode(true);
    let snap = router.snapshot();
    let mut candidate_ids = std::collections::BTreeSet::<String>::new();

    if let Some(pid) = explicit_provider_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidate_ids.insert(pid.to_string());
    }
    if let Some(model_raw) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
        let group_key = model_raw.strip_prefix("group/").unwrap_or(model_raw);
        if let Some(group) = snap.routing_groups.get(group_key) {
            for member in &group.members {
                let target = member.target.trim();
                if target.is_empty() {
                    continue;
                }
                if snap.providers.contains_key(target) {
                    candidate_ids.insert(target.to_string());
                }
                if let Some((prefix, _)) = target.split_once('/') {
                    let p_clean = prefix.trim();
                    if snap.providers.contains_key(p_clean) {
                        candidate_ids.insert(p_clean.to_string());
                    }
                }
                if let Some(profile) = snap.model_profiles.get(target) {
                    if !profile.provider_id.trim().is_empty() {
                        candidate_ids.insert(profile.provider_id.clone());
                    }
                }
            }
        }
        if let Some(profile) = snap.model_profiles.get(model_raw) {
            if !profile.provider_id.trim().is_empty() {
                candidate_ids.insert(profile.provider_id.clone());
            }
        }
        if let Some((prefix, _)) = model_raw.split_once('/') {
            let p_clean = prefix.trim();
            if snap.providers.contains_key(p_clean) {
                candidate_ids.insert(p_clean.to_string());
            }
        }
    }
    if !snap.active_provider_id.trim().is_empty() {
        candidate_ids.insert(snap.active_provider_id.clone());
    }
    for target in &snap.fallback_chain {
        if !target.provider_id.trim().is_empty() {
            candidate_ids.insert(target.provider_id.clone());
        }
    }
    if router.needs_provider_selection() || snap.active_provider_id == "local_hermes" {
        if let Some(best_sub) = router.find_best_available_subscription() {
            candidate_ids.insert(best_sub);
        }
    }
    if snap.active_provider_id == "magpie_local" || snap.active_provider_id == "codex_oauth" {
        for p in snap.providers.values() {
            if ProviderRouter::provider_availability_in_state(&snap, &p.id).usable {
                candidate_ids.insert(p.id.clone());
            }
        }
    }

    for pid in candidate_ids {
        if let Some(cfg) = snap.providers.get(&pid)
            && cfg.api_mode != ApiMode::LocalHermes
        {
            validate_provider_base_url(state, &cfg.base_url).await?;
        }
    }
    Ok(())
}

async fn upsert_provider_impl(
    state: Arc<AppState>,
    user_id: UserId,
    headers: HeaderMap,
    req: MagpieUpsertProviderRequest,
    path_id_override: Option<String>,
) -> Response {
    if let Err(resp) = reject_forbidden_provider_headers(&req.custom_headers) {
        return resp;
    }
    let allow_cloud_oauth_sync = header_allows_cloud_oauth_sync(&headers);
    let preset_id_clean = req
        .preset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_pid = path_id_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.provider_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let req_api_mode = req
        .api_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(ApiMode::parse);
    if is_server_multi_tenant_cloud_host(&state.config.host)
        && !allow_cloud_oauth_sync
        && is_personal_codex_provider_request(req_api_mode, req.base_url.as_deref(), explicit_pid)
    {
        return cloud_oauth_sync_disabled_response();
    }
    if preset_id_clean.is_some()
        && (explicit_pid.is_some_and(|p| p.eq_ignore_ascii_case("local_hermes"))
            || preset_id_clean.is_some_and(|p| p.eq_ignore_ascii_case("local_hermes")))
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Built-in local_hermes provider cannot be reassigned to an external API mode or base_url",
        );
    }
    if preset_id_clean.is_none()
        && explicit_pid.is_some_and(|p| p.eq_ignore_ascii_case("local_hermes"))
    {
        let has_non_empty_base = req
            .base_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let has_non_local_mode = req
            .api_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|raw| ApiMode::parse(raw) != Some(ApiMode::LocalHermes));
        if explicit_pid != Some("local_hermes") || has_non_empty_base || has_non_local_mode {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_provider_id",
                "Built-in local_hermes provider cannot be reassigned to an external API mode or base_url",
            );
        }
    }
    if let Some(raw_base) = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(resp) = validate_provider_base_url(&state, raw_base).await {
            return resp;
        }
    }
    let router = user_router(&state, user_id);

    // Pre-validate preset default base_url BEFORE mutating `user_router` so SSRF-blocked local
    // presets (e.g. `ollama`) can never be registered or probed later.
    let parsed_preset_protocol = if let Some(preset_id) = preset_id_clean {
        let protocol_override = match req.api_mode.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match ApiMode::parse(raw) {
                Some(m) => Some(m),
                None => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_api_mode",
                        &format!("Unsupported api_mode '{raw}'"),
                    );
                }
            },
            _ => None,
        };
        if let Some(preset) = fabushi_harness::gateway::find_preset(preset_id) {
            let preferred_proto = protocol_override.and_then(|m| m.to_protocol_kind());
            if let Some(resolved) = fabushi_harness::gateway::resolve_preset_endpoints(
                &preset.id,
                req.region_id.as_deref(),
                preferred_proto,
            ) {
                let effective_pid = explicit_pid.unwrap_or(&preset.id);
                if effective_pid.eq_ignore_ascii_case("local_hermes") {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_provider_id",
                        "Built-in local_hermes provider cannot be reassigned to an external API mode or base_url",
                    );
                }
                let effective_base = req
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(resolved.base_url.trim());
                if !effective_base.is_empty() {
                    if let Err(resp) = validate_provider_base_url(&state, effective_base).await {
                        return resp;
                    }
                }
            }
        }
        protocol_override
    } else {
        None
    };

    let snap_before = router.snapshot();

    let mut req_no_activate = MagpieUpsertProviderRequest {
        preset_id: req.preset_id.clone(),
        provider_id: req.provider_id.clone(),
        name: req.name.clone(),
        region_id: req.region_id.clone(),
        api_key: req.api_key.clone(),
        api_mode: req.api_mode.clone(),
        base_url: req.base_url.clone(),
        default_model: req.default_model.clone(),
        custom_headers: req.custom_headers.clone(),
        enabled: req.enabled,
        no_key_required: req.no_key_required,
        activate: false,
        allow_local_fallback: req.allow_local_fallback,
    };
    let want_activate = req.activate;

    let mut saved_cfg = if let Some(preset_id) = preset_id_clean {
        let input = MagpiePresetApplyInput {
            preset_id: preset_id.to_string(),
            region_id: req.region_id.clone(),
            api_key: req.api_key.clone(),
            model_override: req.default_model.clone(),
            base_url_override: req.base_url.clone(),
            protocol_override: parsed_preset_protocol,
            custom_headers: req.custom_headers.clone(),
            provider_id_override: path_id_override.clone().or_else(|| req.provider_id.clone()),
            display_name_override: req.name.clone(),
            activate: false,
        };
        match router.apply_magpie_preset(input) {
            Ok(mut cfg) => {
                if let Some(enabled) = req.enabled {
                    cfg.enabled = enabled;
                    router.register_provider(cfg.clone());
                }
                if let Some(no_key) = req.no_key_required {
                    cfg.no_key_required = no_key;
                    router.register_provider(cfg.clone());
                }
                cfg
            }
            Err(err) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_magpie_preset",
                    &err.to_string(),
                );
            }
        }
    } else {
        req_no_activate.activate = false;
        match apply_custom_or_existing_provider(
            &router,
            &req_no_activate,
            path_id_override.as_deref(),
        ) {
            Ok(cfg) => cfg,
            Err(resp) => return resp,
        }
    };

    if is_server_multi_tenant_cloud_host(&state.config.host)
        && is_personal_codex_provider_request(
            Some(saved_cfg.api_mode),
            Some(&saved_cfg.base_url),
            Some(&saved_cfg.id),
        )
    {
        if !allow_cloud_oauth_sync {
            if let Some(prev) = snap_before.providers.get(&saved_cfg.id).cloned() {
                router.register_provider(prev);
            } else {
                router.remove_provider(&saved_cfg.id);
            }
            return cloud_oauth_sync_disabled_response();
        }
        saved_cfg.cloud_oauth_opted_in = true;
        router.register_provider(saved_cfg.clone());
    }

    if saved_cfg.api_mode != ApiMode::LocalHermes {
        if let Err(resp) = validate_provider_base_url(&state, &saved_cfg.base_url).await {
            if let Some(prev) = snap_before.providers.get(&saved_cfg.id).cloned() {
                router.register_provider(prev);
            } else {
                router.remove_provider(&saved_cfg.id);
            }
            return resp;
        }
    }

    if let Some(allow_local) = req.allow_local_fallback {
        router.set_allow_local_fallback(allow_local);
    }

    if saved_cfg.api_mode != ApiMode::LocalHermes {
        let avail = router
            .verify_provider_availability(&saved_cfg.id, true)
            .await;
        if want_activate {
            if !avail.usable {
                router.reconcile_active_provider();
                persist_user_router(&state, user_id);
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "provider_unavailable",
                    avail
                        .reason
                        .as_deref()
                        .unwrap_or("该服务商当前不可用，请检查凭据或网络连接"),
                );
            }
            if let Err(err) = router.set_active(&saved_cfg.id, Some(&saved_cfg.default_model)) {
                router.reconcile_active_provider();
                persist_user_router(&state, user_id);
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "provider_activation_error",
                    &err.to_string(),
                );
            }
        }
    } else if want_activate {
        if let Err(err) = router.set_active(&saved_cfg.id, Some(&saved_cfg.default_model)) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "provider_activation_error",
                &err.to_string(),
            );
        }
    }

    router.reconcile_active_provider();
    persist_user_router(&state, user_id);
    let snap = router.snapshot();
    let view = provider_to_magpie_view(&saved_cfg, &snap);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "provider": view,
            "state": build_magpie_state_json_for_user(&state, user_id),
        })),
    )
        .into_response()
}

/// POST / PUT /api/v1/hermes/magpie/providers
pub async fn magpie_providers_upsert(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MagpieUpsertProviderRequest>,
) -> Response {
    upsert_provider_impl(state, auth.user_id, headers, req, None).await
}

/// GET /api/v1/hermes/magpie/providers
pub async fn magpie_providers_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let snap = user_router(&state, auth.user_id).snapshot();
    let mut list: Vec<&ProviderConfig> = snap.providers.values().collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    let providers: Vec<MagpieProviderView> = list
        .into_iter()
        .map(|cfg| provider_to_magpie_view(cfg, &snap))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "providers": providers,
            "active_provider": snap.active_provider_id,
            "active_model": snap.active_model,
        })),
    )
        .into_response()
}

/// GET /api/v1/hermes/magpie/providers/{id}
pub async fn magpie_provider_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let snap = user_router(&state, auth.user_id).snapshot();
    let Some(cfg) = snap.providers.get(id.trim()) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "provider_not_found",
            "Provider not found",
        );
    };
    (
        StatusCode::OK,
        Json(json!({
            "provider": provider_to_magpie_view(cfg, &snap),
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

/// PUT / PATCH /api/v1/hermes/magpie/providers/{id}
pub async fn magpie_provider_update(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<MagpieUpsertProviderRequest>,
) -> Response {
    upsert_provider_impl(state, auth.user_id, headers, req, Some(id)).await
}

/// DELETE /api/v1/hermes/magpie/providers/{id}
pub async fn magpie_provider_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let clean_id = id.trim().to_string();
    if clean_id == "local_hermes" {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "protected_provider",
            "Cannot remove built-in local_hermes fallback provider",
        );
    }
    let router = user_router(&state, auth.user_id);
    if !router.remove_provider(&clean_id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "provider_not_found",
            &format!("Provider '{clean_id}' not found"),
        );
    }

    // If another configured provider remains and active fell back to local_hermes, promote it cleanly.
    let snap_mid = router.snapshot();
    if snap_mid.active_provider_id == "local_hermes" {
        let next_configured = snap_mid
            .providers
            .values()
            .filter(|p| {
                p.enabled
                    && p.id != "local_hermes"
                    && p.api_mode != ApiMode::LocalHermes
                    && (!p.credentials.is_empty() || p.no_key_required)
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned();
        if let Some(next_p) = next_configured {
            let _ = router.set_active(&next_p.id, Some(&next_p.default_model));
        }
    }

    persist_user_router(&state, auth.user_id);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "deleted_id": clean_id,
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct MagpieProbeRequest {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
}

/// POST /api/v1/hermes/magpie/providers/{id}/probe
pub async fn magpie_provider_probe(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<MagpieProbeRequest>>,
) -> Response {
    let clean_id = id.trim();
    let u_router = user_router(&state, auth.user_id);
    let snap = u_router.snapshot();
    let Some(cfg) = snap.providers.get(clean_id).cloned() else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "provider_not_found",
            &format!("Provider '{clean_id}' not found"),
        );
    };

    let req_opts = body.map(|b| b.0).unwrap_or_default();
    let model = req_opts
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.default_model)
        .to_string();
    let prompt = req_opts
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Reply with OK.")
        .to_string();

    if cfg.api_mode == ApiMode::LocalHermes {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "provider_id": cfg.id,
                "model": model,
                "latency_ms": 0,
                "reply_preview": "Local Fabushi runtime ready.",
                "error": Value::Null,
            })),
        )
            .into_response();
    }

    let validated = match validate_provider_base_url(&state, &cfg.base_url).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let pinned_client = match crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        Duration::from_secs(10),
        Duration::from_secs(30),
    ) {
        Ok(c) => c,
        Err(err) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "http_client_error",
                &err.to_string(),
            );
        }
    };

    let tmp_router = ProviderRouter::new();
    tmp_router.set_multi_tenant_server_mode(true);
    tmp_router.sync_from_router(&u_router);
    tmp_router.set_fallback_chain(Vec::new());
    tmp_router.set_pinned_http_client(pinned_client);
    tmp_router.set_allow_local_fallback(false);
    tmp_router.register_provider(ProviderConfig {
        enabled: true,
        ..cfg.clone()
    });
    if let Err(err) = tmp_router.set_active(&cfg.id, Some(&model)) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "provider_id": cfg.id,
                "model": model,
                "latency_ms": 0,
                "reply_preview": Value::Null,
                "error": err.to_string(),
            })),
        )
            .into_response();
    }

    let mut prov_req = ProviderRequest::new(model.clone(), vec![ProviderChatMessage::user(prompt)]);
    prov_req.max_tokens = Some(32);
    prov_req.stream = false;

    let started = Instant::now();
    match tmp_router.complete(prov_req, None).await {
        Ok(resp) => {
            u_router.mark_provider_usable(&cfg.id);
            persist_user_router(&state, auth.user_id);
            let latency_ms = started.elapsed().as_millis() as u64;
            let preview: String = resp.content.trim().chars().take(160).collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "provider_id": resp.provider_id,
                    "model": resp.model,
                    "latency_ms": latency_ms,
                    "reply_preview": preview,
                    "error": Value::Null,
                })),
            )
                .into_response()
        }
        Err(err) => {
            if matches!(
                err,
                ProviderError::Authentication(_)
                    | ProviderError::Configuration(_)
                    | ProviderError::Transport(_)
            ) {
                let msg = err.to_string();
                let code = classify_provider_auth_error_code(&msg);
                let reason = format_provider_unavailable_reason(&cfg.id, &msg);
                u_router.mark_provider_unavailable(&cfg.id, code, reason);
                u_router.reconcile_active_provider();
                persist_user_router(&state, auth.user_id);
            }
            let latency_ms = started.elapsed().as_millis() as u64;
            (
                StatusCode::OK,
                Json(json!({
                    "ok": false,
                    "provider_id": cfg.id,
                    "model": model,
                    "latency_ms": latency_ms,
                    "reply_preview": Value::Null,
                    "error": err.to_string(),
                })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct MagpieRefreshProviderRequest {
    #[serde(default = "default_true")]
    pub activate: bool,
    #[serde(default)]
    pub model: Option<String>,
}

/// POST /api/v1/hermes/magpie/providers/{id}/refresh
/// Force-refreshes a provider or subscription's credentials and live availability (re-scanning
/// host-local CLI credentials when running on loopback), clears stale failure state upon recovery,
/// and optionally atomically re-activates it.
pub async fn magpie_provider_refresh(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<MagpieRefreshProviderRequest>>,
) -> Response {
    let clean_id = id.trim();
    if clean_id.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_provider_id",
            "Provider ID must not be empty",
        );
    }
    let req = body.map(|b| b.0).unwrap_or(MagpieRefreshProviderRequest {
        activate: true,
        model: None,
    });
    let _sync_guard = ACTIVATE_SYNC_LOCK.lock().await;
    let router = user_router(&state, auth.user_id);
    {
        let snap_pre = router.snapshot();
        let resolved_id = router
            .resolve_subscription_target_id(clean_id)
            .unwrap_or_else(|| clean_id.to_string());
        if let Some(cfg) = snap_pre.providers.get(&resolved_id)
            && cfg.api_mode != ApiMode::LocalHermes
        {
            if let Err(resp) = validate_provider_base_url(&state, &cfg.base_url).await {
                return resp;
            }
        }
    }
    let rescan_local =
        is_loopback_bind_host(&state.config.host) && state.config.ssrf_allow_private_nets;
    let (target_id, avail, activated) = router
        .refresh_and_verify_provider(clean_id, rescan_local, req.activate, req.model.as_deref())
        .await;
    persist_user_router(&state, auth.user_id);
    let snap = router.snapshot();
    (
        StatusCode::OK,
        Json(json!({
            "ok": avail.usable,
            "provider_id": target_id,
            "usable": avail.usable,
            "activated": activated,
            "active_provider_id": snap.active_provider_id,
            "active_model": snap.active_model,
            "unavailable_code": avail.error_code,
            "unavailable_reason": avail.reason,
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

/// POST /api/v1/hermes/magpie/subscriptions/scan
pub async fn magpie_subscriptions_scan(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let router = user_router(&state, auth.user_id);
    // Only scan host-local OS credential paths when running on a local loopback server.
    // On multi-tenant remote cloud servers (`0.0.0.0`), subscriptions come strictly from each
    // user's client-side `POST /subscriptions/sync` so server OS credentials can never leak.
    let scanned_at_ms =
        if is_loopback_bind_host(&state.config.host) && state.config.ssrf_allow_private_nets {
            let reg = router.refresh_local_subscriptions();
            reg.scanned_at_ms
        } else {
            Utc::now().timestamp_millis()
        };
    let _ = router.verify_all_providers_availability(true).await;
    persist_user_router(&state, auth.user_id);
    let snap = router.snapshot();
    let subscriptions: Vec<Value> = snap
        .subscriptions
        .iter()
        .map(|s| subscription_to_state_json(s, &snap))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "subscriptions": subscriptions,
            "scanned_at_ms": scanned_at_ms,
            "has_active_subscription": router.has_active_subscription(),
            "needs_provider_selection": router.needs_provider_selection(),
        })),
    )
        .into_response()
}

#[derive(Debug, Clone, Deserialize)]
pub struct MagpieSubscriptionsSyncRequest {
    #[serde(default)]
    pub subscriptions: Vec<ClientSubscriptionSyncItem>,
    #[serde(default = "default_true")]
    pub auto_activate: bool,
}

/// POST /api/v1/hermes/magpie/subscriptions/sync
/// Accepts cross-device-safe client-discovered AI subscriptions (e.g. Vertex AI ADC, static
/// remote API keys), rejects loopback proxies and rotating/ephemeral OAuth sessions, prunes any
/// legacy non-cross-device subscription entries, verifies credential availability before
/// auto-activating, persists encrypted at rest, and returns sanitized state.
pub async fn magpie_subscriptions_sync(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MagpieSubscriptionsSyncRequest>,
) -> Response {
    let mut syncable: Vec<ClientSubscriptionSyncItem> = Vec::with_capacity(req.subscriptions.len());
    for mut item in req.subscriptions {
        if !fabushi_harness::gateway::is_cross_device_syncable_subscription(&item) {
            continue;
        }
        if item.account.id.trim().eq_ignore_ascii_case("local_hermes") {
            continue;
        }
        // Strip all internal control headers (`x-adc-*`, `x-codex-*`, `x-vertex-*`)
        // and client filesystem paths (`source_path`) unconditionally from untrusted
        // sync inputs so callers cannot inject token refresh URLs or probe host files.
        item.account.source_path.clear();
        item.raw_headers
            .retain(|k, _| !is_forbidden_internal_provider_header(k));
        item.account
            .headers
            .retain(|k, _| !is_forbidden_internal_provider_header(k));
        if let Some(raw_base) = item
            .account
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if crate::security::ssrf::validate_outbound_url(
                raw_base,
                state.config.ssrf_allow_private_nets,
            )
            .await
            .is_err()
            {
                continue;
            }
        }
        if let Some(tok_url) = item
            .codex_oauth
            .as_ref()
            .and_then(|c| c.token_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if crate::security::ssrf::validate_outbound_url(
                tok_url,
                state.config.ssrf_allow_private_nets,
            )
            .await
            .is_err()
            {
                continue;
            }
        }
        syncable.push(item);
    }
    let synced_count = syncable.len();
    let router = user_router(&state, auth.user_id);
    router.prune_non_cross_device_subscriptions();
    let reg = router.ingest_client_subscriptions(syncable, false);
    let _ = router.verify_all_providers_availability(true).await;
    if req.auto_activate {
        let snap_now = router.snapshot();
        if router.needs_provider_selection() || snap_now.active_provider_id == "local_hermes" {
            if let Some(best_id) = router.find_best_available_subscription() {
                let _ = router.activate_subscription_atomic(&best_id, None);
            }
        }
    }
    router.reconcile_active_provider();
    persist_user_router(&state, auth.user_id);
    let snap_after = router.snapshot();
    let subscriptions: Vec<Value> = snap_after
        .subscriptions
        .iter()
        .map(|s| subscription_to_state_json(s, &snap_after))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "synced_count": synced_count,
            "subscriptions": subscriptions,
            "scanned_at_ms": reg.scanned_at_ms,
            "has_active_subscription": router.has_active_subscription(),
            "needs_provider_selection": router.needs_provider_selection(),
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct ModelsCatalogQuery {
    #[serde(default)]
    pub refresh: bool,
}

/// GET /api/v1/hermes/magpie/models/catalog
/// Fetches and caches the compact live model catalog from `https://models.dev/api.json` on the
/// server so desktop clients get up-to-date model lists in <100ms without downloading 6+ MB directly.
pub async fn magpie_models_catalog_get(
    _auth: AuthBearer,
    Query(q): Query<ModelsCatalogQuery>,
) -> Response {
    let cache_path = std::env::temp_dir().join("fabushi_models_dev_catalog_cache.json");
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(std::time::Duration::from_secs(10)),
        Some(std::time::Duration::from_secs(20)),
    );
    match fabushi_harness::gateway::fetch_models_dev_catalog(&http, Some(&cache_path), q.refresh)
        .await
    {
        Ok(catalog) => (StatusCode::OK, Json(catalog)).into_response(),
        Err(err) => err_resp(StatusCode::BAD_GATEWAY, "models_catalog_fetch_failed", &err),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscriptionAccountDto {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub models: Vec<String>,
    pub active: bool,
    #[serde(default = "default_true")]
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SubscriptionActivateRequest {
    #[serde(default)]
    pub model: Option<String>,
}

/// GET /api/v1/hermes/magpie/subscriptions
pub async fn magpie_subscriptions_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let router = user_router(&state, auth.user_id);
    if router.verify_all_providers_availability(false).await {
        persist_user_router(&state, auth.user_id);
    }
    let current_snap = router.snapshot();
    let subs = current_snap.subscriptions.clone();

    let dtos: Vec<SubscriptionAccountDto> = subs
        .iter()
        .map(|s| {
            let models = if let Some(cfg) = current_snap.providers.get(&s.id) {
                let mut m = vec![cfg.default_model.clone()];
                for fb in &cfg.fallback_models {
                    if !m.contains(fb) {
                        m.push(fb.clone());
                    }
                }
                m
            } else {
                match s.kind {
                    SubscriptionKind::GoogleVertex => vec![
                        "gemini-2.5-flash".to_string(),
                        "gemini-2.5-pro".to_string(),
                    ],
                    SubscriptionKind::CodexChatGpt => {
                        let primary = s
                            .default_model
                            .clone()
                            .filter(|m| {
                                !fabushi_harness::gateway::is_unsupported_chatgpt_codex_model(m)
                            })
                            .unwrap_or_else(|| {
                                fabushi_harness::gateway::DEFAULT_CODEX_CHATGPT_MODEL.to_string()
                            });
                        let mut list = vec![primary];
                        for extra in ["gpt-6.2-sol", "gpt-6.1-sol"] {
                            if !list.iter().any(|m| m.eq_ignore_ascii_case(extra)) {
                                list.push(extra.to_string());
                            }
                        }
                        list
                    }
                    SubscriptionKind::ClaudeCode => vec![
                        "claude-sonnet-4-20250514".to_string(),
                        "claude-3-5-haiku-20241022".to_string(),
                    ],
                    SubscriptionKind::GeminiCodeAssist => {
                        vec!["gemini-2.5-flash".to_string(), "gemini-2.5-pro".to_string()]
                    }
                    _ => s.default_model.clone().into_iter().collect(),
                }
            };

            let avail = ProviderRouter::provider_availability_in_state(&current_snap, &s.id);
            let is_active = avail.usable && s.id == current_snap.active_provider_id;

            SubscriptionAccountDto {
                id: s.id.clone(),
                account_id: s.account_id.clone().or_else(|| s.email.clone()),
                kind: s.kind.as_str().to_string(),
                label: s.label.clone(),
                plan: s.plan.clone(),
                models,
                active: is_active,
                usable: avail.usable,
                unavailable_code: avail.error_code,
                unavailable_reason: avail.reason,
            }
        })
        .collect();

    (StatusCode::OK, Json(dtos)).into_response()
}

static ACTIVATE_SYNC_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// POST /api/v1/hermes/magpie/subscriptions/{id}/activate
pub async fn magpie_subscription_activate(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let req: SubscriptionActivateRequest = if body_bytes.is_empty() {
        SubscriptionActivateRequest::default()
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed activation request JSON: {e}"),
                );
            }
        }
    };

    let _sync_guard = ACTIVATE_SYNC_LOCK.lock().await;
    let router = user_router(&state, auth.user_id);
    let Some(target_id) = router.resolve_subscription_target_id(&id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "subscription_not_found",
            &format!("Subscription or provider '{}' not found", id.trim()),
        );
    };
    {
        let snap_pre = router.snapshot();
        if let Some(cfg) = snap_pre.providers.get(&target_id)
            && cfg.api_mode != ApiMode::LocalHermes
        {
            if let Err(resp) = validate_provider_base_url(&state, &cfg.base_url).await {
                return resp;
            }
        }
    }
    let avail = router.verify_provider_availability(&target_id, true).await;
    if !avail.usable {
        router.reconcile_active_provider();
        persist_user_router(&state, auth.user_id);
        return err_resp(
            StatusCode::BAD_REQUEST,
            "provider_unavailable",
            avail
                .reason
                .as_deref()
                .unwrap_or("该订阅当前不可用，请重新登录授权后再试"),
        );
    }
    let res = router.activate_subscription_atomic(&id, req.model.as_deref());
    match res {
        Ok((cfg, active_model)) => {
            persist_user_router(&state, auth.user_id);
            (
                StatusCode::OK,
                Json(json!({ "status": "ok", "active_provider_id": cfg.id, "active_model": active_model, })),
            ).into_response()
        }
        Err(ProviderError::Authentication(msg)) => {
            router.reconcile_active_provider();
            persist_user_router(&state, auth.user_id);
            err_resp(StatusCode::BAD_REQUEST, "provider_unavailable", &msg)
        }
        Err(err) => err_resp(
            StatusCode::NOT_FOUND,
            "subscription_not_found",
            &err.to_string(),
        ),
    }
}

/// GET /api/v1/hermes/magpie/groups
pub async fn magpie_groups_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let snap = user_router(&state, auth.user_id).snapshot();
    let mut groups: Vec<&RoutingGroup> = snap.routing_groups.values().collect();
    groups.sort_by(|a, b| a.id.cmp(&b.id));
    (
        StatusCode::OK,
        Json(json!({ "routing_groups": groups, "routing_strategy": snap.routing_strategy, })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct MagpieGroupsUpsertRequest {
    #[serde(default)]
    pub group: Option<RoutingGroup>,
    #[serde(default)]
    pub routing_strategy: Option<String>,
    // Allow top-level RoutingGroup fields when `group` wrapper is omitted
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub strategy: Option<RoutingStrategy>,
    #[serde(default)]
    pub members: Option<Vec<fabushi_harness::gateway::RoutingGroupMember>>,
    #[serde(default)]
    pub intent_fast_model: Option<String>,
    #[serde(default)]
    pub intent_deep_model: Option<String>,
    #[serde(default)]
    pub sticky_ttl_ms: Option<i64>,
}

/// POST / PUT /api/v1/hermes/magpie/groups
pub async fn magpie_groups_upsert(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MagpieGroupsUpsertRequest>,
) -> Response {
    let router = user_router(&state, auth.user_id);

    if let Some(raw_strategy) = req.routing_strategy.as_deref() {
        let Some(strategy) = RoutingStrategy::parse(raw_strategy) else {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_routing_strategy",
                &format!("Unsupported routing strategy '{raw_strategy}'"),
            );
        };
        router.set_routing_strategy(strategy);
    }

    let group_opt = if let Some(g) = req.group {
        Some(g)
    } else if let Some(id) = req.id.filter(|s| !s.trim().is_empty()) {
        let mut g = RoutingGroup::new(
            id.clone(),
            req.name.unwrap_or_else(|| id.clone()),
            req.strategy.unwrap_or_default(),
        );
        if let Some(members) = req.members {
            g.members = members;
        }
        g.intent_fast_model = req.intent_fast_model;
        g.intent_deep_model = req.intent_deep_model;
        if let Some(ttl) = req.sticky_ttl_ms {
            g.sticky_ttl_ms = ttl;
        }
        Some(g)
    } else {
        None
    };

    if let Some(group) = group_opt {
        if let Err(err) = router.upsert_routing_group(group) {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_group", &err.to_string());
        }
    } else if req.routing_strategy.is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_group",
            "Expected routing group payload or routing_strategy",
        );
    }

    persist_user_router(&state, auth.user_id);
    let snap = router.snapshot();
    let mut groups: Vec<&RoutingGroup> = snap.routing_groups.values().collect();
    groups.sort_by(|a, b| a.id.cmp(&b.id));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "routing_groups": groups,
            "routing_strategy": snap.routing_strategy,
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct DeleteGroupQuery {
    pub id: Option<String>,
}

/// DELETE /api/v1/hermes/magpie/groups/{id}
pub async fn magpie_group_delete_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    delete_group_impl(&state, auth.user_id, &id)
}

/// DELETE /api/v1/hermes/magpie/groups?id=...
pub async fn magpie_groups_delete_query(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<DeleteGroupQuery>,
) -> Response {
    let Some(id) = q.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_group_id",
            "id query parameter required",
        );
    };
    delete_group_impl(&state, auth.user_id, id)
}

fn delete_group_impl(state: &AppState, user_id: UserId, id: &str) -> Response {
    let router = user_router(state, user_id);
    if !router.delete_routing_group(id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "group_not_found",
            &format!("Routing group '{id}' not found"),
        );
    }
    persist_user_router(state, user_id);
    let snap = router.snapshot();
    let mut groups: Vec<&RoutingGroup> = snap.routing_groups.values().collect();
    groups.sort_by(|a, b| a.id.cmp(&b.id));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "routing_groups": groups,
            "routing_strategy": snap.routing_strategy,
            "state": build_magpie_state_json_for_user(state, user_id),
        })),
    )
        .into_response()
}

/// GET /api/v1/hermes/magpie/masking
pub async fn magpie_masking_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let snap = user_router(&state, auth.user_id).snapshot();
    (StatusCode::OK, Json(snap.masking)).into_response()
}

/// PUT / POST /api/v1/hermes/magpie/masking
pub async fn magpie_masking_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(cfg): Json<MaskingConfig>,
) -> Response {
    let router = user_router(&state, auth.user_id);
    router.set_masking_config(cfg.clone());
    persist_user_router(&state, auth.user_id);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "masking": cfg, "state": build_magpie_state_json_for_user(&state, auth.user_id), })),
    ).into_response()
}

#[derive(Debug, Deserialize)]
pub struct MagpieMaskingPreviewRequest {
    pub text: String,
    #[serde(default)]
    pub config: Option<MaskingConfig>,
}

/// POST /api/v1/hermes/magpie/masking/preview
pub async fn magpie_masking_preview(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MagpieMaskingPreviewRequest>,
) -> Response {
    let cfg = req
        .config
        .unwrap_or_else(|| user_router(&state, auth.user_id).snapshot().masking);
    let engine = MaskingEngine::new(cfg);
    let res = engine.preview_text(&req.text);
    (
        StatusCode::OK,
        Json(json!({
            "masked_text": res.masked_text,
            "hits": res.hits,
            "hit_count": res.hits.len(),
            "blocked": res.blocked,
            "block_reason": res.block_reason,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct MagpieImportRequest {
    pub raw: String,
    #[serde(default)]
    pub activate: bool,
}

fn register_imported_spec(
    router: &ProviderRouter,
    spec: &ImportedProviderSpec,
    activate: bool,
) -> Result<String, ProviderError> {
    if spec.id.trim().eq_ignore_ascii_case("local_hermes") {
        return Err(ProviderError::Configuration(
            "Built-in local_hermes provider cannot be overwritten via import".to_string(),
        ));
    }
    if let Some(ref preset_id) = spec.preset_id {
        let cfg = router.apply_magpie_preset(MagpiePresetApplyInput {
            preset_id: preset_id.clone(),
            region_id: spec.region_id.clone(),
            api_key: spec.api_key.clone(),
            model_override: (!spec.default_model.trim().is_empty())
                .then(|| spec.default_model.clone()),
            base_url_override: (!spec.base_url.trim().is_empty()).then(|| spec.base_url.clone()),
            protocol_override: Some(ApiMode::from_protocol_kind(spec.protocol)),
            custom_headers: HashMap::new(),
            provider_id_override: Some(spec.id.clone()),
            display_name_override: Some(spec.name.clone()),
            activate,
        })?;
        return Ok(cfg.id);
    }

    let mode = ApiMode::from_protocol_kind(spec.protocol);
    let mut credentials = CredentialPool::new();
    if let Some(ref key) = spec.api_key {
        if !key.trim().is_empty() {
            credentials.add_entry(CredentialEntry::new(
                format!("{}_imported_key", spec.id),
                key.trim().to_string(),
                "import",
            ));
        }
    }
    let fallback_models: Vec<String> = spec
        .models
        .iter()
        .filter(|m| *m != &spec.default_model)
        .cloned()
        .collect();
    let cfg = ProviderConfig {
        id: spec.id.clone(),
        name: spec.name.clone(),
        api_mode: mode,
        base_url: spec.base_url.clone(),
        default_model: spec.default_model.clone(),
        headers: HashMap::new(),
        credentials,
        fallback_models,
        timeout_secs: 90,
        enabled: true,
        preset_id: spec.preset_id.clone(),
        region_id: spec.region_id.clone(),
        is_subscription: false,
        no_key_required: spec.api_key.as_ref().is_none_or(|k| k.trim().is_empty()),
        routing_strategy: None,
        cloud_oauth_opted_in: false,
    };
    router.register_provider(cfg);
    for m in spec
        .models
        .iter()
        .chain(std::iter::once(&spec.default_model))
    {
        if m.trim().is_empty() {
            continue;
        }
        router.register_model_profile(ModelProfile {
            id: m.clone(),
            provider_id: spec.id.clone(),
            model: m.clone(),
            api_mode: mode,
            input_cost_per_1m: 0.0,
            output_cost_per_1m: 0.0,
            context_window: 128_000,
            supports_tools: true,
            supports_reasoning: true,
            supports_caching: true,
        });
    }
    if activate {
        router.set_active(&spec.id, Some(&spec.default_model))?;
    }
    Ok(spec.id.clone())
}

/// POST /api/v1/hermes/magpie/import
pub async fn magpie_import(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MagpieImportRequest>,
) -> Response {
    let raw = req.raw.trim();
    if raw.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_import",
            "Import text cannot be empty",
        );
    }

    let specs = if raw.starts_with("magpie://") || raw.starts_with("https://usemagpie.ai/import") {
        match parse_magpie_import_link(raw) {
            Ok(spec) => vec![spec],
            Err(err) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_import_link",
                    &err.to_string(),
                );
            }
        }
    } else {
        parse_dotenv_providers(raw)
    };

    if specs.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "no_providers_found",
            "No valid Magpie import link or .env provider keys were detected",
        );
    }

    for spec in &specs {
        if spec.id.trim().eq_ignore_ascii_case("local_hermes")
            || spec
                .preset_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|p| p.eq_ignore_ascii_case("local_hermes"))
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_provider_id",
                "Built-in local_hermes provider cannot be reassigned to an external API mode or base_url",
            );
        }
        if !spec.base_url.trim().is_empty() {
            if let Err(resp) = validate_provider_base_url(&state, &spec.base_url).await {
                return resp;
            }
        } else if let Some(preset_id) = spec
            .preset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved_url = fabushi_harness::gateway::find_preset(preset_id)
                .and_then(|preset| {
                    fabushi_harness::gateway::resolve_preset_endpoints(
                        &preset.id,
                        spec.region_id.as_deref(),
                        Some(spec.protocol),
                    )
                })
                .map(|r| r.base_url)
                .unwrap_or_default();
            if let Err(resp) = validate_provider_base_url(&state, &resolved_url).await {
                return resp;
            }
        } else if let Err(resp) = validate_provider_base_url(&state, &spec.base_url).await {
            return resp;
        }
        if let Some(chat_url) = spec
            .chat_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(resp) = validate_provider_base_url(&state, chat_url).await {
                return resp;
            }
        }
    }

    let router = user_router(&state, auth.user_id);
    let snap_before = router.snapshot();
    let mut imported_ids = Vec::with_capacity(specs.len());
    for (idx, spec) in specs.iter().enumerate() {
        let should_activate = req.activate && idx == 0;
        match register_imported_spec(&router, spec, should_activate) {
            Ok(pid) => {
                if let Some(cfg) = router.snapshot().providers.get(&pid).cloned()
                    && cfg.api_mode != ApiMode::LocalHermes
                {
                    if let Err(resp) = validate_provider_base_url(&state, &cfg.base_url).await {
                        if let Some(prev) = snap_before.providers.get(&pid).cloned() {
                            router.register_provider(prev);
                        } else {
                            router.remove_provider(&pid);
                        }
                        router.reconcile_active_provider();
                        return resp;
                    }
                }
                imported_ids.push(pid);
            }
            Err(err) => {
                return err_resp(StatusCode::BAD_REQUEST, "import_failed", &err.to_string());
            }
        }
    }

    persist_user_router(&state, auth.user_id);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "imported_count": imported_ids.len(),
            "imported_provider_ids": imported_ids,
            "state": build_magpie_state_json_for_user(&state, auth.user_id),
        })),
    )
        .into_response()
}

// ============================================================================
// Built-in Magpie & OpenCode-Compatible Metered Inference Gateway
// ============================================================================

const PUBLIC_FREE_WORKSPACE_ID: &str = "ws_public_free";

#[derive(Clone, Copy, PartialEq, Eq)]
enum GatewayResponseFormat {
    ChatCompletions,
    Responses,
    AnthropicMessages,
    GeminiGenerateContent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GatewayRouteScope {
    MagpieLegacy,
    InferenceHosted,
    InferenceGo,
}

#[derive(Debug, Clone)]
enum GatewayCaller {
    Authenticated(BillingCaller),
    PublicFree {
        workspace_id: String,
        user_id: UserId,
    },
}

impl GatewayCaller {
    fn workspace_id(&self) -> &str {
        match self {
            Self::Authenticated(c) => &c.workspace_id,
            Self::PublicFree { workspace_id, .. } => workspace_id,
        }
    }

    fn user_id(&self) -> UserId {
        match self {
            Self::Authenticated(c) => c.user_id,
            Self::PublicFree { user_id, .. } => *user_id,
        }
    }

    fn api_key_id(&self) -> Option<String> {
        match self {
            Self::Authenticated(c) => c.api_key_id.clone(),
            Self::PublicFree { .. } => None,
        }
    }

    fn is_service_account(&self) -> bool {
        match self {
            Self::Authenticated(c) => c.is_service_account,
            Self::PublicFree { .. } => false,
        }
    }

    fn authenticated(&self) -> Option<&BillingCaller> {
        match self {
            Self::Authenticated(c) => Some(c),
            Self::PublicFree { .. } => None,
        }
    }
}

/// RAII guard guaranteeing zero quota reservation leaks on upstream errors, panics, timeouts,
/// or client-aborted SSE streams.
struct ReservationGuard {
    db: Arc<crate::db::ServerDatabase>,
    reservation_id: Option<String>,
}

impl ReservationGuard {
    fn new(db: Arc<crate::db::ServerDatabase>, reservation_id: String) -> Self {
        Self {
            db,
            reservation_id: Some(reservation_id),
        }
    }

    fn reservation_id(&self) -> Option<&str> {
        self.reservation_id.as_deref()
    }

    fn mark_captured(&mut self) {
        self.reservation_id = None;
    }

    fn release_now(&mut self) {
        if let Some(res_id) = self.reservation_id.take() {
            let _ = self.db.billing_release_reservation(&res_id);
        }
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

struct MeteringContext {
    guard: ReservationGuard,
    provider_id: String,
    model_id: String,
    api_key_id: Option<String>,
    session_id: Option<String>,
    custom_cost_override: Option<ModelCostOverride>,
    estimated_prompt_tokens: u64,
    upstream_cost_multiplier_bps: Option<u32>,
    caller_kind: &'static str,
    started_at: Instant,
}

struct SettledGatewayResponse {
    unified: UnifiedResponse,
    tokens: OpenCodeTokenBreakdown,
    upstream_id: Option<String>,
    provider_resp_for_legacy: Option<ProviderResponse>,
}

fn env_trimmed(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn compute_route_upstream_cost_micros(
    model_id: &str,
    tokens: &OpenCodeTokenBreakdown,
    custom_cost_override: Option<&ModelCostOverride>,
    multiplier_bps: Option<u32>,
) -> Option<i64> {
    let bps = multiplier_bps?;
    let (list_cost_micros, _) =
        calculate_token_cost_micros(model_id, tokens, custom_cost_override);
    Some(compute_upstream_cost_micros(list_cost_micros, bps))
}

fn zero_cost_override() -> ModelCostOverride {
    ModelCostOverride {
        input_per_million_micros: 0,
        output_per_million_micros: 0,
        reasoning_per_million_micros: Some(0),
        cache_read_per_million_micros: 0,
        cache_write_5m_per_million_micros: 0,
        cache_write_1h_per_million_micros: 0,
        long_context: None,
    }
}

fn is_curated_free_model(model: &str) -> bool {
    lookup_model(model).is_some_and(|m| m.is_free)
}

fn extract_gateway_raw_token(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(auth_hdr) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = auth_hdr
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some((tok.to_string(), false));
        }
    }
    if let Some(key_hdr) = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some((key_hdr.to_string(), false));
    }
    if let Some(goog_hdr) = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some((goog_hdr.to_string(), true));
    }
    None
}

fn extract_client_attestation(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-opencode-client")
        .or_else(|| headers.get("x-fabushi-client"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_gateway_session_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-opencode-session")
        .or_else(|| headers.get("x-session-id"))
        .or_else(|| headers.get("session-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_gateway_request_id(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .or_else(|| headers.get("idempotency-key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("gw_{}", Uuid::new_v4().simple()))
}

fn public_free_user_id(headers: &HeaderMap) -> UserId {
    use sha2::{Digest, Sha256};

    let client_ip = headers
        .get("cf-connecting-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match client_ip {
        Some(ip) => {
            let digest = Sha256::digest(ip.as_bytes());
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&digest[..8]);
            let hashed = (u64::from_be_bytes(bytes) & 0x3FFF_FFFF_FFFF_FFFF) | 1;
            UserId(hashed)
        }
        None => UserId(0),
    }
}

fn ensure_public_free_workspace(db: &crate::db::ServerDatabase) -> Result<(), Response> {
    let now_ms = Utc::now().timestamp_millis();
    db.pool()
        .with_transaction(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO billing_workspaces (
                    workspace_id, owner_user_id, name, plan_tier, currency,
                    credit_balance_micros, credit_limit_micros, invoiced_billing,
                    extra_usage_enabled, pay_sub_with_credit, allow_training_models,
                    created_at_ms, updated_at_ms
                 ) VALUES (?1, 0, 'Public Free Tier', 'free', 'USD', 0, 0, 0, 0, 0, 0, ?2, ?2)",
                rusqlite::params![PUBLIC_FREE_WORKSPACE_ID, now_ms],
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            Ok(())
        })
        .map_err(|e| {
            err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "billing_db_error",
                &e.to_string(),
            )
        })
}

fn client_attestation_required_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": {
                "code": "client_attestation_required",
                "type": "forbidden_error",
                "message": "Free-tier models require an attested OpenCode or Fabushi client"
            }
        })),
    )
        .into_response()
}

fn resolve_gateway_caller(
    headers: &HeaderMap,
    state: &AppState,
    required_scope: ApiKeyResourceScope,
    scope: GatewayRouteScope,
    requested_model: Option<&str>,
) -> Result<GatewayCaller, Response> {
    let raw_tok = extract_gateway_raw_token(headers);
    let attestation = extract_client_attestation(headers);

    if let Some((tok, from_goog_hdr)) = raw_tok {
        if tok.eq_ignore_ascii_case("public") {
            if attestation.is_none() {
                return Err(client_attestation_required_response());
            }
            if scope == GatewayRouteScope::InferenceGo {
                return Err(err_resp(
                    StatusCode::UNAUTHORIZED,
                    "auth_required",
                    "Authenticated Fabushi Go account is required for Go inference routes",
                ));
            }
            if let Some(model) = requested_model {
                if !is_curated_free_model(model) {
                    return Err(err_resp(
                        StatusCode::UNAUTHORIZED,
                        "auth_required",
                        "Authentication is required for paid models",
                    ));
                }
            }
            ensure_public_free_workspace(&state.db)?;
            return Ok(GatewayCaller::PublicFree {
                workspace_id: PUBLIC_FREE_WORKSPACE_ID.to_string(),
                user_id: public_free_user_id(headers),
            });
        }

        if from_goog_hdr {
            let mut normalized = headers.clone();
            if let Ok(val) = HeaderValue::from_str(&tok) {
                normalized.insert("x-api-key", val);
            }
            let caller = resolve_billing_caller(&normalized, state, required_scope)?;
            return Ok(GatewayCaller::Authenticated(caller));
        }

        let caller = resolve_billing_caller(headers, state, required_scope)?;
        return Ok(GatewayCaller::Authenticated(caller));
    }

    // No Authorization / x-api-key / x-goog-api-key token supplied
    match requested_model {
        Some(model) if scope != GatewayRouteScope::InferenceGo && is_curated_free_model(model) => {
            if attestation.is_none() {
                return Err(client_attestation_required_response());
            }
            ensure_public_free_workspace(&state.db)?;
            Ok(GatewayCaller::PublicFree {
                workspace_id: PUBLIC_FREE_WORKSPACE_ID.to_string(),
                user_id: public_free_user_id(headers),
            })
        }
        None if scope == GatewayRouteScope::InferenceHosted => {
            if attestation.is_some() {
                ensure_public_free_workspace(&state.db)?;
                Ok(GatewayCaller::PublicFree {
                    workspace_id: PUBLIC_FREE_WORKSPACE_ID.to_string(),
                    user_id: public_free_user_id(headers),
                })
            } else {
                Err(client_attestation_required_response())
            }
        }
        _ => Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "missing_token",
            "Authenticated Bearer token or x-api-key is required for AI gateway endpoints",
        )),
    }
}

fn map_billing_rejection(rej: BillingRejection) -> Response {
    match rej {
        BillingRejection::PolicyBudgetExceeded {
            policy_id,
            resets_at,
            resets_at_ms,
            retry_after_secs,
        } => {
            tracing::info!(%policy_id, %resets_at, "gateway request rejected by workspace budget policy");
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": {
                        "code": "policy_budget_exceeded",
                        "type": "rate_limit_error",
                        "message": "Policy budget exceeded",
                        "metadata": { "resetsAt": resets_at, "resetsAtMs": resets_at_ms, }
                    }
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
        BillingRejection::FreeLimitExceeded {
            workspace_id,
            resets_at,
            resets_at_ms,
            retry_after_secs,
        } => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": {
                        "code": "provider.free-limit",
                        "type": "rate_limit_error",
                        "message": "Free tier daily usage limit exceeded",
                        "metadata": {
                            "workspaceId": workspace_id,
                            "resetsAt": resets_at,
                            "resetsAtMs": resets_at_ms,
                        }
                    }
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
        BillingRejection::GoLimitExceeded {
            workspace_id,
            workspace_name,
            limit_name,
            resets_at,
            resets_at_ms,
            retry_after_secs,
        } => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": {
                        "code": "provider.go-limit",
                        "type": "rate_limit_error",
                        "message": format!("Fabushi Go {limit_name} allowance limit exceeded"),
                        "metadata": {
                            "workspace": workspace_name,
                            "workspaceId": workspace_id,
                            "limitName": limit_name,
                            "resetsAt": resets_at,
                            "resetsAtMs": resets_at_ms,
                        }
                    }
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
        BillingRejection::InsufficientFunds {
            workspace_id,
            available_micros,
            required_micros,
        } => (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({
                "error": {
                    "code": "insufficient_funds",
                    "type": "billing_error",
                    "message": "Insufficient account funds",
                    "metadata": {
                        "workspaceId": workspace_id,
                        "availableMicros": available_micros,
                        "requiredMicros": required_micros,
                    }
                }
            })),
        )
            .into_response(),
        BillingRejection::EntitlementRequired { reason } => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": {
                    "code": "EntitlementError",
                    "type": "entitlement_error",
                    "message": reason,
                }
            })),
        )
            .into_response(),
        BillingRejection::Database(msg) => {
            err_resp(StatusCode::INTERNAL_SERVER_ERROR, "billing_db_error", &msg)
        }
    }
}

/// Detects Workspace BYOK routing (`console-<slug>/<model>` or `x-opencode-provider: console-<slug>`).
/// Returns `(slug, stripped_upstream_model)`.
fn detect_console_byok(headers: &HeaderMap, model: &str) -> Option<(String, String)> {
    let trimmed = model.trim();
    if let Some((prefix, rest)) = trimmed.split_once('/') {
        let lower_prefix = prefix.trim().to_ascii_lowercase();
        if let Some(slug) = lower_prefix.strip_prefix("console-") {
            let clean_slug = slug.trim();
            let clean_model = rest.trim();
            if !clean_slug.is_empty() && !clean_model.is_empty() {
                return Some((clean_slug.to_string(), clean_model.to_string()));
            }
        }
    }
    if let Some(hdr_prov) = headers
        .get("x-opencode-provider")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = hdr_prov.to_ascii_lowercase();
        if let Some(slug) = lower.strip_prefix("console-") {
            let clean_slug = slug.trim();
            if !clean_slug.is_empty() {
                let expected_prefix = format!("console-{clean_slug}/");
                let clean_model = if trimmed.to_ascii_lowercase().starts_with(&expected_prefix) {
                    trimmed[expected_prefix.len()..].trim().to_string()
                } else {
                    trimmed.to_string()
                };
                return Some((clean_slug.to_string(), clean_model));
            }
        }
    }
    None
}

fn estimate_request_tokens(req: &UnifiedRequest) -> OpenCodeTokenBreakdown {
    let mut char_count = req.system_prompt.len();
    for m in &req.messages {
        char_count = char_count.saturating_add(m.content.len());
    }
    let est_input = ((char_count / 4) as u64).max(16);
    let est_output = u64::from(req.max_tokens.unwrap_or(256).clamp(16, 1024));
    OpenCodeTokenBreakdown {
        input: est_input,
        output: est_output,
        ..Default::default()
    }
}

fn inject_usage_cost_envelope(target: &mut Value, envelope: &UsageCostEnvelope) {
    let opencode_val = serde_json::to_value(&envelope.opencode).unwrap_or_else(|_| json!({}));
    if let Some(usage_obj) = target.get_mut("usage").and_then(Value::as_object_mut) {
        usage_obj.insert("cost".to_string(), json!(envelope.cost));
        usage_obj.insert("opencode".to_string(), opencode_val);
    } else if let Some(root_obj) = target.as_object_mut() {
        root_obj.insert(
            "usage".to_string(),
            json!({ "cost": envelope.cost, "opencode": opencode_val, }),
        );
    }
}

fn parse_gemini_model_action(model_action: &str) -> Result<(String, bool), String> {
    let cleaned = model_action.trim().trim_start_matches('/');
    let Some((model_raw, action_raw)) = cleaned.rsplit_once(':') else {
        return Err(
            "Invalid Gemini model path; expected `<model>:generateContent` or `<model>:streamGenerateContent`"
                .to_string(),
        );
    };
    let model = model_raw
        .trim()
        .strip_prefix("models/")
        .unwrap_or(model_raw.trim());
    if model.is_empty() {
        return Err("Missing model name in Gemini path".to_string());
    }
    match action_raw.trim() {
        "generateContent" => Ok((model.to_string(), false)),
        "streamGenerateContent" => Ok((model.to_string(), true)),
        other => Err(format!(
            "Unsupported Gemini action `{other}`; expected `generateContent` or `streamGenerateContent`"
        )),
    }
}

fn inbound_gemini_to_unified(
    model: &str,
    stream: bool,
    body: &Value,
) -> Result<UnifiedRequest, String> {
    let mut system_parts = Vec::new();
    if let Some(sys) = body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"))
    {
        if let Some(parts) = sys.get("parts").and_then(Value::as_array) {
            for p in parts {
                if let Some(t) = p.get("text").and_then(Value::as_str) {
                    if !t.is_empty() {
                        system_parts.push(t.to_string());
                    }
                }
            }
        } else if let Some(t) = sys.as_str() {
            if !t.is_empty() {
                system_parts.push(t.to_string());
            }
        }
    }

    let mut messages = Vec::new();
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for turn in contents {
            let role_raw = turn.get("role").and_then(Value::as_str).unwrap_or("user");
            let mut text_parts = Vec::new();
            let mut reasoning_parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut images = Vec::new();

            if let Some(parts) = turn.get("parts").and_then(Value::as_array) {
                for (idx, part) in parts.iter().enumerate() {
                    let is_thought = part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        if is_thought {
                            reasoning_parts.push(t.to_string());
                        } else {
                            text_parts.push(t.to_string());
                        }
                    }
                    if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
                    {
                        if let (Some(mime), Some(data)) = (
                            inline
                                .get("mimeType")
                                .or_else(|| inline.get("mime_type"))
                                .and_then(Value::as_str),
                            inline.get("data").and_then(Value::as_str),
                        ) {
                            images.push(UnifiedImageAttachment {
                                mime_type: mime.to_string(),
                                data_base64: data.to_string(),
                                filename: None,
                            });
                        }
                    }
                    if let Some(fc) = part
                        .get("functionCall")
                        .or_else(|| part.get("function_call"))
                    {
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let args = fc
                            .get("args")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "{}".to_string());
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_gem_{idx}"));
                        tool_calls.push(UnifiedToolCall {
                            id,
                            name,
                            arguments: args,
                            thought_signature: None,
                        });
                    }
                    if let Some(fr) = part
                        .get("functionResponse")
                        .or_else(|| part.get("function_response"))
                    {
                        let name = fr.get("name").and_then(Value::as_str).map(str::to_string);
                        let content = fr
                            .get("response")
                            .map(|v| {
                                v.as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| v.to_string())
                            })
                            .unwrap_or_default();
                        messages.push(UnifiedMessage {
                            role: UnifiedRole::Tool,
                            content,
                            name,
                            tool_call_id: fr.get("id").and_then(Value::as_str).map(str::to_string),
                            tool_calls: Vec::new(),
                            reasoning: None,
                            images: Vec::new(),
                            audio: Vec::new(),
                        });
                    }
                }
            }

            if !text_parts.is_empty()
                || !reasoning_parts.is_empty()
                || !tool_calls.is_empty()
                || !images.is_empty()
            {
                let role = if role_raw.eq_ignore_ascii_case("model")
                    || role_raw.eq_ignore_ascii_case("assistant")
                {
                    UnifiedRole::Assistant
                } else {
                    UnifiedRole::User
                };
                messages.push(UnifiedMessage {
                    role,
                    content: text_parts.join("\n"),
                    name: None,
                    tool_call_id: None,
                    tool_calls,
                    reasoning: (!reasoning_parts.is_empty()).then(|| reasoning_parts.join("\n")),
                    images,
                    audio: Vec::new(),
                });
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(tool_arr) = body.get("tools").and_then(Value::as_array) {
        for t in tool_arr {
            if let Some(decls) = t
                .get("functionDeclarations")
                .or_else(|| t.get("function_declarations"))
                .and_then(Value::as_array)
            {
                for d in decls {
                    if let Some(name) = d.get("name").and_then(Value::as_str) {
                        tools.push(UnifiedToolSpec {
                            name: name.to_string(),
                            description: d
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            parameters: d.get("parameters").cloned().unwrap_or_else(|| json!({})),
                        });
                    }
                }
            }
        }
    }

    let gen_cfg = body
        .get("generationConfig")
        .or_else(|| body.get("generation_config"));
    let temperature = gen_cfg
        .and_then(|c| c.get("temperature"))
        .and_then(Value::as_f64)
        .map(|f| f as f32);
    let max_tokens = gen_cfg
        .and_then(|c| {
            c.get("maxOutputTokens")
                .or_else(|| c.get("max_output_tokens"))
        })
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let thinking_budget_tokens = gen_cfg
        .and_then(|c| c.get("thinkingConfig").or_else(|| c.get("thinking_config")))
        .and_then(|tc| {
            tc.get("thinkingBudget")
                .or_else(|| tc.get("thinking_budget"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .or_else(|| {
                    tc.get("thinkingLevel")
                        .or_else(|| tc.get("thinking_level"))
                        .and_then(Value::as_str)
                        .and_then(|lvl| match lvl.trim().to_ascii_lowercase().as_str() {
                            "minimal" => Some(256),
                            "low" => Some(1024),
                            "medium" => Some(4096),
                            "high" | "xhigh" | "max" => Some(12_288),
                            _ => None,
                        })
                })
        });

    Ok(UnifiedRequest {
        model: model.to_string(),
        system_prompt: system_parts.join("\n\n"),
        messages,
        tools,
        temperature,
        max_tokens,
        thinking_budget_tokens,
        stream,
    })
}

fn unified_to_gemini_json(resp: &UnifiedResponse) -> Value {
    let mut parts = Vec::new();
    if let Some(ref reason) = resp.reasoning {
        if !reason.is_empty() {
            parts.push(json!({ "thought": true, "text": reason }));
        }
    }
    if !resp.content.is_empty() || resp.tool_calls.is_empty() {
        parts.push(json!({ "text": resp.content }));
    }
    for tc in &resp.tool_calls {
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        parts.push(json!({ "functionCall": { "id": tc.id, "name": tc.name, "args": args, } }));
    }
    let finish_reason = match resp.finish_reason.as_str() {
        "stop" | "" => "STOP",
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        other => other,
    };
    let total_tokens = if resp.usage.total_tokens > 0 {
        resp.usage.total_tokens
    } else {
        resp.usage
            .input_tokens
            .saturating_add(resp.usage.output_tokens)
    };
    json!({
        "candidates": [{
            "index": 0,
            "content": { "role": "model", "parts": parts, },
            "finishReason": finish_reason,
        }],
        "usageMetadata": {
            "promptTokenCount": resp.usage.input_tokens,
            "candidatesTokenCount": resp.usage.output_tokens,
            "cachedContentTokenCount": resp.usage.cache_read_tokens,
            "totalTokenCount": total_tokens,
        },
        "modelVersion": resp.model,
    })
}

fn unified_to_provider_request(req: UnifiedRequest) -> ProviderRequest {
    let mut system_tiers = Vec::new();
    let mut messages = Vec::with_capacity(req.messages.len());

    if !req.system_prompt.trim().is_empty() {
        system_tiers.push(
            gpui_telegram_agent::hermes::providers::SystemPromptTier::volatile(
                "gateway_system",
                req.system_prompt,
            ),
        );
    }

    for msg in req.messages {
        match msg.role {
            UnifiedRole::System => {
                if !msg.content.trim().is_empty() {
                    system_tiers.push(
                        gpui_telegram_agent::hermes::providers::SystemPromptTier::volatile(
                            "system_msg",
                            msg.content,
                        ),
                    );
                }
            }
            UnifiedRole::User => messages.push(ProviderChatMessage {
                role: ProviderMessageRole::User,
                content: msg.content,
                name: msg.name,
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning: None,
                cache_control: None,
                images: msg
                    .images
                    .into_iter()
                    .map(|img| gpui_telegram_agent::hermes::HermesImageAttachment {
                        mime_type: img.mime_type,
                        data_base64: img.data_base64,
                        filename: img.filename,
                    })
                    .collect(),
                audio: msg
                    .audio
                    .into_iter()
                    .map(|aud| gpui_telegram_agent::hermes::HermesAudioAttachment {
                        mime_type: aud.mime_type,
                        data_base64: aud.data_base64,
                        filename: aud.filename,
                    })
                    .collect(),
                phase: None,
            }),
            UnifiedRole::Assistant => messages.push(ProviderChatMessage {
                role: ProviderMessageRole::Assistant,
                content: msg.content,
                name: msg.name,
                tool_call_id: None,
                tool_calls: msg
                    .tool_calls
                    .into_iter()
                    .map(|tc| ProviderToolCall {
                        id: tc.id,
                        name: tc.name,
                        arguments: tc.arguments,
                        thought_signature: tc.thought_signature,
                    })
                    .collect(),
                reasoning: msg.reasoning,
                cache_control: None,
                images: Vec::new(),
                audio: Vec::new(),
                phase: None,
            }),
            UnifiedRole::Tool => messages.push(ProviderChatMessage {
                role: ProviderMessageRole::Tool,
                content: msg.content,
                name: msg.name,
                tool_call_id: msg.tool_call_id,
                tool_calls: Vec::new(),
                reasoning: None,
                cache_control: None,
                images: Vec::new(),
                audio: Vec::new(),
                phase: None,
            }),
        }
    }

    let tools = req
        .tools
        .into_iter()
        .map(|t: UnifiedToolSpec| ProviderToolSpec {
            name: t.name,
            description: t.description,
            parameters: t.parameters,
        })
        .collect();

    ProviderRequest {
        model: req.model,
        system_tiers,
        messages,
        tools,
        temperature: req.temperature,
        max_tokens: req.max_tokens,
        thinking_budget_tokens: req.thinking_budget_tokens,
        stream: req.stream,
        metadata: json!({ "source": "magpie_gateway" }),
    }
}

fn provider_response_to_unified(resp: &ProviderResponse) -> UnifiedResponse {
    UnifiedResponse {
        provider_id: resp.provider_id.clone(),
        model: resp.model.clone(),
        content: resp.content.clone(),
        reasoning: resp.reasoning.clone(),
        tool_calls: resp
            .tool_calls
            .iter()
            .map(|tc| UnifiedToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
                thought_signature: tc.thought_signature.clone(),
            })
            .collect(),
        finish_reason: resp.finish_reason.clone(),
        usage: UnifiedUsage {
            input_tokens: resp.usage.input_tokens,
            output_tokens: resp.usage.output_tokens,
            cache_read_tokens: resp.usage.cache_read_tokens,
            total_tokens: resp.usage.total_tokens,
        },
    }
}

fn provider_response_tokens(resp: &ProviderResponse) -> OpenCodeTokenBreakdown {
    OpenCodeTokenBreakdown {
        input: resp.usage.input_tokens,
        output: resp.usage.output_tokens,
        reasoning: 0,
        cache_read: resp.usage.cache_read_tokens,
        cache_write_5m: resp.usage.cache_creation_tokens,
        cache_write_1h: 0,
    }
}

fn extract_six_bucket_tokens_from_json(
    val: &Value,
    wire: GatewayResponseFormat,
    fallback: &UnifiedUsage,
) -> OpenCodeTokenBreakdown {
    match wire {
        GatewayResponseFormat::ChatCompletions => {
            let u = val.get("usage");
            let input = u
                .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("input_tokens")))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.input_tokens);
            let output = u
                .and_then(|u| {
                    u.get("completion_tokens")
                        .or_else(|| u.get("output_tokens"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(fallback.output_tokens);
            let reasoning = u
                .and_then(|u| u.pointer("/completion_tokens_details/reasoning_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| u.pointer("/prompt_tokens_details/cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.cache_read_tokens);
            OpenCodeTokenBreakdown {
                input,
                output,
                reasoning,
                cache_read,
                cache_write_5m: 0,
                cache_write_1h: 0,
            }
        }
        GatewayResponseFormat::Responses => {
            let u = val.get("usage");
            let input = u
                .and_then(|u| u.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.input_tokens);
            let output = u
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.output_tokens);
            let reasoning = u
                .and_then(|u| u.pointer("/output_tokens_details/reasoning_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| u.pointer("/input_tokens_details/cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.cache_read_tokens);
            OpenCodeTokenBreakdown {
                input,
                output,
                reasoning,
                cache_read,
                cache_write_5m: 0,
                cache_write_1h: 0,
            }
        }
        GatewayResponseFormat::AnthropicMessages => {
            let u = val.get("usage");
            let input = u
                .and_then(|u| u.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.input_tokens);
            let output = u
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.output_tokens);
            let cache_read = u
                .and_then(|u| u.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(fallback.cache_read_tokens);
            let cache_write_5m = u
                .and_then(|u| {
                    u.pointer("/cache_creation/ephemeral_5m_input_tokens")
                        .or_else(|| u.get("cache_creation_input_tokens"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write_1h = u
                .and_then(|u| u.pointer("/cache_creation/ephemeral_1h_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            OpenCodeTokenBreakdown {
                input,
                output,
                reasoning: 0,
                cache_read,
                cache_write_5m,
                cache_write_1h,
            }
        }
        GatewayResponseFormat::GeminiGenerateContent => {
            let u = val
                .get("usageMetadata")
                .or_else(|| val.get("usage_metadata"))
                .or_else(|| val.pointer("/response/usageMetadata"));
            let input = u
                .and_then(|u| {
                    u.get("promptTokenCount")
                        .or_else(|| u.get("prompt_token_count"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(fallback.input_tokens);
            let output = u
                .and_then(|u| {
                    u.get("candidatesTokenCount")
                        .or_else(|| u.get("candidates_token_count"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(fallback.output_tokens);
            let reasoning = u
                .and_then(|u| {
                    u.get("thoughtsTokenCount")
                        .or_else(|| u.get("thoughts_token_count"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = u
                .and_then(|u| {
                    u.get("cachedContentTokenCount")
                        .or_else(|| u.get("cached_content_token_count"))
                })
                .and_then(Value::as_u64)
                .unwrap_or(fallback.cache_read_tokens);
            OpenCodeTokenBreakdown {
                input,
                output,
                reasoning,
                cache_read,
                cache_write_5m: 0,
                cache_write_1h: 0,
            }
        }
    }
}

fn map_gateway_provider_error(err: ProviderError, router: &ProviderRouter) -> Response {
    match err {
        ProviderError::Configuration(msg) => {
            let needs_sel = router.needs_provider_selection();
            let status = if needs_sel {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::BAD_REQUEST
            };
            (
                status,
                Json(json!({
                    "type": "error",
                    "error": {
                        "code": if needs_sel { "provider_not_configured" } else { "configuration_error" },
                        "type": "configuration_error",
                        "message": msg,
                        "needs_provider_selection": needs_sel,
                        "action": if needs_sel { Some("hermes:open_ai_providers") } else { None },
                    }
                })),
            ).into_response()
        }
        ProviderError::Authentication(msg) => {
            err_resp(StatusCode::UNAUTHORIZED, "authentication_error", &msg)
        }
        ProviderError::RateLimited { message, .. } => err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_exceeded",
            &message,
        ),
        other => err_resp(
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            &other.to_string(),
        ),
    }
}

struct StreamSseState {
    emitted_role: bool,
    emitted_text: bool,
    emitted_thinking: bool,
    emitted_tools: bool,
    emitted_output_bytes: usize,
    emitted_reasoning_bytes: usize,
    tool_index: usize,
    ttft_ms: Option<i64>,
}

impl StreamSseState {
    fn new() -> Self {
        Self {
            emitted_role: false,
            emitted_text: false,
            emitted_thinking: false,
            emitted_tools: false,
            emitted_output_bytes: 0,
            emitted_reasoning_bytes: 0,
            tool_index: 0,
            ttft_ms: None,
        }
    }
}

struct AbortTaskOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> Drop for AbortTaskOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Settles partial streaming output fairly if the HTTP client disconnects before completion
/// while preventing double-charging on normal completion and releasing cleanly when 0 bytes
/// were emitted or upstream errored prior to output.
struct StreamDisconnectSettler {
    db: Arc<crate::db::ServerDatabase>,
    metering: Option<MeteringContext>,
    emitted_output_bytes: usize,
    emitted_reasoning_bytes: usize,
    ttft_ms: Option<i64>,
    settled: bool,
}

impl StreamDisconnectSettler {
    fn new(db: Arc<crate::db::ServerDatabase>, metering: Option<MeteringContext>) -> Self {
        Self {
            db,
            metering,
            emitted_output_bytes: 0,
            emitted_reasoning_bytes: 0,
            ttft_ms: None,
            settled: false,
        }
    }

    fn sync_progress(&mut self, st: &StreamSseState) {
        self.emitted_output_bytes = st.emitted_output_bytes;
        self.emitted_reasoning_bytes = st.emitted_reasoning_bytes;
        self.ttft_ms = st.ttft_ms;
    }

    fn mark_settled(&mut self) {
        self.settled = true;
    }

    fn release_on_upstream_error(&mut self) {
        self.settled = true;
        if let Some(ref mut ctx) = self.metering {
            ctx.guard.release_now();
        }
    }
}

impl Drop for StreamDisconnectSettler {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let Some(mut ctx) = self.metering.take() else {
            return;
        };
        let total_emitted = self
            .emitted_output_bytes
            .saturating_add(self.emitted_reasoning_bytes);
        if total_emitted == 0 {
            ctx.guard.release_now();
            return;
        }
        let Some(res_id) = ctx.guard.reservation_id().map(str::to_string) else {
            return;
        };
        let tokens = estimate_partial_stream_tokens(
            ctx.estimated_prompt_tokens,
            self.emitted_output_bytes,
            self.emitted_reasoning_bytes,
        );
        let duration_ms = i64::try_from(ctx.started_at.elapsed().as_millis()).ok();
        let upstream_cost_micros = compute_route_upstream_cost_micros(
            &ctx.model_id,
            &tokens,
            ctx.custom_cost_override.as_ref(),
            ctx.upstream_cost_multiplier_bps,
        );
        let req = CaptureUsageRequest {
            reservation_id: res_id.clone(),
            provider_response_id: format!("{res_id}:partial_disconnect"),
            api_key_id: ctx.api_key_id.clone(),
            session_id: ctx.session_id.clone(),
            provider_id: ctx.provider_id.clone(),
            model_id: ctx.model_id.clone(),
            tokens,
            custom_cost_override: ctx.custom_cost_override.clone(),
            ttft_ms: self.ttft_ms,
            duration_ms,
            now_ms: Utc::now().timestamp_millis(),
        };
        match self.db.billing_capture_partial_stream_usage(
            &req,
            upstream_cost_micros,
            ctx.caller_kind,
        ) {
            Ok(_) => {
                ctx.guard.mark_captured();
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    reservation_id = %res_id,
                    "billing_capture_partial_stream_usage failed on disconnect; releasing reservation"
                );
                ctx.guard.release_now();
            }
        }
    }
}

fn format_sse_delta(
    format: GatewayResponseFormat,
    id: &str,
    model: &str,
    delta: &str,
    created: i64,
) -> String {
    match format {
        GatewayResponseFormat::ChatCompletions => {
            let chunk = json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{ "index": 0, "delta": { "content": delta }, "finish_reason": Value::Null }]
            });
            format!("data: {chunk}\n\n")
        }
        GatewayResponseFormat::Responses => {
            let chunk =
                json!({ "type": "response.output_text.delta", "response_id": id, "delta": delta });
            format!("event: response.output_text.delta\ndata: {chunk}\n\n")
        }
        GatewayResponseFormat::AnthropicMessages => {
            let chunk = json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": delta }
            });
            format!("event: content_block_delta\ndata: {chunk}\n\n")
        }
        GatewayResponseFormat::GeminiGenerateContent => {
            let chunk = json!({
                "candidates": [{ "index": 0, "content": { "role": "model", "parts": [{ "text": delta }] } }]
            });
            format!("data: {chunk}\n\n")
        }
    }
}

fn format_sse_event(
    format: GatewayResponseFormat,
    id: &str,
    model: &str,
    ev: ProviderStreamEvent,
    created: i64,
    st: &mut StreamSseState,
) -> Option<String> {
    match ev {
        ProviderStreamEvent::TextDelta(delta)
        | ProviderStreamEvent::CommentaryDelta { delta, .. } => {
            if delta.is_empty() {
                return None;
            }
            st.emitted_text = true;
            st.emitted_output_bytes = st.emitted_output_bytes.saturating_add(delta.len());
            match format {
                GatewayResponseFormat::ChatCompletions => {
                    let mut delta_obj = serde_json::Map::new();
                    if !st.emitted_role {
                        delta_obj.insert("role".to_string(), json!("assistant"));
                        st.emitted_role = true;
                    }
                    delta_obj.insert("content".to_string(), json!(delta));
                    let chunk = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": Value::Object(delta_obj), "finish_reason": Value::Null }]
                    });
                    Some(format!("data: {chunk}\n\n"))
                }
                _ => Some(format_sse_delta(format, id, model, &delta, created)),
            }
        }
        ProviderStreamEvent::CommentaryDone { .. } => None,
        ProviderStreamEvent::ThinkingDelta(thinking) => {
            if thinking.is_empty() {
                return None;
            }
            st.emitted_thinking = true;
            st.emitted_reasoning_bytes = st.emitted_reasoning_bytes.saturating_add(thinking.len());
            match format {
                GatewayResponseFormat::ChatCompletions => {
                    let mut delta_obj = serde_json::Map::new();
                    if !st.emitted_role {
                        delta_obj.insert("role".to_string(), json!("assistant"));
                        st.emitted_role = true;
                    }
                    delta_obj.insert("reasoning_content".to_string(), json!(thinking));
                    let chunk = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": Value::Object(delta_obj), "finish_reason": Value::Null }]
                    });
                    Some(format!("data: {chunk}\n\n"))
                }
                GatewayResponseFormat::Responses => {
                    let chunk = json!({
                        "type": "response.reasoning_summary_text.delta",
                        "response_id": id,
                        "delta": thinking
                    });
                    Some(format!(
                        "event: response.reasoning_summary_text.delta\ndata: {chunk}\n\n"
                    ))
                }
                GatewayResponseFormat::AnthropicMessages => {
                    let chunk = json!({
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "thinking_delta", "thinking": thinking }
                    });
                    Some(format!("event: content_block_delta\ndata: {chunk}\n\n"))
                }
                GatewayResponseFormat::GeminiGenerateContent => {
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": { "role": "model", "parts": [{ "thought": true, "text": thinking }] }
                        }]
                    });
                    Some(format!("data: {chunk}\n\n"))
                }
            }
        }
        ProviderStreamEvent::ToolCallReady(tc) => {
            st.emitted_tools = true;
            st.emitted_output_bytes = st
                .emitted_output_bytes
                .saturating_add(tc.name.len().saturating_add(tc.arguments.len()));
            let idx = st.tool_index;
            st.tool_index += 1;
            match format {
                GatewayResponseFormat::ChatCompletions => {
                    let mut delta_obj = serde_json::Map::new();
                    if !st.emitted_role {
                        delta_obj.insert("role".to_string(), json!("assistant"));
                        st.emitted_role = true;
                    }
                    delta_obj.insert(
                        "tool_calls".to_string(),
                        json!([{
                            "index": idx,
                            "id": tc.id,
                            "type": "function",
                            "function": { "name": tc.name, "arguments": tc.arguments }
                        }]),
                    );
                    let chunk = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": Value::Object(delta_obj), "finish_reason": Value::Null }]
                    });
                    Some(format!("data: {chunk}\n\n"))
                }
                GatewayResponseFormat::Responses => {
                    let chunk = json!({
                        "type": "response.output_item.done",
                        "response_id": id,
                        "item": {
                            "type": "function_call",
                            "call_id": tc.id,
                            "name": tc.name,
                            "arguments": tc.arguments
                        }
                    });
                    Some(format!(
                        "event: response.output_item.done\ndata: {chunk}\n\n"
                    ))
                }
                GatewayResponseFormat::AnthropicMessages => {
                    let block_idx = idx + 1;
                    let start = json!({
                        "type": "content_block_start",
                        "index": block_idx,
                        "content_block": { "type": "tool_use", "id": tc.id, "name": tc.name, "input": {} }
                    });
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": block_idx,
                        "delta": { "type": "input_json_delta", "partial_json": tc.arguments }
                    });
                    Some(format!(
                        "event: content_block_start\ndata: {start}\n\nevent: content_block_delta\ndata: {delta}\n\n"
                    ))
                }
                GatewayResponseFormat::GeminiGenerateContent => {
                    let args: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {
                                "role": "model",
                                "parts": [{ "functionCall": { "id": tc.id, "name": tc.name, "args": args } }]
                            }
                        }]
                    });
                    Some(format!("data: {chunk}\n\n"))
                }
            }
        }
        ProviderStreamEvent::Usage(u) => match format {
            GatewayResponseFormat::ChatCompletions => {
                let total = if u.total_tokens > 0 {
                    u.total_tokens
                } else {
                    u.input_tokens.saturating_add(u.output_tokens)
                };
                let chunk = json!({
                    "id": id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [],
                    "usage": {
                        "prompt_tokens": u.input_tokens,
                        "completion_tokens": u.output_tokens,
                        "total_tokens": total,
                        "prompt_tokens_details": { "cached_tokens": u.cache_read_tokens }
                    }
                });
                Some(format!("data: {chunk}\n\n"))
            }
            _ => None,
        },
    }
}

fn format_sse_done(
    format: GatewayResponseFormat,
    id: &str,
    model: &str,
    resp: &UnifiedResponse,
    st: &StreamSseState,
    created: i64,
    envelope: Option<&UsageCostEnvelope>,
) -> String {
    let actual_finish = if resp.finish_reason.trim().is_empty() {
        "stop"
    } else {
        resp.finish_reason.as_str()
    };
    let total_tokens = if resp.usage.total_tokens > 0 {
        resp.usage.total_tokens
    } else {
        resp.usage
            .input_tokens
            .saturating_add(resp.usage.output_tokens)
    };
    match format {
        GatewayResponseFormat::ChatCompletions => {
            let mut fallback_delta = serde_json::Map::new();
            if !st.emitted_role {
                fallback_delta.insert("role".to_string(), json!("assistant"));
            }
            if !st.emitted_thinking {
                if let Some(ref r) = resp.reasoning {
                    if !r.is_empty() {
                        fallback_delta.insert("reasoning_content".to_string(), json!(r));
                    }
                }
            }
            if !st.emitted_text && !resp.content.is_empty() {
                fallback_delta.insert("content".to_string(), json!(resp.content));
            }
            if !st.emitted_tools && !resp.tool_calls.is_empty() {
                let tcs: Vec<Value> = resp
                    .tool_calls
                    .iter()
                    .enumerate()
                    .map(|(idx, tc)| {
                        json!({
                            "index": idx,
                            "id": tc.id,
                            "type": "function",
                            "function": { "name": tc.name, "arguments": tc.arguments }
                        })
                    })
                    .collect();
                fallback_delta.insert("tool_calls".to_string(), Value::Array(tcs));
            }
            let mut final_chunk = json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{ "index": 0, "delta": Value::Object(fallback_delta), "finish_reason": actual_finish }],
                "usage": {
                    "prompt_tokens": resp.usage.input_tokens,
                    "completion_tokens": resp.usage.output_tokens,
                    "total_tokens": total_tokens,
                    "prompt_tokens_details": { "cached_tokens": resp.usage.cache_read_tokens }
                }
            });
            if let Some(env) = envelope {
                inject_usage_cost_envelope(&mut final_chunk, env);
            }
            format!("data: {final_chunk}\n\ndata: [DONE]\n\n")
        }
        GatewayResponseFormat::Responses => {
            let mut inner = unified_to_responses_json(resp);
            if let Some(env) = envelope {
                inject_usage_cost_envelope(&mut inner, env);
            }
            let completed = json!({ "type": "response.completed", "response": inner });
            format!("event: response.completed\ndata: {completed}\n\ndata: [DONE]\n\n")
        }
        GatewayResponseFormat::AnthropicMessages => {
            let mut out = String::new();
            if !st.emitted_text && !resp.content.is_empty() {
                out.push_str(&format_sse_delta(format, id, model, &resp.content, created));
            }
            let stop_reason = match actual_finish {
                "stop" => "end_turn",
                "tool_calls" => "tool_use",
                "length" => "max_tokens",
                other => other,
            };
            let mut msg_delta = json!({
                "type": "message_delta",
                "delta": { "stop_reason": stop_reason, "stop_sequence": Value::Null },
                "usage": { "input_tokens": resp.usage.input_tokens, "output_tokens": resp.usage.output_tokens }
            });
            if let Some(env) = envelope {
                inject_usage_cost_envelope(&mut msg_delta, env);
            }
            out.push_str(&format!("event: message_delta\ndata: {msg_delta}\n\n"));
            let stop = json!({ "type": "message_stop" });
            out.push_str(&format!("event: message_stop\ndata: {stop}\n\n"));
            out
        }
        GatewayResponseFormat::GeminiGenerateContent => {
            let mut final_chunk = unified_to_gemini_json(resp);
            if st.emitted_text {
                if let Some(parts) = final_chunk.pointer_mut("/candidates/0/content/parts") {
                    *parts = json!([]);
                }
            }
            if let Some(env) = envelope {
                inject_usage_cost_envelope(&mut final_chunk, env);
            }
            format!("data: {final_chunk}\n\n")
        }
    }
}

fn format_sse_error(format: GatewayResponseFormat, err_type: &str, message: &str) -> String {
    match format {
        GatewayResponseFormat::ChatCompletions => {
            let err_json = json!({
                "error": {
                    "message": message,
                    "type": err_type,
                }
            });
            format!("data: {err_json}\n\n")
        }
        GatewayResponseFormat::Responses => {
            let err_json = json!({
                "type": "error",
                "error": {
                    "type": err_type,
                    "message": message,
                }
            });
            format!("event: error\ndata: {err_json}\n\n")
        }
        GatewayResponseFormat::AnthropicMessages => {
            let anth_type = match err_type {
                "authentication_error" | "rate_limit_error" | "invalid_request_error" => err_type,
                _ => "api_error",
            };
            let err_json = json!({
                "type": "error",
                "error": {
                    "type": anth_type,
                    "message": message,
                }
            });
            format!("event: error\ndata: {err_json}\n\n")
        }
        GatewayResponseFormat::GeminiGenerateContent => {
            let err_json = json!({
                "error": {
                    "status": err_type,
                    "message": message,
                }
            });
            format!("data: {err_json}\n\n")
        }
    }
}

fn record_gateway_usage_event(state: &AppState, uid: UserId, resp: &ProviderResponse) {
    if gpui_telegram_agent::hermes::providers::is_synthetic_local_rule_usage(
        &resp.provider_id,
        &resp.model,
        Some(resp.api_mode),
    ) {
        return;
    }
    if resp.usage.input_tokens == 0
        && resp.usage.output_tokens == 0
        && resp.usage.cache_read_tokens == 0
        && resp.usage.estimated_cost_usd <= 0.0
    {
        return;
    }
    let total_input = if resp.api_mode == ApiMode::AnthropicMessages {
        resp.usage
            .input_tokens
            .saturating_add(resp.usage.cache_read_tokens)
            .saturating_add(resp.usage.cache_creation_tokens)
    } else {
        resp.usage.input_tokens
    };
    let _ = state.fabushi_core().store().record_usage_event(
        gpui_telegram_agent::hermes::state_db::UsageEventRecord {
            id: String::new(),
            session_id: format!("magpie_user_{}", uid.0),
            user_id: uid.0.to_string(),
            bot_id: String::new(),
            provider_id: resp.provider_id.clone(),
            model: resp.model.clone(),
            input_tokens: total_input as i64,
            output_tokens: resp.usage.output_tokens as i64,
            cached_tokens: resp.usage.cache_read_tokens as i64,
            cache_creation_tokens: resp.usage.cache_creation_tokens as i64,
            cost_usd: resp.usage.estimated_cost_usd,
            occurred_at_ms: Utc::now().timestamp_millis(),
        },
    );
}

fn is_zero_token_breakdown(tokens: &OpenCodeTokenBreakdown) -> bool {
    tokens.input == 0
        && tokens.output == 0
        && tokens.reasoning == 0
        && tokens.cache_read == 0
        && tokens.cache_write_5m == 0
        && tokens.cache_write_1h == 0
}

fn capture_metered_usage(
    state: &AppState,
    metering: &mut Option<MeteringContext>,
    settled: &mut SettledGatewayResponse,
    ttft_ms: Option<i64>,
) -> Option<UsageCostEnvelope> {
    let ctx = metering.as_mut()?;
    let res_id = ctx.guard.reservation_id()?.to_string();
    let duration_ms = i64::try_from(ctx.started_at.elapsed().as_millis()).ok();
    let suffix = settled
        .upstream_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
    let provider_response_id = format!("{res_id}:{suffix}");

    if is_zero_token_breakdown(&settled.tokens) {
        let tool_calls_bytes: usize = settled
            .unified
            .tool_calls
            .iter()
            .map(|tc| tc.name.len().saturating_add(tc.arguments.len()))
            .sum();
        let output_bytes = settled
            .unified
            .content
            .len()
            .saturating_add(tool_calls_bytes);
        let reasoning_bytes = settled
            .unified
            .reasoning
            .as_deref()
            .map(str::len)
            .unwrap_or(0);
        if output_bytes > 0 || reasoning_bytes > 0 || !settled.unified.tool_calls.is_empty() {
            let fallback_output_bytes = if output_bytes == 0 && reasoning_bytes == 0 {
                1
            } else {
                output_bytes
            };
            let estimated = estimate_partial_stream_tokens(
                ctx.estimated_prompt_tokens,
                fallback_output_bytes,
                reasoning_bytes,
            );
            settled.tokens = estimated;
            settled.unified.usage = UnifiedUsage {
                input_tokens: estimated.input,
                output_tokens: estimated.output.saturating_add(estimated.reasoning),
                cache_read_tokens: estimated.cache_read,
                total_tokens: estimated
                    .input
                    .saturating_add(estimated.output)
                    .saturating_add(estimated.reasoning),
            };
        }
    }

    let resolved_model_id = if ctx.model_id.is_empty() {
        settled.unified.model.clone()
    } else {
        ctx.model_id.clone()
    };
    let upstream_cost_micros = compute_route_upstream_cost_micros(
        &resolved_model_id,
        &settled.tokens,
        ctx.custom_cost_override.as_ref(),
        ctx.upstream_cost_multiplier_bps,
    );

    let req = CaptureUsageRequest {
        reservation_id: res_id,
        provider_response_id,
        api_key_id: ctx.api_key_id.clone(),
        session_id: ctx.session_id.clone(),
        provider_id: if ctx.provider_id.is_empty() {
            settled.unified.provider_id.clone()
        } else {
            ctx.provider_id.clone()
        },
        model_id: resolved_model_id,
        tokens: settled.tokens,
        custom_cost_override: ctx.custom_cost_override.clone(),
        ttft_ms,
        duration_ms,
        now_ms: Utc::now().timestamp_millis(),
    };
    match state.db.billing_capture_inference_usage_with_meta(
        &req,
        upstream_cost_micros,
        ctx.caller_kind,
    ) {
        Ok(outcome) => {
            ctx.guard.mark_captured();
            Some(outcome.envelope)
        }
        Err(err) => {
            tracing::warn!(error = %err, "billing_capture_inference_usage failed; releasing reservation");
            ctx.guard.release_now();
            None
        }
    }
}

fn stream_gateway_sse(
    state: Arc<AppState>,
    uid: Option<UserId>,
    model_hint: String,
    format: GatewayResponseFormat,
    rx: mpsc::Receiver<ProviderStreamEvent>,
    task: tokio::task::JoinHandle<Result<SettledGatewayResponse, ProviderError>>,
    metering: Option<MeteringContext>,
) -> Response {
    let req_id = format!("magpie_{}", Uuid::new_v4().simple());
    let created = Utc::now().timestamp();
    let stream_started = Instant::now();
    let settler = StreamDisconnectSettler::new(Arc::clone(&state.db), metering);

    let sse_stream = stream::unfold(
        (
            rx,
            AbortTaskOnDrop(Some(task)),
            false,
            StreamSseState::new(),
            req_id,
            model_hint,
            state,
            uid,
            settler,
        ),
        move |(
            mut rx,
            mut task_guard,
            finished,
            mut sse_st,
            id,
            mdl,
            state,
            uid,
            mut settler,
        )| async move {
            if finished {
                return None;
            }
            while let Some(ev) = rx.recv().await {
                if sse_st.ttft_ms.is_none() {
                    sse_st.ttft_ms = i64::try_from(stream_started.elapsed().as_millis()).ok();
                }
                if let Some(payload) =
                    format_sse_event(format, &id, &mdl, ev, created, &mut sse_st)
                {
                    settler.sync_progress(&sse_st);
                    return Some((
                        Ok::<axum::body::Bytes, Infallible>(axum::body::Bytes::from(payload)),
                        (rx, task_guard, false, sse_st, id, mdl, state, uid, settler),
                    ));
                }
                settler.sync_progress(&sse_st);
            }

            let out = if let Some(handle) = task_guard.0.take() {
                match handle.await {
                    Ok(Ok(mut settled)) => {
                        if let (Some(u_id), Some(prov_resp)) =
                            (uid, &settled.provider_resp_for_legacy)
                        {
                            record_gateway_usage_event(&state, u_id, prov_resp);
                        }
                        let envelope = capture_metered_usage(
                            &state,
                            &mut settler.metering,
                            &mut settled,
                            sse_st.ttft_ms,
                        );
                        settler.mark_settled();
                        format_sse_done(
                            format,
                            &id,
                            &settled.unified.model,
                            &settled.unified,
                            &sse_st,
                            created,
                            envelope.as_ref(),
                        )
                    }
                    Ok(Err(err)) => {
                        settler.release_on_upstream_error();
                        let (err_type, err_msg) = match &err {
                            ProviderError::Authentication(m) => {
                                ("authentication_error", m.clone())
                            }
                            ProviderError::RateLimited { .. } => {
                                ("rate_limit_error", err.to_string())
                            }
                            ProviderError::Configuration(m) => ("configuration_error", m.clone()),
                            ProviderError::Exhausted(inner) => {
                                let lo = inner.to_ascii_lowercase();
                                let ty = if lo.contains("provider authentication error")
                                    || lo.contains("http 401")
                                    || lo.contains("http 403")
                                {
                                    "authentication_error"
                                } else if lo.contains("http 429")
                                    || lo.contains("rate limited")
                                    || lo.contains("quota_rest")
                                    || lo.contains("resource_exhausted")
                                {
                                    "rate_limit_error"
                                } else {
                                    "upstream_error"
                                };
                                (ty, inner.clone())
                            }
                            _ => ("upstream_error", err.to_string()),
                        };
                        format_sse_error(format, err_type, &err_msg)
                    }
                    Err(join_err) => {
                        settler.release_on_upstream_error();
                        format_sse_error(format, "upstream_error", &join_err.to_string())
                    }
                }
            } else {
                settler.mark_settled();
                return None;
            };

            Some((
                Ok::<axum::body::Bytes, Infallible>(axum::body::Bytes::from(out)),
                (rx, task_guard, true, sse_st, id, mdl, state, uid, settler),
            ))
        },
    )
    .boxed();

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(sse_stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn wire_format_for_provider_kind(
    provider_kind: &str,
    fallback: GatewayResponseFormat,
) -> GatewayResponseFormat {
    match provider_kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "anthropic_messages" | "claude" => GatewayResponseFormat::AnthropicMessages,
        "google" | "gemini" | "gemini_generate_content" => {
            GatewayResponseFormat::GeminiGenerateContent
        }
        "responses" | "openai_responses" | "codex" => GatewayResponseFormat::Responses,
        "openai" | "chat_completions" => {
            if fallback == GatewayResponseFormat::Responses {
                GatewayResponseFormat::Responses
            } else {
                GatewayResponseFormat::ChatCompletions
            }
        }
        _ => fallback,
    }
}

fn wire_format_for_upstream_kind(
    kind: HostedUpstreamKind,
    fallback: GatewayResponseFormat,
) -> GatewayResponseFormat {
    match kind {
        HostedUpstreamKind::Anthropic => GatewayResponseFormat::AnthropicMessages,
        HostedUpstreamKind::Google => GatewayResponseFormat::GeminiGenerateContent,
        HostedUpstreamKind::OpenAi => {
            if fallback == GatewayResponseFormat::Responses {
                GatewayResponseFormat::Responses
            } else {
                GatewayResponseFormat::ChatCompletions
            }
        }
        HostedUpstreamKind::OpenRouter
        | HostedUpstreamKind::DeepSeek
        | HostedUpstreamKind::DashScope
        | HostedUpstreamKind::Zhipu
        | HostedUpstreamKind::Moonshot
        | HostedUpstreamKind::MiniMax
        | HostedUpstreamKind::Xai => GatewayResponseFormat::ChatCompletions,
        HostedUpstreamKind::Custom => {
            if let Some(raw_kind) = env_trimmed("FABUSHI_HOSTED_UPSTREAM_KIND") {
                wire_format_for_provider_kind(&raw_kind, fallback)
            } else {
                fallback
            }
        }
    }
}

fn resolve_upstream_http_url(
    base_url: &str,
    wire: GatewayResponseFormat,
    model: &str,
    stream: bool,
) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    match wire {
        GatewayResponseFormat::ChatCompletions => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_string()
            } else if trimmed.ends_with("/v1")
                || trimmed.ends_with("/v4")
                || trimmed.ends_with("/v1beta")
            {
                format!("{trimmed}/chat/completions")
            } else {
                format!("{trimmed}/v1/chat/completions")
            }
        }
        GatewayResponseFormat::Responses => {
            if trimmed.ends_with("/responses") {
                trimmed.to_string()
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/responses")
            } else {
                format!("{trimmed}/v1/responses")
            }
        }
        GatewayResponseFormat::AnthropicMessages => resolve_anthropic_messages_url(trimmed),
        GatewayResponseFormat::GeminiGenerateContent => {
            resolve_gemini_endpoint_url(trimmed, model, stream)
        }
    }
}

fn build_upstream_request_body(req: &UnifiedRequest, wire: GatewayResponseFormat) -> Value {
    match wire {
        GatewayResponseFormat::ChatCompletions => {
            let mut body = unified_to_chat_completions_request_json(req);
            if req.stream {
                if let Some(obj) = body.as_object_mut() {
                    match obj.get_mut("stream_options") {
                        Some(Value::Object(opts)) => {
                            opts.entry("include_usage".to_string())
                                .or_insert(Value::Bool(true));
                        }
                        None | Some(Value::Null) => {
                            obj.insert(
                                "stream_options".to_string(),
                                json!({ "include_usage": true }),
                            );
                        }
                        _ => {}
                    }
                }
            }
            body
        }
        GatewayResponseFormat::Responses => unified_to_responses_request_json(req),
        GatewayResponseFormat::AnthropicMessages => unified_to_anthropic_request_json(req),
        GatewayResponseFormat::GeminiGenerateContent => build_gemini_generate_content_payload(req),
    }
}

fn parse_upstream_non_stream_body(
    provider_id: &str,
    model: &str,
    wire: GatewayResponseFormat,
    body_text: &str,
) -> Result<SettledGatewayResponse, ProviderError> {
    let unified = match wire {
        GatewayResponseFormat::ChatCompletions => {
            parse_chat_completions_response_json(provider_id, model, body_text)
        }
        GatewayResponseFormat::Responses => {
            parse_responses_response_json(provider_id, model, body_text)
        }
        GatewayResponseFormat::AnthropicMessages => {
            parse_anthropic_response_json(provider_id, model, body_text)
        }
        GatewayResponseFormat::GeminiGenerateContent => {
            parse_gemini_response_json(provider_id, model, body_text)
        }
    }
    .map_err(|e| ProviderError::Protocol(e.to_string()))?;

    let raw_val: Value = serde_json::from_str(body_text).unwrap_or(Value::Null);
    let tokens = extract_six_bucket_tokens_from_json(&raw_val, wire, &unified.usage);
    let upstream_id = raw_val
        .get("id")
        .or_else(|| raw_val.get("responseId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(SettledGatewayResponse {
        unified,
        tokens,
        upstream_id,
        provider_resp_for_legacy: None,
    })
}

fn is_hop_by_hop_or_auth_header(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "content-type"
            | "accept-encoding"
            | "authorization"
            | "x-api-key"
            | "x-goog-api-key"
            | "x-org-id"
            | "x-workspace-id"
            | "x-fabushi-client"
            | "x-fabushi-billing-mode"
    )
}

fn build_sanitized_upstream_headers(
    incoming: &HeaderMap,
    wire: GatewayResponseFormat,
    api_key_secret: &str,
    actor_jwt: Option<&str>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, value) in incoming {
        let name_str = name.as_str();
        if is_spoofed_opencode_header(name_str) {
            continue;
        }
        let lower = name_str.to_ascii_lowercase();
        if is_hop_by_hop_or_auth_header(&lower) {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            out.push((name_str.to_string(), val_str.to_string()));
        }
    }

    let secret = api_key_secret.trim();
    if !secret.is_empty() {
        match wire {
            GatewayResponseFormat::AnthropicMessages => {
                out.push(("x-api-key".to_string(), secret.to_string()));
                out.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            }
            GatewayResponseFormat::GeminiGenerateContent => {
                out.push(("x-goog-api-key".to_string(), secret.to_string()));
            }
            GatewayResponseFormat::ChatCompletions | GatewayResponseFormat::Responses => {
                out.push(("authorization".to_string(), format!("Bearer {secret}")));
            }
        }
    }

    if let Some(jwt) = actor_jwt {
        out.push((ACTOR_JWT_HEADER_NAME.to_string(), jwt.to_string()));
    }
    out
}

fn mint_byok_actor_jwt(
    state: &AppState,
    caller: &BillingCaller,
    byok: &BillingByokProviderRecord,
) -> Result<String, Response> {
    let role = if caller.is_service_account {
        "service_account".to_string()
    } else {
        state.db.pool().with_reader(|conn| {
                conn.query_row(
                    "SELECT role FROM billing_workspace_members WHERE workspace_id = ?1 AND user_id = ?2",
                    rusqlite::params![caller.workspace_id, caller.user_id.0 as i64],
                    |r| r.get::<_, String>(0),
                ).map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .unwrap_or_else(|_| "member".to_string())
    };
    let email = state
        .db
        .get_user(caller.user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username);

    let input = ActorJwtInput {
        sub: format!("user_{}", caller.user_id.0),
        workspace_id: caller.workspace_id.clone(),
        role,
        email,
        api_key_id: caller.api_key_id.clone(),
        provider_slug: Some(format!("console-{}", byok.slug)),
    };
    state
        .billing_actor_signer
        .sign_actor_jwt(&input, Utc::now().timestamp())
        .map_err(|e| {
            err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "actor_jwt_signing_error",
                &e.to_string(),
            )
        })
}

const MAX_UPSTREAM_SSE_LINE_BYTES: usize = 2 * 1024 * 1024;

async fn run_upstream_http_stream(
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    body: Value,
    provider_id: String,
    model: String,
    wire: GatewayResponseFormat,
    tx: mpsc::Sender<ProviderStreamEvent>,
) -> Result<SettledGatewayResponse, ProviderError> {
    let mut req_builder = client.post(&url).json(&body);
    for (k, v) in headers {
        req_builder = req_builder.header(k, v);
    }
    let resp = req_builder
        .send()
        .await
        .map_err(|e| ProviderError::Transport(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        let err_body = crate::security::ssrf::read_response_bytes_bounded(resp, 256 * 1024)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        return Err(match status.as_u16() {
            401 | 403 => {
                ProviderError::Authentication(format!("HTTP {}: {err_body}", status.as_u16()))
            }
            429 => ProviderError::RateLimited {
                status: 429,
                retry_after_secs: None,
                message: err_body,
            },
            code => ProviderError::UpstreamHttp {
                status: code,
                message: err_body,
            },
        });
    }

    consume_opened_upstream_http_stream(
        None,
        resp.bytes_stream(),
        provider_id,
        model,
        wire,
        tx,
        None,
    )
    .await
}

async fn consume_opened_upstream_http_stream<S>(
    initial_chunk: Option<axum::body::Bytes>,
    mut byte_stream: S,
    provider_id: String,
    model: String,
    wire: GatewayResponseFormat,
    tx: mpsc::Sender<ProviderStreamEvent>,
    health_ctx: Option<(Arc<UpstreamHealthTracker>, String)>,
) -> Result<SettledGatewayResponse, ProviderError>
where
    S: futures::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Unpin,
{
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<UnifiedToolCall> = Vec::new();
    let mut active_anthropic_tool: Option<UnifiedToolCall> = None;
    let mut current_sse_event = String::new();
    let mut finish_reason = "stop".to_string();
    let mut tokens = OpenCodeTokenBreakdown::default();
    let mut upstream_id: Option<String> = None;
    let mut buf: Vec<u8> = Vec::new();
    let mut pending_initial = initial_chunk;

    loop {
        let chunk = if let Some(first) = pending_initial.take() {
            first
        } else {
            let Some(chunk_res) = byte_stream.next().await else {
                break;
            };
            match chunk_res {
                Ok(bytes) => bytes,
                Err(e) => {
                    let msg = e.to_string();
                    if let Some((ref health, ref uid)) = health_ctx {
                        health.record_failure(uid, Utc::now().timestamp_millis(), Some(&msg));
                    }
                    return Err(ProviderError::Transport(msg));
                }
            }
        };
        if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_SSE_LINE_BYTES {
            let msg = "Upstream SSE line exceeded 2 MiB safety cap".to_string();
            if let Some((ref health, ref uid)) = health_ctx {
                health.record_failure(uid, Utc::now().timestamp_millis(), Some(&msg));
            }
            return Err(ProviderError::Transport(msg));
        }
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes = buf.drain(..=pos).collect::<Vec<u8>>();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                current_sse_event.clear();
                continue;
            }
            if trimmed.starts_with(':') {
                continue;
            }
            if let Some(ev_name) = trimmed.strip_prefix("event:") {
                current_sse_event = ev_name.trim().to_string();
                continue;
            }
            let data = trimmed
                .strip_prefix("data:")
                .map(str::trim)
                .unwrap_or(trimmed);
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(raw_val) = serde_json::from_str::<Value>(data) {
                if upstream_id.is_none() {
                    upstream_id = raw_val
                        .get("id")
                        .or_else(|| raw_val.get("responseId"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
                let parsed_tokens =
                    extract_six_bucket_tokens_from_json(&raw_val, wire, &UnifiedUsage::default());
                if parsed_tokens.input > 0 {
                    tokens.input = parsed_tokens.input;
                }
                if parsed_tokens.output > 0 {
                    tokens.output = parsed_tokens.output;
                }
                if parsed_tokens.reasoning > 0 {
                    tokens.reasoning = parsed_tokens.reasoning;
                }
                if parsed_tokens.cache_read > 0 {
                    tokens.cache_read = parsed_tokens.cache_read;
                }
                if parsed_tokens.cache_write_5m > 0 {
                    tokens.cache_write_5m = parsed_tokens.cache_write_5m;
                }
                if parsed_tokens.cache_write_1h > 0 {
                    tokens.cache_write_1h = parsed_tokens.cache_write_1h;
                }
                if matches!(wire, GatewayResponseFormat::AnthropicMessages)
                    && (current_sse_event == "content_block_stop"
                        || raw_val.get("type").and_then(Value::as_str)
                            == Some("content_block_stop"))
                {
                    if let Some(tc) = active_anthropic_tool.take() {
                        tool_calls.push(tc.clone());
                        let _ = tx
                            .send(ProviderStreamEvent::ToolCallReady(ProviderToolCall {
                                id: tc.id,
                                name: tc.name,
                                arguments: tc.arguments,
                                thought_signature: tc.thought_signature,
                            }))
                            .await;
                    }
                }
            }

            match wire {
                GatewayResponseFormat::ChatCompletions | GatewayResponseFormat::Responses => {
                    if let Ok(Some(ev)) = parse_openai_sse_chunk(trimmed) {
                        if !ev.text_delta.is_empty() {
                            content.push_str(&ev.text_delta);
                            let _ = tx.send(ProviderStreamEvent::TextDelta(ev.text_delta)).await;
                        }
                        if let Some(r) = ev.reasoning_delta {
                            if !r.is_empty() {
                                reasoning.push_str(&r);
                                let _ = tx.send(ProviderStreamEvent::ThinkingDelta(r)).await;
                            }
                        }
                        for tc in ev.tool_calls {
                            tool_calls.push(tc.clone());
                            let _ = tx
                                .send(ProviderStreamEvent::ToolCallReady(ProviderToolCall {
                                    id: tc.id,
                                    name: tc.name,
                                    arguments: tc.arguments,
                                    thought_signature: tc.thought_signature,
                                }))
                                .await;
                        }
                        if let Some(fr) = ev.finish_reason {
                            finish_reason = fr;
                        }
                        if let Some(u) = ev.usage {
                            let _ = tx
                                .send(ProviderStreamEvent::Usage(TokenUsage {
                                    input_tokens: u.input_tokens,
                                    output_tokens: u.output_tokens,
                                    cache_read_tokens: u.cache_read_tokens,
                                    cache_creation_tokens: 0,
                                    total_tokens: u.total_tokens,
                                    estimated_cost_usd: 0.0,
                                }))
                                .await;
                        }
                    }
                }
                GatewayResponseFormat::AnthropicMessages => {
                    if let Ok(Some(ev)) = parse_anthropic_sse_event(&current_sse_event, data) {
                        if !ev.text_delta.is_empty() {
                            content.push_str(&ev.text_delta);
                            let _ = tx.send(ProviderStreamEvent::TextDelta(ev.text_delta)).await;
                        }
                        if let Some(r) = ev.reasoning_delta {
                            if !r.is_empty() {
                                reasoning.push_str(&r);
                                let _ = tx.send(ProviderStreamEvent::ThinkingDelta(r)).await;
                            }
                        }
                        for tc in ev.tool_calls {
                            if !tc.name.is_empty() {
                                // New tool_use block started; flush any previous unclosed tool call.
                                if let Some(prev) = active_anthropic_tool.replace(tc) {
                                    tool_calls.push(prev.clone());
                                    let _ = tx
                                        .send(ProviderStreamEvent::ToolCallReady(
                                            ProviderToolCall {
                                                id: prev.id,
                                                name: prev.name,
                                                arguments: prev.arguments,
                                                thought_signature: prev.thought_signature,
                                            },
                                        ))
                                        .await;
                                }
                            } else if let Some(active) = active_anthropic_tool.as_mut() {
                                active.arguments.push_str(&tc.arguments);
                            } else {
                                active_anthropic_tool = Some(tc);
                            }
                        }
                        if let Some(fr) = ev.finish_reason {
                            finish_reason = fr;
                        }
                    }
                }
                GatewayResponseFormat::GeminiGenerateContent => {
                    if let Ok(Some(ev)) = parse_gemini_sse_data(trimmed, tool_calls.len()) {
                        if !ev.text_delta.is_empty() {
                            content.push_str(&ev.text_delta);
                            let _ = tx.send(ProviderStreamEvent::TextDelta(ev.text_delta)).await;
                        }
                        if !ev.thinking_delta.is_empty() {
                            reasoning.push_str(&ev.thinking_delta);
                            let _ = tx
                                .send(ProviderStreamEvent::ThinkingDelta(ev.thinking_delta))
                                .await;
                        }
                        for tc in ev.tool_calls {
                            tool_calls.push(tc.clone());
                            let _ = tx
                                .send(ProviderStreamEvent::ToolCallReady(ProviderToolCall {
                                    id: tc.id,
                                    name: tc.name,
                                    arguments: tc.arguments,
                                    thought_signature: tc.thought_signature,
                                }))
                                .await;
                        }
                        if let Some(fr) = ev.finish_reason {
                            finish_reason = fr;
                        }
                    }
                }
            }
        }
    }

    if let Some(tc) = active_anthropic_tool.take() {
        tool_calls.push(tc.clone());
        let _ = tx
            .send(ProviderStreamEvent::ToolCallReady(ProviderToolCall {
                id: tc.id,
                name: tc.name,
                arguments: tc.arguments,
                thought_signature: tc.thought_signature,
            }))
            .await;
    }

    let total_tokens = tokens.input.saturating_add(tokens.output);
    Ok(SettledGatewayResponse {
        unified: UnifiedResponse {
            provider_id,
            model,
            content,
            reasoning: (!reasoning.is_empty()).then_some(reasoning),
            tool_calls,
            finish_reason,
            usage: UnifiedUsage {
                input_tokens: tokens.input,
                output_tokens: tokens.output,
                cache_read_tokens: tokens.cache_read,
                total_tokens,
            },
        },
        tokens,
        upstream_id,
        provider_resp_for_legacy: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_http_upstream_completion(
    state: Arc<AppState>,
    caller: &GatewayCaller,
    incoming_headers: &HeaderMap,
    unified: UnifiedRequest,
    client_format: GatewayResponseFormat,
    base_url: &str,
    api_key_secret: &str,
    provider_kind: &str,
    provider_id: String,
    actor_jwt: Option<String>,
    mut metering: Option<MeteringContext>,
) -> Response {
    let wire = wire_format_for_provider_kind(provider_kind, client_format);
    let url = resolve_upstream_http_url(base_url, wire, &unified.model, unified.stream);
    let validated = match crate::security::ssrf::validate_outbound_url(
        &url,
        state.config.ssrf_allow_private_nets,
    )
    .await
    {
        Ok(v) => v,
        Err(reason) => {
            return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason);
        }
    };
    let client = match crate::security::ssrf::ssrf_http_client_for(
        &validated,
        true,
        Duration::from_secs(10),
        Duration::from_secs(120),
    ) {
        Ok(c) => c,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "http_client_error",
                &e.to_string(),
            );
        }
    };

    let upstream_headers = build_sanitized_upstream_headers(
        incoming_headers,
        wire,
        api_key_secret,
        actor_jwt.as_deref(),
    );
    let body = build_upstream_request_body(&unified, wire);
    let model = unified.model.clone();
    let uid_opt = caller.authenticated().map(|c| c.user_id);

    if unified.stream {
        let (tx, rx) = mpsc::channel::<ProviderStreamEvent>(64);
        let task = tokio::spawn(run_upstream_http_stream(
            client,
            url,
            upstream_headers,
            body,
            provider_id,
            model.clone(),
            wire,
            tx,
        ));
        return stream_gateway_sse(state, uid_opt, model, client_format, rx, task, metering);
    }

    let mut req_builder = client.post(&url).json(&body);
    for (k, v) in upstream_headers {
        req_builder = req_builder.header(k, v);
    }
    let resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            return err_resp(StatusCode::BAD_GATEWAY, "upstream_error", &e.to_string());
        }
    };
    let status = resp.status();
    let body_text = crate::security::ssrf::read_response_bytes_bounded(resp, 16 * 1024 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    if !status.is_success() {
        return match status.as_u16() {
            401 | 403 => err_resp(StatusCode::UNAUTHORIZED, "authentication_error", &body_text),
            429 => err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_exceeded",
                &body_text,
            ),
            _ => err_resp(StatusCode::BAD_GATEWAY, "upstream_error", &body_text),
        };
    }

    let mut settled = match parse_upstream_non_stream_body(&provider_id, &model, wire, &body_text) {
        Ok(s) => s,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "upstream_protocol_error",
                &err.to_string(),
            );
        }
    };

    let ttft_ms = metering
        .as_ref()
        .and_then(|ctx| i64::try_from(ctx.started_at.elapsed().as_millis()).ok());
    let envelope = capture_metered_usage(&state, &mut metering, &mut settled, ttft_ms);
    let mut out = serialize_gateway_response(client_format, &settled.unified);
    if let Some(ref env) = envelope {
        inject_usage_cost_envelope(&mut out, env);
    }
    (StatusCode::OK, Json(out)).into_response()
}

fn is_failover_eligible_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 401 | 403 | 408 | 429 | 500..=599)
}

fn map_upstream_status_to_error(
    status: StatusCode,
    body_text: String,
) -> (StatusCode, &'static str, String) {
    match status.as_u16() {
        401 | 403 => (StatusCode::UNAUTHORIZED, "authentication_error", body_text),
        429 => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_exceeded",
            body_text,
        ),
        400 | 422 => (StatusCode::BAD_REQUEST, "invalid_request", body_text),
        _ => (StatusCode::BAD_GATEWAY, "upstream_error", body_text),
    }
}

/// Executes a hosted inference request against ordered `candidates` from [`HostedRoutingPool`],
/// rewriting the outbound model ID to each route's `upstream_model_id` while preserving the
/// logical `model_id` for metering & client output. Automatically records failures in
/// `state.hosted_upstream_health` and fails over across healthy candidates on network errors,
/// timeouts, 401/403, 408, 429, and 5xx (including pre-first-byte streaming failures!).
#[allow(clippy::too_many_arguments)]
async fn execute_hosted_pool_completion(
    state: Arc<AppState>,
    caller: &GatewayCaller,
    incoming_headers: &HeaderMap,
    unified: UnifiedRequest,
    client_format: GatewayResponseFormat,
    candidates: Vec<ResolvedUpstreamRoute>,
    provider_label: String,
    mut metering: Option<MeteringContext>,
) -> Response {
    let logical_model = unified.model.clone();
    let uid_opt = caller.authenticated().map(|c| c.user_id);
    let mut last_err: Option<(StatusCode, &'static str, String)> = None;

    for route in candidates {
        let wire = wire_format_for_upstream_kind(route.vendor_kind, client_format);
        let mut forwarded = unified.clone();
        forwarded.model = route.upstream_model_id.clone();

        let url = resolve_upstream_http_url(
            &route.base_url,
            wire,
            &route.upstream_model_id,
            forwarded.stream,
        );
        let validated = match crate::security::ssrf::validate_outbound_url(
            &url,
            state.config.ssrf_allow_private_nets,
        )
        .await
        {
            Ok(v) => v,
            Err(reason) => {
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&reason),
                );
                last_err = Some((StatusCode::BAD_REQUEST, "ssrf_blocked", reason));
                continue;
            }
        };
        let client = match crate::security::ssrf::ssrf_http_client_for(
            &validated,
            true,
            Duration::from_secs(10),
            Duration::from_secs(120),
        ) {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::INTERNAL_SERVER_ERROR, "http_client_error", msg));
                continue;
            }
        };

        let upstream_headers =
            build_sanitized_upstream_headers(incoming_headers, wire, &route.api_key, None);
        let body = build_upstream_request_body(&forwarded, wire);
        let mut req_builder = client.post(&url).json(&body);
        for (k, v) in upstream_headers {
            req_builder = req_builder.header(k, v);
        }

        let resp = match req_builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                tracing::warn!(
                    upstream_id = %route.upstream_id,
                    model = %logical_model,
                    error = %msg,
                    "hosted upstream transport failure; failing over to next candidate"
                );
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                continue;
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let err_body = crate::security::ssrf::read_response_bytes_bounded(resp, 256 * 1024)
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let mapped = map_upstream_status_to_error(status, err_body);
            if is_failover_eligible_status(status) {
                let reason = format!("HTTP {}: {}", status.as_u16(), mapped.2);
                tracing::warn!(
                    upstream_id = %route.upstream_id,
                    model = %logical_model,
                    status = status.as_u16(),
                    "hosted upstream returned retryable error; failing over to next candidate"
                );
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&reason),
                );
                last_err = Some(mapped);
                continue;
            }
            drop(metering);
            return err_resp(mapped.0, mapped.1, &mapped.2);
        }

        if forwarded.stream {
            let mut byte_stream = resp.bytes_stream();
            let first_chunk = match byte_stream.next().await {
                Some(Ok(bytes)) => Some(bytes),
                Some(Err(e)) => {
                    let msg = format!("stream error before first byte: {e}");
                    tracing::warn!(
                        upstream_id = %route.upstream_id,
                        model = %logical_model,
                        error = %msg,
                        "hosted upstream stream failed before first SSE byte; failing over"
                    );
                    state.hosted_upstream_health.record_failure(
                        &route.upstream_id,
                        Utc::now().timestamp_millis(),
                        Some(&msg),
                    );
                    last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                    continue;
                }
                None => None,
            };

            state
                .hosted_upstream_health
                .record_success(&route.upstream_id, Utc::now().timestamp_millis());
            if let Some(ref mut ctx) = metering {
                ctx.upstream_cost_multiplier_bps = Some(route.cost_multiplier_bps);
            }
            let (tx, rx) = mpsc::channel::<ProviderStreamEvent>(64);
            let health_arc = Arc::clone(&state.hosted_upstream_health);
            let upstream_id_owned = route.upstream_id.clone();
            let task = tokio::spawn(consume_opened_upstream_http_stream(
                first_chunk,
                byte_stream,
                provider_label,
                logical_model.clone(),
                wire,
                tx,
                Some((health_arc, upstream_id_owned)),
            ));
            return stream_gateway_sse(
                state,
                uid_opt,
                logical_model,
                client_format,
                rx,
                task,
                metering,
            );
        }

        let body_text = match crate::security::ssrf::read_response_bytes_bounded(
            resp,
            16 * 1024 * 1024,
        )
        .await
        {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                let msg = format!("upstream body read error: {e}");
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                continue;
            }
        };

        let mut settled =
            match parse_upstream_non_stream_body(&provider_label, &logical_model, wire, &body_text)
            {
                Ok(s) => s,
                Err(err) => {
                    let msg = err.to_string();
                    state.hosted_upstream_health.record_failure(
                        &route.upstream_id,
                        Utc::now().timestamp_millis(),
                        Some(&msg),
                    );
                    last_err = Some((StatusCode::BAD_GATEWAY, "upstream_protocol_error", msg));
                    continue;
                }
            };
        // Always return & meter the logical model ID requested by the client.
        settled.unified.model = logical_model.clone();
        state
            .hosted_upstream_health
            .record_success(&route.upstream_id, Utc::now().timestamp_millis());
        if let Some(ref mut ctx) = metering {
            ctx.upstream_cost_multiplier_bps = Some(route.cost_multiplier_bps);
        }

        let ttft_ms = metering
            .as_ref()
            .and_then(|ctx| i64::try_from(ctx.started_at.elapsed().as_millis()).ok());
        let envelope = capture_metered_usage(&state, &mut metering, &mut settled, ttft_ms);
        let mut out = serialize_gateway_response(client_format, &settled.unified);
        if let Some(ref env) = envelope {
            inject_usage_cost_envelope(&mut out, env);
        }
        return (StatusCode::OK, Json(out)).into_response();
    }

    drop(metering);
    if let Some((status, code, message)) = last_err {
        err_resp(status, code, &message)
    } else {
        err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_not_configured",
            "No healthy hosted upstream inference backend is available for this model",
        )
    }
}

/// Structured error returned by [`execute_hosted_internal_turn`] for server-side bots & feed.
pub(crate) enum HostedInternalTurnError {
    NotConfigured,
    BillingRejected(BillingRejection),
    Upstream {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
}

/// Completed metered response from [`execute_hosted_internal_turn`].
pub(crate) struct HostedInternalTurnResult {
    pub unified: UnifiedResponse,
    pub envelope: Option<UsageCostEnvelope>,
    pub model_id: String,
}

/// In-process metered hosted inference execution used by server-hosted bots (`caller_kind = "bot_im"`)
/// and community feed bots (`caller_kind = "feed"`) when the caller has no personal BYOK provider.
/// Performs atomic quota reservation -> multi-upstream failover -> usage capture with accurate
/// `upstream_cost_micros` and `caller_kind`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_hosted_internal_turn(
    state: &AppState,
    workspace_id: &str,
    user_id: UserId,
    session_id: Option<String>,
    unified: UnifiedRequest,
    preferred_source: Option<BillingSource>,
    caller_kind: &'static str,
    stream_tx: Option<mpsc::Sender<ProviderStreamEvent>>,
) -> Result<HostedInternalTurnResult, HostedInternalTurnError> {
    let pool = HostedRoutingPool::from_env();
    if !pool.is_ready() {
        return Err(HostedInternalTurnError::NotConfigured);
    }

    let logical_model = unified.model.clone();
    let now_ms = Utc::now().timestamp_millis();
    let candidates = pool.resolve_candidates_with_fallback(
        &logical_model,
        &state.hosted_upstream_health,
        now_ms,
    );
    if candidates.is_empty() {
        return Err(HostedInternalTurnError::NotConfigured);
    }

    let provider_label = lookup_model(&logical_model)
        .map(|m| m.vendor)
        .unwrap_or_else(|| "fabushi-hosted".to_string());
    let est_tokens = estimate_request_tokens(&unified);
    let request_id = format!("{caller_kind}_{}", Uuid::new_v4().simple());

    let res = state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: workspace_id.to_string(),
            user_id,
            api_key_id: None,
            is_service_account: false,
            request_id,
            model_id: logical_model.clone(),
            provider_id: provider_label.clone(),
            preferred_source,
            estimated_tokens: est_tokens,
            custom_cost_override: None,
            reservation_ttl_ms: 120_000,
            now_ms,
        })
        .map_err(HostedInternalTurnError::BillingRejected)?;

    let mut metering = Some(MeteringContext {
        guard: ReservationGuard::new(Arc::clone(&state.db), res.reservation_id),
        provider_id: provider_label.clone(),
        model_id: logical_model.clone(),
        api_key_id: None,
        session_id,
        custom_cost_override: None,
        estimated_prompt_tokens: est_tokens.input,
        upstream_cost_multiplier_bps: None,
        caller_kind,
        started_at: Instant::now(),
    });

    let empty_headers = HeaderMap::new();
    let wants_stream = unified.stream && stream_tx.is_some();
    let mut last_err: Option<(StatusCode, &'static str, String)> = None;

    for route in candidates {
        let wire =
            wire_format_for_upstream_kind(route.vendor_kind, GatewayResponseFormat::ChatCompletions);
        let mut forwarded = unified.clone();
        forwarded.model = route.upstream_model_id.clone();
        forwarded.stream = wants_stream;

        let url = resolve_upstream_http_url(
            &route.base_url,
            wire,
            &route.upstream_model_id,
            wants_stream,
        );
        let validated = match crate::security::ssrf::validate_outbound_url(
            &url,
            state.config.ssrf_allow_private_nets,
        )
        .await
        {
            Ok(v) => v,
            Err(reason) => {
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&reason),
                );
                last_err = Some((StatusCode::BAD_REQUEST, "ssrf_blocked", reason));
                continue;
            }
        };
        let client = match crate::security::ssrf::ssrf_http_client_for(
            &validated,
            true,
            Duration::from_secs(10),
            Duration::from_secs(120),
        ) {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::INTERNAL_SERVER_ERROR, "http_client_error", msg));
                continue;
            }
        };

        let upstream_headers =
            build_sanitized_upstream_headers(&empty_headers, wire, &route.api_key, None);
        let body = build_upstream_request_body(&forwarded, wire);
        let mut req_builder = client.post(&url).json(&body);
        for (k, v) in upstream_headers {
            req_builder = req_builder.header(k, v);
        }

        let resp = match req_builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                continue;
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let err_body = crate::security::ssrf::read_response_bytes_bounded(resp, 256 * 1024)
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let mapped = map_upstream_status_to_error(status, err_body);
            if is_failover_eligible_status(status) {
                let reason = format!("HTTP {}: {}", status.as_u16(), mapped.2);
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&reason),
                );
                last_err = Some(mapped);
                continue;
            }
            return Err(HostedInternalTurnError::Upstream {
                status: mapped.0,
                code: mapped.1,
                message: mapped.2,
            });
        }

        if wants_stream {
            let mut byte_stream = resp.bytes_stream();
            let first_chunk = match byte_stream.next().await {
                Some(Ok(bytes)) => Some(bytes),
                Some(Err(e)) => {
                    let msg = format!("stream error before first byte: {e}");
                    state.hosted_upstream_health.record_failure(
                        &route.upstream_id,
                        Utc::now().timestamp_millis(),
                        Some(&msg),
                    );
                    last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                    continue;
                }
                None => None,
            };

            let ttft_ms = metering
                .as_ref()
                .and_then(|ctx| i64::try_from(ctx.started_at.elapsed().as_millis()).ok());
            state
                .hosted_upstream_health
                .record_success(&route.upstream_id, Utc::now().timestamp_millis());
            if let Some(ref mut ctx) = metering {
                ctx.upstream_cost_multiplier_bps = Some(route.cost_multiplier_bps);
            }
            let Some(tx) = stream_tx else {
                return Err(HostedInternalTurnError::Upstream {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "stream_channel_missing",
                    message: "Missing stream channel for hosted bot turn".to_string(),
                });
            };
            let mut settled = consume_opened_upstream_http_stream(
                first_chunk,
                byte_stream,
                provider_label,
                logical_model.clone(),
                wire,
                tx,
                Some((
                    Arc::clone(&state.hosted_upstream_health),
                    route.upstream_id.clone(),
                )),
            )
            .await
            .map_err(|e| HostedInternalTurnError::Upstream {
                status: StatusCode::BAD_GATEWAY,
                code: "upstream_stream_error",
                message: e.to_string(),
            })?;

            let envelope = capture_metered_usage(state, &mut metering, &mut settled, ttft_ms);
            return Ok(HostedInternalTurnResult {
                unified: settled.unified,
                envelope,
                model_id: logical_model,
            });
        }

        let body_text = match crate::security::ssrf::read_response_bytes_bounded(
            resp,
            16 * 1024 * 1024,
        )
        .await
        {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                let msg = format!("upstream body read error: {e}");
                state.hosted_upstream_health.record_failure(
                    &route.upstream_id,
                    Utc::now().timestamp_millis(),
                    Some(&msg),
                );
                last_err = Some((StatusCode::BAD_GATEWAY, "upstream_error", msg));
                continue;
            }
        };
        let mut settled =
            match parse_upstream_non_stream_body(&provider_label, &logical_model, wire, &body_text)
            {
                Ok(s) => s,
                Err(err) => {
                    let msg = err.to_string();
                    state.hosted_upstream_health.record_failure(
                        &route.upstream_id,
                        Utc::now().timestamp_millis(),
                        Some(&msg),
                    );
                    last_err = Some((StatusCode::BAD_GATEWAY, "upstream_protocol_error", msg));
                    continue;
                }
            };
        settled.unified.model = logical_model.clone();
        state
            .hosted_upstream_health
            .record_success(&route.upstream_id, Utc::now().timestamp_millis());
        if let Some(ref mut ctx) = metering {
            ctx.upstream_cost_multiplier_bps = Some(route.cost_multiplier_bps);
        }
        let ttft_ms = metering
            .as_ref()
            .and_then(|ctx| i64::try_from(ctx.started_at.elapsed().as_millis()).ok());
        let envelope = capture_metered_usage(state, &mut metering, &mut settled, ttft_ms);
        return Ok(HostedInternalTurnResult {
            unified: settled.unified,
            envelope,
            model_id: logical_model,
        });
    }

    if let Some((status, code, message)) = last_err {
        Err(HostedInternalTurnError::Upstream {
            status,
            code,
            message,
        })
    } else {
        Err(HostedInternalTurnError::NotConfigured)
    }
}

fn serialize_gateway_response(format: GatewayResponseFormat, u: &UnifiedResponse) -> Value {
    match format {
        GatewayResponseFormat::ChatCompletions => unified_to_chat_completions_json(u),
        GatewayResponseFormat::Responses => unified_to_responses_json(u),
        GatewayResponseFormat::AnthropicMessages => unified_to_anthropic_json(u),
        GatewayResponseFormat::GeminiGenerateContent => unified_to_gemini_json(u),
    }
}

async fn execute_provider_router_completion(
    state: Arc<AppState>,
    uid: Option<UserId>,
    router: ProviderRouter,
    unified: UnifiedRequest,
    format: GatewayResponseFormat,
    mut metering: Option<MeteringContext>,
) -> Response {
    let stream_flag = unified.stream;
    let prov_req = unified_to_provider_request(unified);
    let model_hint = if prov_req.model.trim().is_empty() {
        router.active_info().1
    } else {
        prov_req.model.clone()
    };

    let exec_router = {
        let snap_pre = router.snapshot();
        let target_pid = snap_pre
            .model_profiles
            .get(&model_hint)
            .map(|p| p.provider_id.as_str())
            .unwrap_or(snap_pre.active_provider_id.as_str());
        if let Err(resp) = validate_router_providers_for_execution(
            &state,
            &router,
            Some(target_pid),
            Some(&model_hint),
        )
        .await
        {
            if let Some(ref mut ctx) = metering {
                ctx.guard.release_now();
            }
            return resp;
        }
        if let Some(cfg) = snap_pre.providers.get(target_pid)
            && cfg.api_mode != ApiMode::LocalHermes
        {
            let validated = match validate_provider_base_url(&state, &cfg.base_url).await {
                Ok(v) => v,
                Err(resp) => {
                    if let Some(ref mut ctx) = metering {
                        ctx.guard.release_now();
                    }
                    return resp;
                }
            };
            let timeout_secs = cfg.timeout_secs.max(30);
            match crate::security::ssrf::ssrf_http_client_for(
                &validated,
                false,
                Duration::from_secs(15),
                Duration::from_secs(timeout_secs),
            ) {
                Ok(pinned_client) => {
                    let pinned = ProviderRouter::new();
                    pinned.set_multi_tenant_server_mode(true);
                    pinned.sync_from_router(&router);
                    pinned.set_pinned_http_client(pinned_client);
                    pinned
                }
                Err(err) => {
                    if let Some(ref mut ctx) = metering {
                        ctx.guard.release_now();
                    }
                    return err_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "http_client_error",
                        &err.to_string(),
                    );
                }
            }
        } else {
            router.set_multi_tenant_server_mode(true);
            router.clone()
        }
    };

    if stream_flag {
        let (tx, rx) = mpsc::channel::<ProviderStreamEvent>(64);
        let task = tokio::spawn(async move {
            exec_router.complete(prov_req, Some(tx)).await.map(|resp| {
                let u = provider_response_to_unified(&resp);
                let tokens = provider_response_tokens(&resp);
                SettledGatewayResponse {
                    unified: u,
                    tokens,
                    upstream_id: None,
                    provider_resp_for_legacy: Some(resp),
                }
            })
        });
        return stream_gateway_sse(state, uid, model_hint, format, rx, task, metering);
    }

    match exec_router.complete(prov_req, None).await {
        Ok(resp) => {
            if let Some(u_id) = uid {
                record_gateway_usage_event(&state, u_id, &resp);
            }
            let mut settled = SettledGatewayResponse {
                unified: provider_response_to_unified(&resp),
                tokens: provider_response_tokens(&resp),
                upstream_id: None,
                provider_resp_for_legacy: Some(resp),
            };
            let ttft_ms = metering
                .as_ref()
                .and_then(|ctx| i64::try_from(ctx.started_at.elapsed().as_millis()).ok());
            let envelope = capture_metered_usage(&state, &mut metering, &mut settled, ttft_ms);
            let mut out = serialize_gateway_response(format, &settled.unified);
            if let Some(ref env) = envelope {
                inject_usage_cost_envelope(&mut out, env);
            }
            (StatusCode::OK, Json(out)).into_response()
        }
        Err(err) => {
            if let Some(ref mut ctx) = metering {
                ctx.guard.release_now();
            }
            map_gateway_provider_error(err, &router)
        }
    }
}

fn reserve_for_gateway(
    state: &AppState,
    caller: &GatewayCaller,
    headers: &HeaderMap,
    model_id: &str,
    provider_id: &str,
    preferred_source: Option<BillingSource>,
    estimated_tokens: OpenCodeTokenBreakdown,
    custom_cost_override: Option<ModelCostOverride>,
) -> Result<MeteringContext, Response> {
    let request_id = extract_gateway_request_id(headers);
    let session_id = extract_gateway_session_id(headers);
    let now_ms = Utc::now().timestamp_millis();
    let res = state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: caller.workspace_id().to_string(),
            user_id: caller.user_id(),
            api_key_id: caller.api_key_id(),
            is_service_account: caller.is_service_account(),
            request_id,
            model_id: model_id.to_string(),
            provider_id: provider_id.to_string(),
            preferred_source,
            estimated_tokens,
            custom_cost_override: custom_cost_override.clone(),
            reservation_ttl_ms: 120_000,
            now_ms,
        })
        .map_err(map_billing_rejection)?;

    Ok(MeteringContext {
        guard: ReservationGuard::new(Arc::clone(&state.db), res.reservation_id),
        provider_id: provider_id.to_string(),
        model_id: model_id.to_string(),
        api_key_id: caller.api_key_id(),
        session_id,
        custom_cost_override,
        estimated_prompt_tokens: estimated_tokens.input,
        upstream_cost_multiplier_bps: None,
        caller_kind: "gateway",
        started_at: Instant::now(),
    })
}

fn resolve_router_model_for_virtual_fallback(
    router: &ProviderRouter,
    requested_model: &str,
) -> String {
    let trimmed = requested_model.trim();
    if !gpui_telegram_agent::hermes::providers::is_fabushi_virtual_model(trimmed) {
        return trimmed.to_string();
    }
    let snap = router.snapshot();
    if let Some(cfg) = snap.providers.get(&snap.active_provider_id) {
        let explicitly_owned = cfg.default_model.eq_ignore_ascii_case(trimmed)
            || cfg
                .fallback_models
                .iter()
                .any(|m| m.eq_ignore_ascii_case(trimmed))
            || snap.model_profiles.values().any(|mp| {
                mp.provider_id == cfg.id
                    && (mp.model.eq_ignore_ascii_case(trimmed)
                        || mp.id.eq_ignore_ascii_case(trimmed))
            });
        if explicitly_owned {
            return trimmed.to_string();
        }
        if cfg.api_mode == ApiMode::GoogleVertex {
            return gpui_telegram_agent::hermes::providers::pick_active_vertex_model(cfg);
        }
        if !cfg.default_model.trim().is_empty()
            && !gpui_telegram_agent::hermes::providers::is_fabushi_virtual_model(&cfg.default_model)
        {
            return cfg.default_model.trim().to_string();
        }
    }
    trimmed.to_string()
}

async fn handle_gateway_completion_with_scope(
    headers: HeaderMap,
    state: Arc<AppState>,
    payload: Value,
    format: GatewayResponseFormat,
    scope: GatewayRouteScope,
    gemini_target: Option<(String, bool)>,
) -> Response {
    let unified = match (format, gemini_target) {
        (GatewayResponseFormat::GeminiGenerateContent, Some((model, stream))) => {
            match inbound_gemini_to_unified(&model, stream, &payload) {
                Ok(u) => u,
                Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_request", &msg),
            }
        }
        (GatewayResponseFormat::ChatCompletions, _) => {
            match inbound_chat_completions_to_unified(&payload) {
                Ok(u) => u,
                Err(e) => {
                    return err_resp(StatusCode::BAD_REQUEST, "invalid_request", &e.to_string());
                }
            }
        }
        (GatewayResponseFormat::Responses, _) => match inbound_responses_to_unified(&payload) {
            Ok(u) => u,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_request", &e.to_string()),
        },
        (GatewayResponseFormat::AnthropicMessages, _) => {
            match inbound_anthropic_to_unified(&payload) {
                Ok(u) => u,
                Err(e) => {
                    return err_resp(StatusCode::BAD_REQUEST, "invalid_request", &e.to_string());
                }
            }
        }
        (GatewayResponseFormat::GeminiGenerateContent, None) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "Missing Gemini model and action path",
            );
        }
    };

    let caller = match resolve_gateway_caller(
        &headers,
        &state,
        ApiKeyResourceScope::ModelsRequest,
        scope,
        Some(&unified.model),
    ) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    if let (Some(auth_caller), Some(cid)) = (
        caller.authenticated(),
        payload.get("chat_id").and_then(|v| v.as_i64()),
    ) {
        if let Err(resp) = check_active_membership(&state, ChatId(cid), auth_caller.user_id) {
            return resp;
        }
    }

    let est_tokens = estimate_request_tokens(&unified);

    // 1. Workspace BYOK routing (`console-<slug>/<model>` or `x-opencode-provider: console-<slug>`)
    if scope != GatewayRouteScope::InferenceGo {
        if let Some((slug, upstream_model)) = detect_console_byok(&headers, &unified.model) {
            let Some(auth_caller) = caller.authenticated() else {
                return err_resp(
                    StatusCode::UNAUTHORIZED,
                    "auth_required",
                    "Authentication is required for workspace BYOK providers",
                );
            };
            let byok = match state
                .db
                .billing_get_byok_provider_with_secret(&auth_caller.workspace_id, &slug)
            {
                Ok(Some(rec)) if rec.enabled => rec,
                Ok(_) => {
                    return err_resp(
                        StatusCode::NOT_FOUND,
                        "byok_provider_not_found",
                        &format!("Workspace BYOK provider `console-{slug}` not found or disabled"),
                    );
                }
                Err(e) => {
                    return err_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "billing_db_error",
                        &e.to_string(),
                    );
                }
            };
            let provider_id = format!("console-{}", byok.slug);
            let cost_override = byok
                .custom_cost
                .clone()
                .or_else(|| Some(zero_cost_override()));
            let metering = match reserve_for_gateway(
                &state,
                &caller,
                &headers,
                &upstream_model,
                &provider_id,
                Some(BillingSource::Byok),
                est_tokens,
                cost_override,
            ) {
                Ok(m) => m,
                Err(resp) => return resp,
            };
            let actor_jwt = if byok.send_identity {
                match mint_byok_actor_jwt(&state, auth_caller, &byok) {
                    Ok(tok) => Some(tok),
                    Err(resp) => return resp,
                }
            } else {
                None
            };
            let mut forwarded = unified;
            forwarded.model = upstream_model;
            return execute_http_upstream_completion(
                state,
                &caller,
                &headers,
                forwarded,
                format,
                &byok.base_url,
                &byok.api_key_secret,
                &byok.provider_kind,
                provider_id,
                actor_jwt,
                Some(metering),
            )
            .await;
        }
    }

    let hosted_pool = HostedRoutingPool::from_env();

    // 2. Legacy `/api/v1/magpie/v1/*` personal ProviderRouter path (unless explicitly hosted,
    //    first-party `"fabushi"` session, or public free)
    let explicit_hosted = headers
        .get("x-fabushi-billing-mode")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("hosted"));

    if scope == GatewayRouteScope::MagpieLegacy && !explicit_hosted {
        if let Some(auth_caller) = caller.authenticated() {
            let router = user_router(&state, auth_caller.user_id);
            let active_pid = router.active_info().0;
            let is_first_party_fabushi = active_pid.eq_ignore_ascii_case("fabushi");
            if !router.needs_provider_selection() && !is_first_party_fabushi {
                let metering = match reserve_for_gateway(
                    &state,
                    &caller,
                    &headers,
                    &unified.model,
                    &active_pid,
                    Some(BillingSource::Byok),
                    est_tokens,
                    Some(zero_cost_override()),
                ) {
                    Ok(m) => m,
                    Err(resp) => return resp,
                };
                return execute_provider_router_completion(
                    state,
                    Some(auth_caller.user_id),
                    router,
                    unified,
                    format,
                    Some(metering),
                )
                .await;
            }
            if !is_first_party_fabushi
                && !is_curated_free_model(&unified.model)
                && !hosted_pool.is_ready()
            {
                return execute_provider_router_completion(
                    state,
                    Some(auth_caller.user_id),
                    router,
                    unified,
                    format,
                    None,
                )
                .await;
            }
        }
    }

    // 3. Hosted Inference (`/api/v1/inference/*`), Go (`/api/v1/inference/go/v1/*`), or Public Free
    let preferred_source = match scope {
        GatewayRouteScope::InferenceGo => Some(BillingSource::Go),
        _ => match &caller {
            GatewayCaller::PublicFree { .. } => Some(BillingSource::Free),
            GatewayCaller::Authenticated(_) => None,
        },
    };
    let provider_label = lookup_model(&unified.model)
        .map(|m| m.vendor)
        .unwrap_or_else(|| "fabushi-hosted".to_string());

    if hosted_pool.is_ready() {
        let now_ms = Utc::now().timestamp_millis();
        let candidates = hosted_pool.resolve_candidates_with_fallback(
            &unified.model,
            &state.hosted_upstream_health,
            now_ms,
        );
        if !candidates.is_empty() {
            let metering = match reserve_for_gateway(
                &state,
                &caller,
                &headers,
                &unified.model,
                &provider_label,
                preferred_source,
                est_tokens,
                None,
            ) {
                Ok(m) => m,
                Err(resp) => return resp,
            };
            return execute_hosted_pool_completion(
                state,
                &caller,
                &headers,
                unified,
                format,
                candidates,
                provider_label,
                Some(metering),
            )
            .await;
        }
    }

    // Personal BYOK fallback when hosted pool has no route for the requested model:
    // - Never route `/api/v1/inference/go/*` onto a personal provider key.
    // - Always reserve & capture personal `user_router` calls as `BillingSource::Byok` with
    //   `zero_cost_override()` so the caller's paid Credits / Go allowance are never deducted
    //   for their own API key.
    // - Never forward virtual Fabushi Cloud model IDs (`fabushi-free-coder`, `fabushi/free-fast`,
    //   etc.) verbatim to a personal/global BYOK provider (e.g. Google Vertex AI).
    if scope != GatewayRouteScope::InferenceGo {
        if let Some(auth_caller) = caller.authenticated() {
            let router = user_router(&state, auth_caller.user_id);
            let active_pid = router.active_info().0;
            if !router.needs_provider_selection() && !active_pid.eq_ignore_ascii_case("fabushi") {
                let mut forwarded = unified;
                forwarded.model =
                    resolve_router_model_for_virtual_fallback(&router, &forwarded.model);
                let metering = match reserve_for_gateway(
                    &state,
                    &caller,
                    &headers,
                    &forwarded.model,
                    &active_pid,
                    Some(BillingSource::Byok),
                    est_tokens,
                    Some(zero_cost_override()),
                ) {
                    Ok(m) => m,
                    Err(resp) => return resp,
                };
                return execute_provider_router_completion(
                    state,
                    Some(auth_caller.user_id),
                    router,
                    forwarded,
                    format,
                    Some(metering),
                )
                .await;
            }
        }
    }

    let global_router = state.fabushi_core().providers().clone();
    let global_pid = global_router.active_info().0;
    if !global_router.needs_provider_selection() && !global_pid.eq_ignore_ascii_case("fabushi") {
        let mut forwarded = unified;
        forwarded.model =
            resolve_router_model_for_virtual_fallback(&global_router, &forwarded.model);
        let metering = match reserve_for_gateway(
            &state,
            &caller,
            &headers,
            &forwarded.model,
            &provider_label,
            preferred_source,
            est_tokens,
            None,
        ) {
            Ok(m) => m,
            Err(resp) => return resp,
        };
        return execute_provider_router_completion(
            state,
            caller.authenticated().map(|c| c.user_id),
            global_router,
            forwarded,
            format,
            Some(metering),
        )
        .await;
    }

    let requested_model = unified.model.clone();
    let hint = if hosted_pool.is_ready() {
        format!(
            "Model `{requested_model}` has no configured hosted upstream route. Configure an upstream provider key (e.g. OPENROUTER_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY / OPENAI_API_KEY) or add a personal/workspace BYOK provider."
        )
    } else {
        "No hosted upstream inference backend or personal AI provider is configured. Configure server hosted upstream keys (FABUSHI_HOSTED_UPSTREAMS_JSON or vendor API keys) or connect a personal AI provider.".to_string()
    };
    err_resp(StatusCode::SERVICE_UNAVAILABLE, "provider_not_configured", &hint)
}

async fn list_gateway_models(
    headers: HeaderMap,
    state: Arc<AppState>,
    scope: GatewayRouteScope,
) -> Response {
    let caller = match resolve_gateway_caller(
        &headers,
        &state,
        ApiKeyResourceScope::ModelsRead,
        scope,
        None,
    ) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let hosted_pool = HostedRoutingPool::from_env();
    let global_router = state.fabushi_core().providers().clone();
    let global_router_usable = !global_router.needs_provider_selection()
        && !global_router.active_info().0.eq_ignore_ascii_case("fabushi");
    let hosted_gateway_ready = hosted_pool.is_ready() || global_router_usable;

    let mut seen = HashSet::new();
    let mut data = Vec::new();
    let now = Utc::now().timestamp();

    // Pre-collect authenticated user's personal & workspace BYOK routable models and plan tier
    // so catalog `available` flags accurately reflect both hosted pool and personal/BYOK routes.
    let mut plan_tier: Option<String> = None;
    let mut user_routable_models: HashSet<String> = HashSet::new();
    let mut byok_extra_rows: Vec<Value> = Vec::new();
    let mut personal_extra_rows: Vec<(String, Value)> = Vec::new();

    if let Some(auth_caller) = caller.authenticated() {
        if let Ok(Some(ws)) = state.db.billing_get_workspace(&auth_caller.workspace_id) {
            plan_tier = Some(ws.plan_tier.as_str().to_string());
        } else {
            plan_tier = Some("free".to_string());
        }

        if let Ok(byok_list) = state
            .db
            .billing_list_byok_providers(&auth_caller.workspace_id)
        {
            for byok in byok_list.into_iter().filter(|b| b.enabled) {
                let prefix = format!("console-{}", byok.slug);
                for model_name in byok.models {
                    user_routable_models.insert(model_name.clone());
                    let full_id = format!("{prefix}/{model_name}");
                    user_routable_models.insert(full_id.clone());
                    byok_extra_rows.push(json!({
                        "id": full_id,
                        "model_id": full_id,
                        "object": "model",
                        "created": now,
                        "owned_by": prefix,
                        "vendor": prefix,
                        "display_name": format!("{} / {}", byok.display_name, model_name),
                        "tier": "byok",
                        "is_free": false,
                        "included_in_go": false,
                        "available": true,
                        "input_per_million_micros": 0,
                        "output_per_million_micros": 0,
                        "context_window": 128_000,
                    }));
                }
            }
        }

        let router = user_router(&state, auth_caller.user_id);
        if router.verify_all_providers_availability(false).await {
            persist_user_router(&state, auth_caller.user_id);
        }
        let snap = router.snapshot();

        for group_id in snap.routing_groups.keys() {
            let model_id = format!("group/{group_id}");
            user_routable_models.insert(model_id.clone());
            personal_extra_rows.push((
                model_id.clone(),
                json!({
                    "id": model_id,
                    "model_id": model_id,
                    "object": "model",
                    "created": now,
                    "owned_by": "magpie-group",
                    "vendor": "magpie-group",
                    "display_name": model_id,
                    "tier": "byok",
                    "is_free": false,
                    "included_in_go": false,
                    "available": true,
                    "input_per_million_micros": 0,
                    "output_per_million_micros": 0,
                    "context_window": 128_000,
                }),
            ));
        }
        for prof in snap.model_profiles.values() {
            if prof.provider_id.eq_ignore_ascii_case("fabushi")
                || (scope != GatewayRouteScope::MagpieLegacy
                    && (prof.provider_id == "local_hermes"
                        || prof.api_mode == ApiMode::LocalHermes))
            {
                continue;
            }
            let owner_usable = if prof.provider_id == "local_hermes" {
                snap.allow_local_fallback
            } else {
                snap.providers.contains_key(&prof.provider_id)
                    && ProviderRouter::provider_availability_in_state(&snap, &prof.provider_id)
                        .usable
            };
            if !owner_usable {
                continue;
            }
            user_routable_models.insert(prof.model.clone());
            personal_extra_rows.push((
                prof.model.clone(),
                json!({
                    "id": prof.model,
                    "model_id": prof.model,
                    "object": "model",
                    "created": now,
                    "owned_by": prof.provider_id,
                    "vendor": prof.provider_id,
                    "display_name": prof.model,
                    "tier": "byok",
                    "is_free": false,
                    "included_in_go": false,
                    "available": true,
                    "input_per_million_micros": 0,
                    "output_per_million_micros": 0,
                    "context_window": prof.context_window,
                }),
            ));
        }
        for p in snap.providers.values() {
            if p.id.eq_ignore_ascii_case("fabushi")
                || (scope != GatewayRouteScope::MagpieLegacy
                    && (p.id == "local_hermes" || p.api_mode == ApiMode::LocalHermes))
            {
                continue;
            }
            let usable = ProviderRouter::provider_availability_in_state(&snap, &p.id).usable;
            if !usable {
                continue;
            }
            if !p.default_model.trim().is_empty() {
                user_routable_models.insert(p.default_model.clone());
                personal_extra_rows.push((
                    p.default_model.clone(),
                    json!({
                        "id": p.default_model,
                        "model_id": p.default_model,
                        "object": "model",
                        "created": now,
                        "owned_by": p.id,
                        "vendor": p.id,
                        "display_name": p.default_model,
                        "tier": "byok",
                        "is_free": false,
                        "included_in_go": false,
                        "available": true,
                        "input_per_million_micros": 0,
                        "output_per_million_micros": 0,
                        "context_window": 128_000,
                    }),
                ));
            }
        }
    }

    if scope == GatewayRouteScope::InferenceHosted {
        let include_paid = caller.authenticated().is_some();
        for desc in hosted_pool.hosted_model_descriptors(None) {
            if !include_paid && !desc.is_free {
                continue;
            }
            if seen.insert(desc.model_id.clone()) {
                let available = desc.available
                    || global_router_usable
                    || user_routable_models.contains(&desc.model_id);
                let mut row = json!({
                    "id": desc.model_id,
                    "model_id": desc.model_id,
                    "object": "model",
                    "created": now,
                    "owned_by": desc.vendor,
                    "vendor": desc.vendor,
                    "display_name": desc.display_name,
                    "tier": desc.tier,
                    "is_free": desc.is_free,
                    "included_in_go": desc.included_in_go,
                    "available": available,
                    "input_per_million_micros": desc.input_per_million_micros,
                    "output_per_million_micros": desc.output_per_million_micros,
                    "context_window": desc.context_window,
                });
                if let Some(cap) = desc.go_monthly_cap_micros {
                    row["go_monthly_cap_micros"] = json!(cap);
                }
                data.push(row);
            }
        }
    }

    for row in byok_extra_rows {
        if let Some(id) = row.get("id").and_then(Value::as_str) {
            if seen.insert(id.to_string()) {
                data.push(row);
            }
        }
    }
    for (id, row) in personal_extra_rows {
        if seen.insert(id) {
            data.push(row);
        }
    }

    let mut payload = json!({
        "object": "list",
        "data": data,
        "hosted_gateway_ready": hosted_gateway_ready,
    });
    if let Some(tier) = plan_tier {
        payload["plan_tier"] = json!(tier);
    }

    (StatusCode::OK, Json(payload)).into_response()
}

/// Builds the OpenCode-compatible `/api/v1/inference/*` metered gateway router.
///
/// Note: `GET /api/v1/inference/go/v1/usage` and `GET /api/v1/inference/.well-known/jwks.json`
/// are mounted in `crate::routes::billing::router()` and are intentionally not duplicated here.
pub fn inference_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/inference/models", get(inference_gateway_models))
        .route(
            "/api/v1/inference/openai/v1/chat/completions",
            post(inference_openai_chat_completions),
        )
        .route(
            "/api/v1/inference/openai/v1/responses",
            post(inference_openai_responses),
        )
        .route(
            "/api/v1/inference/anthropic/v1/messages",
            post(inference_anthropic_messages),
        )
        .route(
            "/api/v1/inference/google/v1beta/models/{*model_action}",
            post(inference_google_generate_content),
        )
        .route(
            "/api/v1/inference/go/v1/chat/completions",
            post(inference_go_chat_completions),
        )
        .route(
            "/api/v1/inference/go/v1/messages",
            post(inference_go_messages),
        )
        .route(
            "/api/v1/inference/go/v1/responses",
            post(inference_go_responses),
        )
}

async fn inference_gateway_models(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    list_gateway_models(headers, state, GatewayRouteScope::InferenceHosted).await
}

async fn inference_openai_chat_completions(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::ChatCompletions,
        GatewayRouteScope::InferenceHosted,
        None,
    )
    .await
}

async fn inference_openai_responses(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::Responses,
        GatewayRouteScope::InferenceHosted,
        None,
    )
    .await
}

async fn inference_anthropic_messages(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::AnthropicMessages,
        GatewayRouteScope::InferenceHosted,
        None,
    )
    .await
}

async fn inference_google_generate_content(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(model_action): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let (model, stream) = match parse_gemini_model_action(&model_action) {
        Ok(parsed) => parsed,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_request", &msg),
    };
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::GeminiGenerateContent,
        GatewayRouteScope::InferenceHosted,
        Some((model, stream)),
    )
    .await
}

async fn inference_go_chat_completions(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::ChatCompletions,
        GatewayRouteScope::InferenceGo,
        None,
    )
    .await
}

async fn inference_go_messages(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::AnthropicMessages,
        GatewayRouteScope::InferenceGo,
        None,
    )
    .await
}

async fn inference_go_responses(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::Responses,
        GatewayRouteScope::InferenceGo,
        None,
    )
    .await
}

/// GET /api/v1/magpie/v1/models
pub async fn magpie_gateway_models(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    list_gateway_models(headers, state, GatewayRouteScope::MagpieLegacy).await
}

/// POST /api/v1/magpie/v1/chat/completions
pub async fn magpie_gateway_chat_completions(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::ChatCompletions,
        GatewayRouteScope::MagpieLegacy,
        None,
    )
    .await
}

/// POST /api/v1/magpie/v1/responses
pub async fn magpie_gateway_responses(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::Responses,
        GatewayRouteScope::MagpieLegacy,
        None,
    )
    .await
}

/// POST /api/v1/magpie/v1/messages
pub async fn magpie_gateway_messages(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    handle_gateway_completion_with_scope(
        headers,
        state,
        payload,
        GatewayResponseFormat::AnthropicMessages,
        GatewayRouteScope::MagpieLegacy,
        None,
    )
    .await
}

#[cfg(test)]
mod cloud_oauth_boundary_tests {
    use super::*;
    use crate::config::ServerConfig;
    use axum::body::Bytes;
    use gpui_telegram_core::SessionToken;

    #[test]
    fn cloud_oauth_policy_helpers_classify_headers_and_providers() {
        let mut h = HeaderMap::new();
        assert!(!header_allows_cloud_oauth_sync(&h));
        h.insert(HEADER_ALLOW_CLOUD_OAUTH_SYNC, HeaderValue::from_static("0"));
        assert!(!header_allows_cloud_oauth_sync(&h));
        h.insert(HEADER_ALLOW_CLOUD_OAUTH_SYNC, HeaderValue::from_static("1"));
        assert!(header_allows_cloud_oauth_sync(&h));
        h.insert(
            HEADER_ALLOW_CLOUD_OAUTH_SYNC,
            HeaderValue::from_static("TRUE"),
        );
        assert!(header_allows_cloud_oauth_sync(&h));

        assert!(!is_server_multi_tenant_cloud_host("127.0.0.1"));
        assert!(!is_server_multi_tenant_cloud_host("localhost"));
        assert!(!is_server_multi_tenant_cloud_host("::1"));
        assert!(is_server_multi_tenant_cloud_host("0.0.0.0"));

        assert!(is_personal_chatgpt_oauth_integration(
            "chatgpt",
            "chatgpt-token-sharing"
        ));
        assert!(is_personal_chatgpt_oauth_integration(
            "openai",
            "chatgpt-browser"
        ));
        assert!(is_personal_chatgpt_oauth_integration(
            "openai",
            "chatgpt-headless"
        ));
        assert!(!is_personal_chatgpt_oauth_integration("openai", "api-key"));
        assert!(!is_personal_chatgpt_oauth_integration("fabushi", "device"));

        assert!(is_personal_codex_provider_request(
            Some(ApiMode::CodexResponses),
            None,
            None
        ));
        assert!(is_personal_codex_provider_request(
            Some(ApiMode::ChatCompletions),
            Some("https://chatgpt.com/backend-api/codex"),
            None
        ));
        assert!(is_personal_codex_provider_request(
            None,
            None,
            Some("codex:user@example.com")
        ));
        assert!(!is_personal_codex_provider_request(
            Some(ApiMode::ChatCompletions),
            Some("https://api.openai.com/v1"),
            Some("custom-openai")
        ));
    }

    #[tokio::test]
    async fn multi_tenant_cloud_rejects_codex_and_chatgpt_oauth_without_opt_in_header() {
        let cfg = ServerConfig {
            host: "0.0.0.0".to_string(),
            ssrf_allow_private_nets: true,
            ..ServerConfig::default()
        };
        let state = Arc::new(AppState::new(cfg));
        let uid = UserId(707_101);

        // 1. CodexResponses upsert on multi-tenant cloud host WITHOUT opt-in header -> 403 Forbidden
        let codex_json = json!({
            "provider_id": "codex:user@example.com",
            "api_mode": "codex_responses",
            "base_url": "http://127.0.0.1:1/backend-api/codex",
            "no_key_required": true,
            "activate": false
        });
        let codex_req_denied: MagpieUpsertProviderRequest =
            serde_json::from_value(codex_json.clone()).expect("deserialize codex req");
        let denied_resp = upsert_provider_impl(
            Arc::clone(&state),
            uid,
            HeaderMap::new(),
            codex_req_denied,
            None,
        )
        .await;
        assert_eq!(denied_resp.status(), StatusCode::FORBIDDEN);

        // 2. Same request WITH explicit `X-Fabushi-Allow-Cloud-OAuth-Sync: 1` passes the 403 gate
        //    and sets `cloud_oauth_opted_in = true` with ZERO internal HTTP headers stored.
        let mut opt_in_headers = HeaderMap::new();
        opt_in_headers.insert(HEADER_ALLOW_CLOUD_OAUTH_SYNC, HeaderValue::from_static("1"));
        let codex_req_allowed: MagpieUpsertProviderRequest =
            serde_json::from_value(codex_json).expect("deserialize codex req allowed");
        let allowed_resp = upsert_provider_impl(
            Arc::clone(&state),
            uid,
            opt_in_headers,
            codex_req_allowed,
            None,
        )
        .await;
        assert_eq!(allowed_resp.status(), StatusCode::OK);
        let snap = user_router(&state, uid).snapshot();
        let stored = snap
            .providers
            .get("codex:user@example.com")
            .expect("opted-in codex provider stored");
        assert!(stored.cloud_oauth_opted_in);
        assert!(
            stored.headers.is_empty(),
            "internal opt-in marker must never be stored in outbound HTTP headers"
        );

        // 3. `/api/v1/integrations/openai/connect/oauth` (`chatgpt-browser`) WITHOUT opt-in header -> 403 Forbidden
        //    even if the client tries to inject `metadata.cloud_oauth_sync_opted_in = true`.
        let auth = AuthBearer {
            session: SessionToken::new(
                "sess-cloud-oauth-test",
                uid,
                Utc::now() + chrono::Duration::hours(1),
                "test-desktop",
                "tok-cloud-oauth-test",
            ),
            user_id: uid,
            device_id: Some("dev-test".to_string()),
        };
        let oauth_body = Bytes::from(
            json!({
                "method_id": "chatgpt-browser",
                "metadata": { "cloud_oauth_sync_opted_in": true }
            })
            .to_string(),
        );
        let oauth_resp = crate::routes::integrations_api::oauth_connect::start_oauth(
            auth,
            HeaderMap::new(),
            State(Arc::clone(&state)),
            Path("openai".to_string()),
            oauth_body,
        )
        .await;
        assert_eq!(oauth_resp.status(), StatusCode::FORBIDDEN);

        state.shutdown();
    }

    #[test]
    fn inbound_gemini_thinking_level_maps_to_unified_budget() {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "summarize" }] }],
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingLevel": "HIGH",
                    "includeThoughts": true
                }
            }
        });
        let req = inbound_gemini_to_unified("gemini-4-argon", false, &body)
            .expect("valid inbound Gemini thinkingLevel request");
        assert_eq!(req.thinking_budget_tokens, Some(12_288));

        let body_low = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "quick" }] }],
            "generation_config": {
                "thinking_config": {
                    "thinking_level": "low"
                }
            }
        });
        let req_low = inbound_gemini_to_unified("gemini-3.8-flash", true, &body_low)
            .expect("valid snake_case thinking_level request");
        assert_eq!(req_low.thinking_budget_tokens, Some(1024));
    }

    #[test]
    fn resolve_router_model_for_virtual_fallback_remaps_fabushi_free_on_vertex() {
        let router = ProviderRouter::new();
        let cfg = ProviderConfig::google_vertex(
            "google_vertex:bhrum21@gmail.com",
            "Google Vertex AI",
            "https://aiplatform.googleapis.com/v1",
            "gemini-2.5-flash",
            Some("proj-1".into()),
        );
        router.register_provider(cfg);
        router
            .set_active("google_vertex:bhrum21@gmail.com", Some("gemini-2.5-flash"))
            .unwrap();

        assert_eq!(
            resolve_router_model_for_virtual_fallback(&router, "fabushi-free-coder"),
            "gemini-3.8-flash",
            "virtual fabushi-free-coder must map to active GA Vertex model instead of leaking verbatim or hitting retired gemini-2.5-flash"
        );
        assert_eq!(
            resolve_router_model_for_virtual_fallback(&router, "fabushi/free-fast"),
            "gemini-3.8-flash"
        );
        assert_eq!(
            resolve_router_model_for_virtual_fallback(&router, "gemini-4-neon"),
            "gemini-4-neon",
            "non-virtual models must pass through untouched"
        );
    }
}


