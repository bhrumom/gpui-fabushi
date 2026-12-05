//! OpenCode v2–compatible link-subscription & OAuth engine (`OC-F14`..`OC-F18`):
//! - `flows`: 5-method integration/form registry, PKCE S256 & state, paste-redirect
//!   fallback validation, cancelable loopback HTTP callback server, attempt lifecycle
//!   manager (10m TTL, 30s scrubber, 1m terminal retention, command-auth subprocess),
//!   and OpenCode `auth export/import` + legacy `auth.json` parser.
//! - `dpop`: RFC 9449 ES256 P-256 DPoP keypair, RFC 7638 JWK thumbprint, proof
//!   creation/verification, and bounded 2x nonce + HTTP Date clock-skew retry.
//! - `drivers` & `drivers_extended`: Built-in catalog & drivers for Fabushi Cloud,
//!   OpenCode Console/Go, ChatGPT Token Sharing (RS256 JWKS), OpenAI Codex Legacy
//!   (1455/1457 + headless device flow), GitHub Copilot, Google AI Ultra Plan,
//!   Anthropic Claude & Claude Agent multi-`configDir` rotator, xAI SuperGrok,
//!   GitLab Duo, OpenRouter, Poe, DigitalOcean, Snowflake Cortex, Azure/Bedrock/Vertex
//!   external chains, Ollama/LM Studio/vLLM local discovery, and 5s best-effort revoke.
//! - `wellknown`: `/.well-known/opencode` (and `/.well-known/fabushi` fallback)
//!   manifest discovery, `{env:VAR}` substitution, `remote_config` resolution, and
//!   `0600` offline caching.
//! - `credential_refresh`: In-process single-flight + cross-process `fs2` exclusive
//!   flock (`0600`) coordinator, double-checked stale read, `changed_meanwhile` guard,
//!   60s rotating-refresh retention cache, and E2EE `user_vault` (`ai_oauth`) helpers.

pub mod credential_refresh;
pub mod dpop;
pub mod drivers;
pub mod drivers_extended;
pub mod flows;
pub mod wellknown;

