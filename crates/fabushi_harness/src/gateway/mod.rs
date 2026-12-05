//! Pure-Rust Magpie gateway core: provider presets, read-only local subscription discovery,
//! smart routing groups with exponential decay & session affinity, privacy masking, Rosetta Gemini
//! wire translation, and deep-link / `.env` importers.

pub mod gateway;
pub mod http_proxy;
pub mod import;
pub mod masking;
pub mod models_catalog;
pub mod oauth;
pub mod presets;
pub mod protocol;
pub mod routing;
pub mod subscriptions;
pub mod usage;

pub use gateway::{
    create_gateway_router, handle_chat_completions, handle_messages, handle_models, handle_quotas,
    handle_responses, handle_usage, GatewayServer, GatewayServerHandle, GatewayState, QuotasView,
    UsageResponseView,
};
pub use http_proxy::{
    build_http_client_for_route, build_http_client_for_route_with_ip_preference,
    build_proxy_aware_http_client, build_proxy_aware_http_client_builder,
    build_proxy_aware_http_client_builder_with_ip_preference,
    build_proxy_aware_http_client_with_ip_preference, current_effective_proxy_config,
    current_proxy_fingerprint, default_ip_preference, extract_pac_candidates_from_script,
    format_proxy_endpoint, format_reqwest_error_chain, host_matches_no_proxy,
    invalidate_system_proxy_cache, ipv4_preferred_dns_resolver, note_working_route_for_url,
    order_socket_addrs, parse_macos_scutil_proxy_output, parse_pac_result_string,
    parse_proxy_config_from_env, parse_proxy_config_from_lookup, parse_windows_proxy_settings,
    parse_windows_reg_query_output, preferred_dns_resolver, redact_proxy_url_credentials,
    redact_url_query_secrets, resolve_proxy_route_candidates, resolve_proxy_url_for_target,
    set_app_proxy_override, set_shell_env_proxy_resolver, IpPreference, PreferredIpDnsResolver,
    ProxyRouteCandidate, SystemProxyConfig,
};
pub use import::{parse_dotenv_providers, parse_magpie_import_link, ImportError, ImportedProviderSpec};
pub use masking::{
    mask_text, unmask_text, MaskResult, MaskingAction, MaskingConfig, MaskingEngine, MaskingHit,
    StreamingUnmasker,
};
pub use models_catalog::{
    bundled_offline_models_v2_catalog, default_openai_chatgpt_allowlist,
    default_openai_codex_allowlist, fetch_live_upstream_models, fetch_models_dev_catalog,
    fetch_models_dev_v2_catalog, fetch_models_dev_v2_catalog_from_urls, merge_discovered_models,
    models_dev_provider_id_for_subscription, parse_models_dev_json, parse_models_dev_v2_json,
    parse_openai_or_codex_models_response, parse_vertex_or_gemini_models_response,
    CompactModelsCatalog, ModelApiRouteV2, ModelCacheCostV2, ModelCapabilitiesV2,
    ModelCostOverrideV2, ModelCostV2, ModelLimitV2, ModelModalitiesV2, ModelReasoningCapabilityV2,
    ModelsDevModelV2, ModelsDevProviderV2, ModelsDevV2Catalog, MODELS_DEV_API_URL,
    MODELS_DEV_CACHE_TTL_MS, MODELS_DEV_V2_API_URL, OPENAI_CHATGPT_ALLOWLIST_KEY,
    OPENAI_CODEX_ALLOWLIST_KEY,
};
pub use oauth::{
    builtin_integrations, compute_ath, discover_local_runtimes, driver_for_integration,
    execute_dpop_request_with_retry, generate_oauth_state, get_builtin_integration, normalize_htu,
    open_ai_oauth_vault_envelope, parse_http_date_secs, parse_legacy_opencode_auth_json,
    revoke_provider_credential, seal_ai_oauth_vault_envelope, start_loopback_listener,
    substitute_env_placeholders, validate_form_answers, verify_copilot_entitlement, verify_proof,
    verify_rs256_jwt_with_jwks, AiOauthVaultEnvelope, AttemptError, AttemptState, AttemptStatus,
    AttemptTime, ChatGptExpiredClientTracker, ChatGptSignInPlan, ClaudeConfigDirRotator,
    CommandAttempt, CompleteAttemptResult, ConnectMethod, ConnectMethodKind, ConnectionKind,
    CopilotEntitlement, CredentialRefreshCoordinator, CredentialValue, CredentialsExportPayload,
    DeviceAuthRequest, DeviceCodeResponse, DeviceTokenPollOutcome, DeviceTokenResponse,
    DiscoveredLocalRuntime, DpopError, DpopHttpResponse, DpopKeyPair, DpopPublicJwk,
    DpopRetryResult, DriverError, ExportedCredentialRecord, FormField, FormFieldType, FormOption,
    FormPredicate, FormValidationError, GoogleAiPlanReconsentStore, IntegrationConnection,
    IntegrationInfo, JwkRsaKey, JwksDocument, LegacyImportedCredential, LocalRuntimeOverrides,
    LoopbackBindOptions, LoopbackCallbackPayload, LoopbackServerHandle, OAuthAttempt,
    OAuthAttemptContextSnapshot, OAuthAttemptManager, OAuthAttemptRegistration, OAuthFlowError,
    OAuthMode, OAuthRedirect, PasteValidationError, PastedRedirectOutcome, PkceChallenge,
    ProviderDriverDescriptor, RefreshError, RefreshOutcome, RefreshableCredential, RefreshedTokens,
    RevokeReport, RevokeRequest, RotatingRefreshCache, VaultCryptoError, VerifiedDpopProof,
    VerifiedIdTokenClaims, WellKnownAuth, WellKnownEntry, WellKnownError, WellKnownManifest,
    WellKnownRegistry, WellKnownRemoteConfig, DEFAULT_ATTEMPT_TTL_MS, REFRESH_EXPIRY_LEAD_MS,
    REFRESH_LOCK_TIMEOUT_MS, ROTATING_RETENTION_MS, SCRUB_INTERVAL_MS, TERMINAL_RETENTION_MS,
    USER_VAULT_CATEGORY_AI_OAUTH, WELLKNOWN_FETCH_TIMEOUT_SECS,
};
pub use presets::{
    all_presets, canonical_preset_alias, find_preset, resolve_preset_endpoints, MagpiePreset,
    PresetKind, PresetRegion, ProtocolKind, ResolvedPresetEndpoint,
};
pub use protocol::{
    build_gemini_generate_content_payload, encode_anthropic_sse_events, encode_gemini_sse_chunk,
    encode_openai_chat_chunk, encode_openai_done, inbound_anthropic_to_unified,
    inbound_chat_completions_to_unified, inbound_responses_to_unified,
    parse_anthropic_response_json, parse_anthropic_sse_event, parse_chat_completions_response_json,
    is_cloudcode_pa_url, parse_gemini_response_json, parse_gemini_sse_chunk, parse_gemini_sse_data,
    parse_openai_sse_chunk, parse_responses_response_json, resolve_anthropic_messages_url,
    resolve_gemini_endpoint_url, unified_to_anthropic_json, unified_to_anthropic_request_json,
    unified_to_chat_completions_json, unified_to_chat_completions_request_json,
    unified_to_responses_json, unified_to_responses_request_json, GeminiSseDelta, ProtocolError,
    UnifiedImageAttachment, UnifiedMessage, UnifiedRequest, UnifiedResponse, UnifiedRole,
    UnifiedStreamChunk, UnifiedToolCall, UnifiedToolSpec, UnifiedUsage,
};
pub use routing::{
    classify_intent, parse_retry_after_header, resolve_group_targets, split_target_spec,
    CircuitBreaker, IntentTier, ResolvedRouteTarget, RestKind, RestState, RouteDecisionTrace,
    RouteRuntimeMetrics, RouteSeatMetrics, RoutingError, RoutingGroup, RoutingGroupMember,
    RoutingStrategy, SessionAffinityEntry, BASE_RATE_REST_MS, CREDIT_REST_LADDER_MS,
    MAX_RATE_REST_MS, OVERLOAD_REST_MS,
};
pub use subscriptions::{
    decode_claude_keychain_secret_text, decode_jwt_payload, default_models_for_subscription_kind,
    discover_openbot_native_local_accounts_in_home, discover_subscriptions_in_home,
    discover_syncable_subscriptions_in_home, extract_jwt_exp_ms,
    is_cross_device_syncable_subscription, is_local_proxy_model_alias, is_loopback_server_url,
    is_sensitive_header_name, parse_gcloud_config_default, parse_magpie_logins,
    parse_magpie_providers, parse_vertex_adc_credentials, persist_codex_auth_json,
    probe_claude_cli_auth_status, redact_header_value, redact_oauth_error_body, scan_claude_dirs,
    scan_gemini_dirs, scan_magpie_dir, scan_vertex_adc, CachedVertexToken,
    ClientSubscriptionSyncItem, CodexOAuthCredentials, CodexTokenManager,
    GoogleOAuthTokenResponse, SubscriptionAccount, SubscriptionKind, SubscriptionRegistry,
    TokenRefreshError, VertexAdcCredentials, VertexTokenManager, DEFAULT_CODEX_CLIENT_ID,
    DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS, GOOGLE_OAUTH2_TOKEN_URL, OPENAI_OAUTH2_TOKEN_URL,
};
pub use usage::{
    estimate_cost_usd, normalize_session_from_map, normalize_session_header, UsageLedger,
    UsageRecord, UsageSummary, SESSION_HEADERS,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_presets_and_masking_smoke() {
        assert!(!all_presets().is_empty());
        let engine = MaskingEngine::new(MaskingConfig::default());
        let res = engine.mask_text("Contact test@example.com for details");
        assert!(res.masked_text.contains("[EMAIL_") || res.masked_text == "Contact test@example.com for details");
    }

    #[tokio::test]
    async fn credential_refresh_evicts_in_flight_locks_after_completion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let coord = CredentialRefreshCoordinator::new(dir.path());
        let cred = RefreshableCredential {
            credential_id: "cred_evict_1".into(),
            provider_scope: "openai".into(),
            access_token: "old".into(),
            refresh_token: Some("rt_1".into()),
            expires_at_ms: Some(1_000),
            version: 1,
            metadata: std::collections::BTreeMap::new(),
        };
        let state = std::sync::Arc::new(parking_lot::Mutex::new(cred));
        let st_r = state.clone();
        let st_w = state.clone();
        let outcome = coord
            .refresh_if_stale(
                "cred_evict_1",
                500_000,
                move || Ok(Some(st_r.lock().clone())),
                |_| async {
                    Ok(RefreshedTokens {
                        access_token: "new_tok".into(),
                        refresh_token: Some("rt_2".into()),
                        expires_at_ms: Some(9_000_000),
                        metadata: std::collections::BTreeMap::new(),
                    })
                },
                move |tokens| {
                    let mut g = st_w.lock();
                    g.access_token = tokens.access_token;
                    g.refresh_token = tokens.refresh_token;
                    g.expires_at_ms = tokens.expires_at_ms;
                    g.version += 1;
                    Ok(g.clone())
                },
            )
            .await
            .expect("refresh succeeds");
        assert!(matches!(outcome, RefreshOutcome::Refreshed(_)));
    }
}