pub use credential_refresh::{
    open_ai_oauth_vault_envelope, seal_ai_oauth_vault_envelope, validate_ai_oauth_item_key,
    AiOauthVaultEnvelope, CredentialRefreshCoordinator, RefreshError, RefreshOutcome,
    RefreshableCredential, RefreshedTokens, RotatingRefreshCache, VaultCryptoError,
    REFRESH_EXPIRY_LEAD_MS, REFRESH_LOCK_TIMEOUT_MS, ROTATING_RETENTION_MS,
    USER_VAULT_CATEGORY_AI_OAUTH, USER_VAULT_ITEM_HKDF_SALT,
};
pub use dpop::{
    compute_ath, execute_dpop_request_with_retry, extract_dpop_error_code, normalize_htu,
    parse_http_date_secs, verify_proof, DpopError, DpopHttpResponse, DpopKeyPair, DpopPublicJwk,
    DpopRetryResult, VerifiedDpopProof, DPOP_ALG, DPOP_HEADER_NAME, DPOP_MAX_RETRIES,
    DPOP_NONCE_HEADER_NAME, DPOP_TYP,
};
pub use drivers::{
    build_anthropic_oauth_authorize_url, build_chatgpt_authorize_url,
    build_google_ai_plan_authorize_url, builtin_integrations, canonical_integration_id,
    chatgpt_request_headers, codex_device_poll_delay_ms, codex_request_headers,
    copilot_auto_router_url, copilot_env_token, copilot_request_headers, driver_for_integration,
    enforce_google_refresh_token_presence, get_builtin_integration,
    google_ai_plan_401_retry_once, is_chatgpt_non_retryable_sharing_error,
    poll_codex_device_token_once, poll_device_token_once, rewrite_google_ai_plan_url,
    start_codex_browser_loopback, start_codex_browser_loopback_with_ports,
    start_codex_device_code, start_device_authorization, verify_copilot_entitlement,
    verify_google_dpop_refresh_at_signin, verify_rs256_jwt_with_jwks, ChatGptExpiredClientTracker,
    ChatGptSignInPlan, ClaudeConfigDirRotator, CodexDeviceCodeResponse, CopilotEntitlement,
    DeviceAuthRequest, DeviceCodeResponse, DeviceTokenPollOutcome, DeviceTokenResponse,
    DriverError, GoogleAiPlanReconsentStore, JwkRsaKey, JwksDocument, ProviderDriverDescriptor,
    VerifiedIdTokenClaims, ANONYMOUS_PUBLIC_API_KEY, ANTHROPIC_OAUTH_AUTHORIZE_URL,
    ANTHROPIC_OAUTH_TOKEN_URL, CHATGPT_AUTHORIZE_URL, CHATGPT_DYNAMIC_CLIENT_ID, CHATGPT_JWKS_URL,
    CHATGPT_RESOURCE_URL, CHATGPT_REVOKE_URL, CHATGPT_TOKEN_SHARING_SCOPE, CHATGPT_TOKEN_URL,
    CODEX_BIND_MAX_RETRIES, CODEX_DEVICE_POLL_SAFETY_MARGIN_MS, CODEX_DEVICE_TOKEN_URL,
    CODEX_DEVICE_USERCODE_URL, CODEX_DEVICE_VERIFY_URL, CODEX_FALLBACK_PORT, CODEX_PRIMARY_PORT,
    FABUSHI_CLI_CLIENT_ID, GITHUB_API_BASE_URL, GITHUB_COPILOT_CLIENT_ID, GITHUB_DEVICE_CODE_URL,
    GITHUB_ACCESS_TOKEN_URL, GOOGLE_AI_PLAN_SCOPE, GOOGLE_OAUTH_AUTHORIZE_URL,
    GOOGLE_OAUTH_REVOKE_URL, GOOGLE_OAUTH_TOKEN_URL, OPENCODE_CLI_CLIENT_ID,
    OPENCODE_CONSOLE_DEFAULT_URL,
};
pub use drivers_extended::{
    build_digitalocean_authorize_url, build_gitlab_authorize_url, build_openrouter_authorize_url,
    build_poe_authorize_url, build_snowflake_authorize_url, cloud_and_local_builtin_integrations,
    default_revoke_endpoint_for_integration, digitalocean_fragment_bootstrap_html,
    discover_local_runtimes, extended_builtin_integrations, gitlab_revoke_url,
    resolve_xai_expiry_ms, revoke_provider_credential, snowflake_basic_auth_header,
    verify_poe_issuer, DiscoveredLocalRuntime, LocalRuntimeOverrides, RevokeReport, RevokeRequest,
    DIGITALOCEAN_AUTHORIZE_URL, DIGITALOCEAN_LOOPBACK_PORT, DIGITALOCEAN_REVOKE_URL,
    GITLAB_CALLBACK_PATH, GITLAB_DEFAULT_INSTANCE_URL, GITLAB_LOOPBACK_PORT,
    LMSTUDIO_DEFAULT_BASE_URL, OLLAMA_DEFAULT_BASE_URL, OPENROUTER_AUTH_URL, POE_AUTHORIZE_URL,
    POE_EXPECTED_ISSUER, REVOKE_TIMEOUT_SECS, VLLM_DEFAULT_BASE_URL, XAI_DEVICE_CODE_URL,
    XAI_DEVICE_SCOPE, XAI_REVOKE_URL, XAI_TOKEN_URL,
};
pub use flows::{
    generate_oauth_state, parse_legacy_opencode_auth_json, start_loopback_listener,
    validate_form_answers, AttemptError, AttemptState, AttemptStatus, AttemptTime, CommandAttempt,
    CompleteAttemptResult, ConnectMethod, ConnectMethodKind, ConnectionKind, CredentialValue,
    CredentialsExportPayload, ExportedCredentialRecord, FormField, FormFieldType, FormOption,
    FormPredicate, FormValidationError, IntegrationConnection, IntegrationInfo,
    LegacyImportedCredential, LoopbackBindOptions, LoopbackCallbackPayload, LoopbackServerHandle,
    OAuthAttempt, OAuthAttemptContextSnapshot, OAuthAttemptManager, OAuthAttemptRegistration,
    OAuthFlowError, OAuthMode, OAuthRedirect, PasteValidationError, PastedRedirectOutcome,
    PkceChallenge, DEFAULT_ATTEMPT_TTL_MS, SCRUB_INTERVAL_MS, TERMINAL_RETENTION_MS,
};
pub use wellknown::{
    normalize_wellknown_origin, substitute_env_placeholders, substitute_env_placeholders_str,
    WellKnownAuth, WellKnownEntry, WellKnownError, WellKnownManifest, WellKnownRegistry,
    WellKnownRemoteConfig, WELLKNOWN_FABUSHI_PATH, WELLKNOWN_FETCH_TIMEOUT_SECS,
    WELLKNOWN_OPENCODE_PATH,
};
