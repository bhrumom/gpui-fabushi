//! Built-in OpenCode link-subscription provider catalog and native OAuth/device/DPoP
//! drivers covering Fabushi Cloud, OpenCode Console/Go, ChatGPT Token Sharing, OpenAI
//! Codex Legacy, GitHub Copilot, Google AI Ultra Plan, Anthropic Claude & Claude Agent,
//! plus extended, cloud external, and local runtime integrations.

use crate::oauth::dpop::{
    execute_dpop_request_with_retry, extract_dpop_error_code, DpopError, DpopHttpResponse,
    DpopKeyPair, DpopRetryResult, DPOP_HEADER_NAME, DPOP_NONCE_HEADER_NAME,
};
use crate::oauth::drivers_extended::{
    cloud_and_local_builtin_integrations, default_revoke_endpoint_for_integration,
    extended_builtin_integrations, GITLAB_DEFAULT_INSTANCE_URL, OPENROUTER_AUTH_URL,
    POE_AUTHORIZE_URL, XAI_DEVICE_CODE_URL, XAI_TOKEN_URL,
};
use crate::oauth::flows::{
    start_loopback_listener, ConnectMethod, ConnectMethodKind, FormField, FormFieldType,
    FormOption, FormPredicate, IntegrationInfo, LoopbackBindOptions, LoopbackServerHandle,
    OAuthMode, PkceChallenge,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use parking_lot::RwLock;
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub const ANONYMOUS_PUBLIC_API_KEY: &str = "public";
pub const OPENCODE_CLI_CLIENT_ID: &str = "opencode-cli";
pub const OPENCODE_CONSOLE_DEFAULT_URL: &str = "https://opencode.ai/console";
pub const FABUSHI_CLI_CLIENT_ID: &str = "fabushi-cli";

pub const CHATGPT_DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
pub const CHATGPT_TOKEN_SHARING_SCOPE: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const CHATGPT_RESOURCE_URL: &str = "https://api.openai.com/v1";
pub const CHATGPT_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
pub const CHATGPT_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const CHATGPT_REVOKE_URL: &str = "https://auth.openai.com/oauth/revoke";
pub const CHATGPT_JWKS_URL: &str = "https://auth.openai.com/.well-known/jwks.json";

pub const CODEX_PRIMARY_PORT: u16 = 1455;
pub const CODEX_FALLBACK_PORT: u16 = 1457;
pub const CODEX_BIND_MAX_RETRIES: usize = 10;
pub const CODEX_DEVICE_POLL_SAFETY_MARGIN_MS: u64 = 3_000;
pub const CODEX_DEVICE_USERCODE_URL: &str =
    "https://auth.openai.com/api/accounts/deviceauth/usercode";
pub const CODEX_DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
pub const CODEX_DEVICE_VERIFY_URL: &str = "https://auth.openai.com/codex/device";

pub const GITHUB_COPILOT_CLIENT_ID: &str = "Ov23li8tweQw6odWQebz";
pub const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
pub const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const GITHUB_API_BASE_URL: &str = "https://api.github.com";

pub const GOOGLE_AI_PLAN_SCOPE: &str =
    "https://www.googleapis.com/auth/generative-language.peruserquota";
pub const GOOGLE_OAUTH_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_OAUTH_REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";

pub const ANTHROPIC_OAUTH_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
pub const ANTHROPIC_OAUTH_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("invalid URL or request parameters: {0}")]
    InvalidInput(String),
    #[error("HTTP transport error: {0}")]
    Transport(String),
    #[error("upstream OAuth error ({status}): {detail}")]
    Upstream { status: u16, detail: String },
    #[error("ID token RS256 verification failed: {0}")]
    IdTokenInvalid(String),
    #[error("ChatGPT reconnect client_id mismatch: expected '{expected}', got '{actual}'")]
    ReconnectClientMismatch { expected: String, actual: String },
    #[error("GitHub Copilot chat is not enabled for this account (can_signup_for_limited={can_signup_for_limited}): {message}")]
    CopilotNotEntitled {
        can_signup_for_limited: bool,
        message: String,
    },
    #[error("Google OAuth did not return a refresh_token; re-consent is required on next login")]
    GoogleReconsentRequired,
    #[error("DPoP error: {0}")]
    Dpop(#[from] DpopError),
    #[error("loopback listener error: {0}")]
    Loopback(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDriverDescriptor {
    pub id: String,
    pub aliases: Vec<String>,
    pub default_authorize_url: Option<String>,
    pub default_token_url: Option<String>,
    pub default_device_code_url: Option<String>,
    pub default_revoke_url: Option<String>,
    pub default_client_id: Option<String>,
    pub uses_dpop: bool,
    pub supports_paste_fallback: bool,
    pub rotating_refresh_retention: bool,
}

/// Returns the complete built-in OpenCode v2 integration catalog covering every
/// link-subscription, API key, external cloud chain, and local runtime provider.
pub fn builtin_integrations() -> Vec<IntegrationInfo> {
    let mut list = vec![
        IntegrationInfo {
            id: "fabushi".to_string(),
            name: "Fabushi Cloud".to_string(),
            description: Some("Hosted Fabushi Go plans, prepaid credits, scoped fb_sk_* keys, and free tier".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "device".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in to Fabushi Cloud (Device Code)".to_string(),
                    description: Some("RFC 8628 device flow with organization workspace scope".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![FormField {
                        id: "server".to_string(),
                        label: "Server URL".to_string(),
                        description: None,
                        field_type: FormFieldType::Text,
                        required: false,
                        hidden: true,
                        default_value: Some(json!("https://connect.ombhrum.com")),
                        placeholder: None,
                        options: vec![],
                        when: None,
                    }],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "Fabushi API Key (fb_sk_*)".to_string(),
                    description: Some("Personal or service account API key (or 'public' for anonymous free tier)".to_string()),
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "env".to_string(),
                    kind: ConnectMethodKind::Env,
                    label: "FABUSHI_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["FABUSHI_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "opencode".to_string(),
            name: "OpenCode Console / Go".to_string(),
            description: Some("OpenCode Console workspace, Go subscription, oc_sk_* service key, or anonymous free tier".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "device".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in to OpenCode Console".to_string(),
                    description: Some("RFC 8628 device flow (client_id: opencode-cli, supports_org_scope: true)".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![FormField {
                        id: "server".to_string(),
                        label: "Console Server".to_string(),
                        description: None,
                        field_type: FormFieldType::Text,
                        required: false,
                        hidden: true,
                        default_value: Some(json!(OPENCODE_CONSOLE_DEFAULT_URL)),
                        placeholder: None,
                        options: vec![],
                        when: None,
                    }],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "OpenCode API Key (oc_sk_*)".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "env".to_string(),
                    kind: ConnectMethodKind::Env,
                    label: "OPENCODE_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["OPENCODE_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "opencode-go".to_string(),
            name: "OpenCode Go".to_string(),
            description: Some("Curated OpenCode Go flat-rate coding models".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "device".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in to OpenCode Go".to_string(),
                    description: Some("RFC 8628 device flow for OpenCode Go".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "OpenCode Go API Key".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "chatgpt".to_string(),
            name: "Sign in with ChatGPT".to_string(),
            description: Some("ChatGPT Plus/Pro/Business dynamic OAuth PKCE token sharing".to_string()),
            popular: true,
            methods: vec![ConnectMethod {
                id: "chatgpt-token-sharing".to_string(),
                kind: ConnectMethodKind::OAuth,
                label: "Sign in with ChatGPT".to_string(),
                description: Some("Dynamic PKCE S256 on ephemeral 127.0.0.1:0/auth/callback with paste fallback".to_string()),
                mode: Some(OAuthMode::Auto),
                paste: true,
                fields: vec![],
                env_vars: vec![],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "openai".to_string(),
            name: "OpenAI / Codex".to_string(),
            description: Some("Codex browser PKCE (1455/1457), Codex headless device code, or OpenAI API key".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "chatgpt-browser".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "ChatGPT / Codex Browser (Legacy)".to_string(),
                    description: Some("PKCE S256 loopback on localhost:1455 (fallback 1457) + paste fallback".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "chatgpt-token-sharing".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with ChatGPT".to_string(),
                    description: Some("Dynamic PKCE S256 on ephemeral 127.0.0.1:0/auth/callback with paste fallback".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "chatgpt-headless".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Codex Device Code (Headless)".to_string(),
                    description: Some("Headless device flow via /api/accounts/deviceauth/usercode".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "OpenAI API Key".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "env".to_string(),
                    kind: ConnectMethodKind::Env,
                    label: "OPENAI_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["OPENAI_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "github-copilot".to_string(),
            name: "GitHub Copilot".to_string(),
            description: Some("GitHub Copilot RFC 8628 device flow for github.com or GitHub Enterprise".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "device".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with GitHub Copilot".to_string(),
                    description: Some("RFC 8628 device authorization with entitlement check".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![
                        FormField {
                            id: "deploymentType".to_string(),
                            label: "Deployment".to_string(),
                            description: Some("Choose github.com or GitHub Enterprise".to_string()),
                            field_type: FormFieldType::Select,
                            required: true,
                            hidden: false,
                            default_value: Some(json!("github.com")),
                            placeholder: None,
                            options: vec![
                                FormOption {
                                    value: "github.com".to_string(),
                                    label: "GitHub.com".to_string(),
                                },
                                FormOption {
                                    value: "enterprise".to_string(),
                                    label: "GitHub Enterprise".to_string(),
                                },
                            ],
                            when: None,
                        },
                        FormField {
                            id: "enterpriseUrl".to_string(),
                            label: "Enterprise Host URL".to_string(),
                            description: Some("Base URL of your GitHub Enterprise Server".to_string()),
                            field_type: FormFieldType::Text,
                            required: true,
                            hidden: false,
                            default_value: None,
                            placeholder: Some("https://github.company.com".to_string()),
                            options: vec![],
                            when: Some(FormPredicate::Equals {
                                field: "deploymentType".to_string(),
                                value: json!("enterprise"),
                            }),
                        },
                    ],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "env".to_string(),
                    kind: ConnectMethodKind::Env,
                    label: "COPILOT_GITHUB_TOKEN".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["COPILOT_GITHUB_TOKEN".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "google-ai-plan".to_string(),
            name: "Google AI Ultra Plan".to_string(),
            description: Some("Google AI Ultra subscription via PKCE S256 + RFC 9449 ES256 DPoP".to_string()),
            popular: true,
            methods: vec![ConnectMethod {
                id: "google".to_string(),
                kind: ConnectMethodKind::OAuth,
                label: "Sign in with Google AI Ultra".to_string(),
                description: Some("PKCE S256 + RFC 9449 DPoP on ephemeral 127.0.0.1:0/oauth2callback".to_string()),
                mode: Some(OAuthMode::Auto),
                paste: true,
                fields: vec![],
                env_vars: vec![],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "anthropic".to_string(),
            name: "Anthropic Claude".to_string(),
            description: Some("Native Claude OAuth PKCE or Anthropic API key".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "claude-oauth".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with Claude (OAuth PKCE)".to_string(),
                    description: Some("Browser PKCE S256 with paste-code / redirect fallback".to_string()),
                    mode: Some(OAuthMode::Code),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "Anthropic API Key".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "env".to_string(),
                    kind: ConnectMethodKind::Env,
                    label: "ANTHROPIC_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["ANTHROPIC_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "claude-agent".to_string(),
            name: "Claude Agent (Claude Pro/Max)".to_string(),
            description: Some("External claude CLI session with multi-configDir rate-limit rotation".to_string()),
            popular: true,
            methods: vec![ConnectMethod {
                id: "claude-login".to_string(),
                kind: ConnectMethodKind::External,
                label: "Claude CLI Subscription".to_string(),
                description: Some("Delegates to local `claude auth login` without reading tokens".to_string()),
                mode: None,
                paste: false,
                fields: vec![FormField {
                    id: "configDir".to_string(),
                    label: "Claude Config Directory".to_string(),
                    description: Some("Optional directory or comma-separated list (e.g. ~/.claude,~/.claude-1)".to_string()),
                    field_type: FormFieldType::Text,
                    required: false,
                    hidden: false,
                    default_value: Some(json!("~/.claude")),
                    placeholder: Some("~/.claude".to_string()),
                    options: vec![],
                    when: None,
                }],
                env_vars: vec![],
                command: vec![],
            }],
            connections: vec![],
        },
    ];
    list.extend(extended_builtin_integrations());
    list.extend(cloud_and_local_builtin_integrations());
    list
}

pub fn canonical_integration_id(id: &str) -> &str {
    match id.trim() {
        "openai-chatgpt" => "chatgpt",
        "opencode-console" => "opencode",
        other => other,
    }
}

pub fn get_builtin_integration(id: &str) -> Option<IntegrationInfo> {
    let target = canonical_integration_id(id);
    builtin_integrations()
        .into_iter()
        .find(|info| info.id.eq_ignore_ascii_case(target))
}

pub fn driver_for_integration(id: &str) -> Option<ProviderDriverDescriptor> {
    let key = canonical_integration_id(id).to_ascii_lowercase();
    let desc = match key.as_str() {
        "fabushi" => ProviderDriverDescriptor {
            id: "fabushi".to_string(),
            aliases: vec!["fabushi-cloud".to_string()],
            default_authorize_url: None,
            default_token_url: Some("https://connect.ombhrum.com/auth/device/token".to_string()),
            default_device_code_url: Some("https://connect.ombhrum.com/auth/device/code".to_string()),
            default_revoke_url: None,
            default_client_id: Some(FABUSHI_CLI_CLIENT_ID.to_string()),
            uses_dpop: false,
            supports_paste_fallback: false,
            rotating_refresh_retention: true,
        },
        "opencode" | "opencode-go" => ProviderDriverDescriptor {
            id: key.clone(),
            aliases: vec!["opencode-console".to_string()],
            default_authorize_url: None,
            default_token_url: Some(format!("{OPENCODE_CONSOLE_DEFAULT_URL}/auth/device/token")),
            default_device_code_url: Some(format!("{OPENCODE_CONSOLE_DEFAULT_URL}/auth/device/code")),
            default_revoke_url: None,
            default_client_id: Some(OPENCODE_CLI_CLIENT_ID.to_string()),
            uses_dpop: false,
            supports_paste_fallback: false,
            rotating_refresh_retention: true,
        },
        "chatgpt" => ProviderDriverDescriptor {
            id: "chatgpt".to_string(),
            aliases: vec!["openai-chatgpt".to_string()],
            default_authorize_url: Some(CHATGPT_AUTHORIZE_URL.to_string()),
            default_token_url: Some(CHATGPT_TOKEN_URL.to_string()),
            default_device_code_url: None,
            default_revoke_url: Some(CHATGPT_REVOKE_URL.to_string()),
            default_client_id: Some(CHATGPT_DYNAMIC_CLIENT_ID.to_string()),
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: true,
        },
        "openai" => ProviderDriverDescriptor {
            id: "openai".to_string(),
            aliases: vec!["codex".to_string()],
            default_authorize_url: Some(CHATGPT_AUTHORIZE_URL.to_string()),
            default_token_url: Some(CHATGPT_TOKEN_URL.to_string()),
            default_device_code_url: Some(CODEX_DEVICE_USERCODE_URL.to_string()),
            default_revoke_url: Some(CHATGPT_REVOKE_URL.to_string()),
            default_client_id: Some(crate::subscriptions::DEFAULT_CODEX_CLIENT_ID.to_string()),
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: true,
        },
        "github-copilot" => ProviderDriverDescriptor {
            id: "github-copilot".to_string(),
            aliases: vec![],
            default_authorize_url: None,
            default_token_url: Some(GITHUB_ACCESS_TOKEN_URL.to_string()),
            default_device_code_url: Some(GITHUB_DEVICE_CODE_URL.to_string()),
            default_revoke_url: None,
            default_client_id: Some(GITHUB_COPILOT_CLIENT_ID.to_string()),
            uses_dpop: false,
            supports_paste_fallback: false,
            rotating_refresh_retention: false,
        },
        "google-ai-plan" => ProviderDriverDescriptor {
            id: "google-ai-plan".to_string(),
            aliases: vec![],
            default_authorize_url: Some(GOOGLE_OAUTH_AUTHORIZE_URL.to_string()),
            default_token_url: Some(GOOGLE_OAUTH_TOKEN_URL.to_string()),
            default_device_code_url: None,
            default_revoke_url: Some(GOOGLE_OAUTH_REVOKE_URL.to_string()),
            default_client_id: None,
            uses_dpop: true,
            supports_paste_fallback: true,
            rotating_refresh_retention: false,
        },
        "anthropic" => ProviderDriverDescriptor {
            id: "anthropic".to_string(),
            aliases: vec![],
            default_authorize_url: Some(ANTHROPIC_OAUTH_AUTHORIZE_URL.to_string()),
            default_token_url: Some(ANTHROPIC_OAUTH_TOKEN_URL.to_string()),
            default_device_code_url: None,
            default_revoke_url: None,
            default_client_id: None,
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: false,
        },
        "xai" => ProviderDriverDescriptor {
            id: "xai".to_string(),
            aliases: vec!["supergrok".to_string()],
            default_authorize_url: None,
            default_token_url: Some(XAI_TOKEN_URL.to_string()),
            default_device_code_url: Some(XAI_DEVICE_CODE_URL.to_string()),
            default_revoke_url: default_revoke_endpoint_for_integration("xai", None),
            default_client_id: None,
            uses_dpop: false,
            supports_paste_fallback: false,
            rotating_refresh_retention: false,
        },
        "gitlab" => ProviderDriverDescriptor {
            id: "gitlab".to_string(),
            aliases: vec!["gitlab-duo".to_string()],
            default_authorize_url: Some(format!("{GITLAB_DEFAULT_INSTANCE_URL}/oauth/authorize")),
            default_token_url: Some(format!("{GITLAB_DEFAULT_INSTANCE_URL}/oauth/token")),
            default_device_code_url: None,
            default_revoke_url: default_revoke_endpoint_for_integration("gitlab", None),
            default_client_id: None,
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: true,
        },
        "openrouter" => ProviderDriverDescriptor {
            id: "openrouter".to_string(),
            aliases: vec![],
            default_authorize_url: Some(OPENROUTER_AUTH_URL.to_string()),
            default_token_url: Some("https://openrouter.ai/api/v1/auth/keys".to_string()),
            default_device_code_url: None,
            default_revoke_url: None,
            default_client_id: None,
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: false,
        },
        "poe" => ProviderDriverDescriptor {
            id: "poe".to_string(),
            aliases: vec![],
            default_authorize_url: Some(POE_AUTHORIZE_URL.to_string()),
            default_token_url: Some("https://poe.com/oauth/token".to_string()),
            default_device_code_url: None,
            default_revoke_url: None,
            default_client_id: None,
            uses_dpop: false,
            supports_paste_fallback: true,
            rotating_refresh_retention: false,
        },
        other => {
            get_builtin_integration(other)?;
            ProviderDriverDescriptor {
                id: other.to_string(),
                aliases: vec![],
                default_authorize_url: None,
                default_token_url: None,
                default_device_code_url: None,
                default_revoke_url: default_revoke_endpoint_for_integration(other, None),
                default_client_id: None,
                uses_dpop: false,
                supports_paste_fallback: false,
                rotating_refresh_retention: false,
            }
        }
    };
    Some(desc)
}

// --- RFC 8628 Device Authorization Flow (Fabushi Cloud, OpenCode Console/Go, Copilot, xAI) ---

#[derive(Debug, Clone)]
pub struct DeviceAuthRequest {
    pub device_code_url: String,
    pub client_id: String,
    pub scope: Option<String>,
    pub supports_org_scope: bool,
    pub extra_params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    #[serde(default = "default_device_expires_in")]
    pub expires_in: u64,
    #[serde(default = "default_device_interval")]
    pub interval: u64,
}

fn default_device_expires_in() -> u64 {
    600
}
fn default_device_interval() -> u64 {
    5
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceTokenResponse {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_name: Option<String>,
}

impl std::fmt::Debug for DeviceTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[REDACTED]"))
            .field("expires_in", &self.expires_in)
            .field("org_id", &self.org_id)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTokenPollOutcome {
    Pending,
    SlowDown { extra_secs: u64 },
    Authorized(DeviceTokenResponse),
    AccessDenied,
    ExpiredToken,
    SsoRequired { sso_url: Option<String> },
    SignedOut(String),
}

pub async fn start_device_authorization(
    client: &reqwest::Client,
    req: &DeviceAuthRequest,
) -> Result<DeviceCodeResponse, DriverError> {
    let mut form: BTreeMap<String, String> = BTreeMap::new();
    form.insert("client_id".to_string(), req.client_id.clone());
    if let Some(ref scope) = req.scope {
        form.insert("scope".to_string(), scope.clone());
    }
    if req.supports_org_scope {
        form.insert("supports_org_scope".to_string(), "true".to_string());
    }
    for (k, v) in &req.extra_params {
        form.insert(k.clone(), v.clone());
    }

    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(&req.device_code_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("device authorization request timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(DriverError::Upstream {
            status: status.as_u16(),
            detail: crate::subscriptions::redact_oauth_error_body(&body),
        });
    }
    serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid device code JSON: {e}")))
}

pub async fn poll_device_token_once(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    device_code: &str,
) -> Result<DeviceTokenPollOutcome, DriverError> {
    let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", client_id),
        ("device_code", device_code),
    ];
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("device token poll timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);

    if status == 403 {
        let code = val.get("error").and_then(Value::as_str).unwrap_or("");
        if code.eq_ignore_ascii_case("sso_required") || code.eq_ignore_ascii_case("SsoRequired") {
            let sso_url = val
                .get("sso_url")
                .or_else(|| val.get("url"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            return Ok(DeviceTokenPollOutcome::SsoRequired { sso_url });
        }
    }

    if let Some(err) = val.get("error").and_then(Value::as_str) {
        return match err {
            "authorization_pending" => Ok(DeviceTokenPollOutcome::Pending),
            "slow_down" => Ok(DeviceTokenPollOutcome::SlowDown { extra_secs: 5 }),
            "access_denied" => Ok(DeviceTokenPollOutcome::AccessDenied),
            "expired_token" => Ok(DeviceTokenPollOutcome::ExpiredToken),
            "invalid_grant" => Ok(DeviceTokenPollOutcome::SignedOut(
                "Reconnect workspace to continue".to_string(),
            )),
            other => Err(DriverError::Upstream {
                status,
                detail: other.to_string(),
            }),
        };
    }

    if status == 401 {
        return Ok(DeviceTokenPollOutcome::SignedOut(
            "Reconnect workspace to continue".to_string(),
        ));
    }

    if !(200..300).contains(&status) {
        return Err(DriverError::Upstream {
            status,
            detail: crate::subscriptions::redact_oauth_error_body(&body),
        });
    }

    let token: DeviceTokenResponse = serde_json::from_value(val)
        .map_err(|e| DriverError::InvalidInput(format!("invalid device token JSON: {e}")))?;
    Ok(DeviceTokenPollOutcome::Authorized(token))
}

// --- Sign in with ChatGPT (Dynamic OAuth PKCE Token Sharing + RS256 JWKS Verify) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkRsaKey {
    pub kty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub key_use: Option<String>,
    pub n: String,
    pub e: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocument {
    pub keys: Vec<JwkRsaKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedIdTokenClaims {
    pub sub: Option<String>,
    pub email: Option<String>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub exp: i64,
    pub account_id: Option<String>,
    pub raw_claims: Value,
}

/// Verifies an RS256 JWT ID token cryptographically against a JWKS document using
/// `ring::signature::RsaPublicKeyComponents` (`RSA_PKCS1_2048_8192_SHA256`), matching
/// `kid` and validating `alg`, `exp`, optional `iss`, and optional `aud`.
pub fn verify_rs256_jwt_with_jwks(
    id_token: &str,
    jwks: &JwksDocument,
    now_secs: i64,
    expected_issuer: Option<&str>,
    expected_audience: Option<&str>,
) -> Result<VerifiedIdTokenClaims, DriverError> {
    let mut parts = id_token.trim().split('.');
    let hdr_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing header".to_string()))?;
    let pay_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing payload".to_string()))?;
    let sig_b64 = parts
        .next()
        .ok_or_else(|| DriverError::IdTokenInvalid("missing signature".to_string()))?;
    if parts.next().is_some() {
        return Err(DriverError::IdTokenInvalid(
            "expected exactly 3 JWT segments".to_string(),
        ));
    }

    let hdr_bytes = URL_SAFE_NO_PAD
        .decode(hdr_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("header base64url: {e}")))?;
    let hdr: Value = serde_json::from_slice(&hdr_bytes)
        .map_err(|e| DriverError::IdTokenInvalid(format!("header JSON: {e}")))?;
    let alg = hdr.get("alg").and_then(Value::as_str).unwrap_or_default();
    if alg != "RS256" {
        return Err(DriverError::IdTokenInvalid(format!(
            "unsupported JWT alg '{alg}' (expected RS256)"
        )));
    }
    let kid = hdr.get("kid").and_then(Value::as_str);

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("signature base64url: {e}")))?;
    let signing_input = format!("{hdr_b64}.{pay_b64}");

    let candidates: Vec<&JwkRsaKey> = jwks
        .keys
        .iter()
        .filter(|k| k.kty == "RSA")
        .filter(|k| match kid {
            Some(want) => k.kid.as_deref() == Some(want),
            None => true,
        })
        .collect();
    if candidates.is_empty() {
        return Err(DriverError::IdTokenInvalid(format!(
            "no matching RSA JWK found for kid {:?}",
            kid
        )));
    }

    let mut verified = false;
    for key in candidates {
        let Ok(n_bytes) = URL_SAFE_NO_PAD.decode(key.n.as_bytes()) else {
            continue;
        };
        let Ok(e_bytes) = URL_SAFE_NO_PAD.decode(key.e.as_bytes()) else {
            continue;
        };
        let pub_key = RsaPublicKeyComponents {
            n: n_bytes,
            e: e_bytes,
        };
        if pub_key
            .verify(
                &RSA_PKCS1_2048_8192_SHA256,
                signing_input.as_bytes(),
                &sig_bytes,
            )
            .is_ok()
        {
            verified = true;
            break;
        }
    }
    if !verified {
        return Err(DriverError::IdTokenInvalid(
            "RS256 signature verification failed".to_string(),
        ));
    }

    let pay_bytes = URL_SAFE_NO_PAD
        .decode(pay_b64.as_bytes())
        .map_err(|e| DriverError::IdTokenInvalid(format!("payload base64url: {e}")))?;
    let claims: Value = serde_json::from_slice(&pay_bytes)
        .map_err(|e| DriverError::IdTokenInvalid(format!("payload JSON: {e}")))?;

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| DriverError::IdTokenInvalid("missing exp claim".to_string()))?;
    if now_secs > exp + 60 {
        return Err(DriverError::IdTokenInvalid(format!(
            "ID token expired (exp={exp}, now={now_secs})"
        )));
    }

    let issuer = claims
        .get("iss")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    if let Some(want_iss) = expected_issuer
        && issuer.as_deref() != Some(want_iss)
    {
        return Err(DriverError::IdTokenInvalid(format!(
            "issuer mismatch: expected '{want_iss}', got {:?}",
            issuer
        )));
    }

    let audience = claims
        .get("aud")
        .and_then(|a| {
            a.as_str().map(ToOwned::to_owned).or_else(|| {
                a.as_array()
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
        });
    if let Some(want_aud) = expected_audience {
        let aud_ok = match claims.get("aud") {
            Some(Value::String(s)) => s == want_aud,
            Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(want_aud)),
            _ => false,
        };
        if !aud_ok {
            return Err(DriverError::IdTokenInvalid(format!(
                "audience mismatch: expected '{want_aud}'"
            )));
        }
    }

    let account_id = claims
        .get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .or_else(|| claims.get("account_id").and_then(Value::as_str))
        .map(ToOwned::to_owned);

    Ok(VerifiedIdTokenClaims {
        sub: claims.get("sub").and_then(Value::as_str).map(ToOwned::to_owned),
        email: claims.get("email").and_then(Value::as_str).map(ToOwned::to_owned),
        issuer,
        audience,
        exp,
        account_id,
        raw_claims: claims,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatGptSignInPlan {
    NewDynamicAccount,
    ReconnectExpired {
        saved_client_id: String,
        login_hint: Option<String>,
    },
}

/// Tracks expired ChatGPT dynamic OAuth `client_id`s (e.g. after `invalid_grant`) so
/// re-signing in distinguishes:
/// - Healthy active connection -> register a fresh `dynamic_agent_client` for multi-account.
/// - Expired active connection -> reuse `saved_client_id` + `login_hint` and verify the
///   callback `client_id` matches.
#[derive(Clone, Default)]
pub struct ChatGptExpiredClientTracker {
    expired_ids: Arc<RwLock<HashSet<String>>>,
}

impl ChatGptExpiredClientTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_expired(&self, client_id: impl Into<String>) {
        let cid = client_id.into().trim().to_string();
        if !cid.is_empty() {
            self.expired_ids.write().insert(cid);
        }
    }

    pub fn clear(&self, client_id: &str) {
        self.expired_ids.write().remove(client_id.trim());
    }

    pub fn is_expired(&self, client_id: &str) -> bool {
        self.expired_ids.read().contains(client_id.trim())
    }

    pub fn resolve_signin_plan(
        &self,
        active_client_id: Option<&str>,
        active_email: Option<&str>,
    ) -> ChatGptSignInPlan {
        if let Some(cid) = active_client_id.map(str::trim).filter(|s| !s.is_empty())
            && self.is_expired(cid)
        {
            return ChatGptSignInPlan::ReconnectExpired {
                saved_client_id: cid.to_string(),
                login_hint: active_email
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            };
        }
        ChatGptSignInPlan::NewDynamicAccount
    }

    pub fn verify_reconnect_callback(
        plan: &ChatGptSignInPlan,
        callback_client_id: Option<&str>,
    ) -> Result<(), DriverError> {
        if let ChatGptSignInPlan::ReconnectExpired { saved_client_id, .. } = plan {
            let actual = callback_client_id.map(str::trim).unwrap_or("");
            if actual != saved_client_id {
                return Err(DriverError::ReconnectClientMismatch {
                    expected: saved_client_id.clone(),
                    actual: actual.to_string(),
                });
            }
        }
        Ok(())
    }
}

pub fn build_chatgpt_authorize_url(
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
    host_uuid: &str,
    plan: &ChatGptSignInPlan,
) -> Result<String, DriverError> {
    let mut url = Url::parse(CHATGPT_AUTHORIZE_URL)
        .map_err(|e| DriverError::InvalidInput(e.to_string()))?;
    let client_id = match plan {
        ChatGptSignInPlan::NewDynamicAccount => CHATGPT_DYNAMIC_CLIENT_ID,
        ChatGptSignInPlan::ReconnectExpired { saved_client_id, .. } => saved_client_id.as_str(),
    };
    let host_urn = if host_uuid.starts_with("urn:uuid:") {
        host_uuid.to_string()
    } else {
        format!("urn:uuid:{host_uuid}")
    };
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", CHATGPT_TOKEN_SHARING_SCOPE)
            .append_pair("resource", CHATGPT_RESOURCE_URL)
            .append_pair("ext_agent_host_id", &host_urn)
            .append_pair("state", state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", pkce.method);
        if let ChatGptSignInPlan::ReconnectExpired {
            login_hint: Some(email),
            ..
        } = plan
        {
            q.append_pair("login_hint", email);
        }
    }
    Ok(url.to_string())
}

pub fn chatgpt_request_headers(
    session_id: &str,
    thread_id: &str,
    request_id: &str,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("session-id".to_string(), session_id.to_string());
    headers.insert("thread-id".to_string(), thread_id.to_string());
    headers.insert("x-client-request-id".to_string(), request_id.to_string());
    headers.insert("Accept-Encoding".to_string(), "zstd".to_string());
    headers
}

pub fn is_chatgpt_non_retryable_sharing_error(code: &str) -> bool {
    let lo = code.trim().to_ascii_lowercase();
    lo == "subscription_sharing_usage_limit_exceeded"
        || lo == "subscription_sharing_workplace_individual_usage_limit_exceeded"
        || lo.starts_with("chatpass_v2_")
}

// --- OpenAI Codex Legacy (Browser PKCE 1455 -> 1457 + Headless Device Flow) ---

pub async fn start_codex_browser_loopback(
    expected_state: String,
) -> Result<LoopbackServerHandle, DriverError> {
    start_codex_browser_loopback_with_ports(
        expected_state,
        CODEX_PRIMARY_PORT,
        CODEX_FALLBACK_PORT,
        CODEX_BIND_MAX_RETRIES,
    )
    .await
}

pub async fn start_codex_browser_loopback_with_ports(
    expected_state: String,
    primary_port: u16,
    fallback_port: u16,
    max_retries: usize,
) -> Result<LoopbackServerHandle, DriverError> {
    start_loopback_listener(
        expected_state,
        LoopbackBindOptions {
            preferred_port: Some(primary_port),
            fallback_port: Some(fallback_port),
            callback_path: "/auth/callback".to_string(),
            cancel_existing_on_busy: true,
            max_retries,
            retry_delay_ms: 200,
            enable_fragment_bootstrap: false,
        },
    )
    .await
    .map_err(|e| DriverError::Loopback(e.to_string()))
}

/// Computes Codex headless device-code poll delay with the mandatory 3-second safety margin.
pub fn codex_device_poll_delay_ms(interval_secs: u64) -> u64 {
    interval_secs
        .max(1)
        .saturating_mul(1_000)
        .saturating_add(CODEX_DEVICE_POLL_SAFETY_MARGIN_MS)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexDeviceCodeResponse {
    pub device_auth_id: String,
    pub user_code: String,
    #[serde(default = "default_device_interval")]
    pub interval: u64,
    #[serde(default = "default_codex_verify_uri")]
    pub verification_uri: String,
}

fn default_codex_verify_uri() -> String {
    CODEX_DEVICE_VERIFY_URL.to_string()
}

pub async fn start_codex_device_code(
    client: &reqwest::Client,
    usercode_url: Option<&str>,
    client_id: &str,
) -> Result<CodexDeviceCodeResponse, DriverError> {
    let url = usercode_url.unwrap_or(CODEX_DEVICE_USERCODE_URL);
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(url)
            .json(&json!({ "client_id": client_id }))
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("Codex device usercode request timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(DriverError::Upstream {
            status: status.as_u16(),
            detail: crate::subscriptions::redact_oauth_error_body(&body),
        });
    }
    serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid Codex device usercode JSON: {e}")))
}

/// Polls Codex `/api/accounts/deviceauth/token`, tolerating HTTP 403 and 404 as `Pending`
/// per OpenAI's Codex headless device-auth specification.
pub async fn poll_codex_device_token_once(
    client: &reqwest::Client,
    token_url: Option<&str>,
    device_auth_id: &str,
    user_code: &str,
) -> Result<DeviceTokenPollOutcome, DriverError> {
    let url = token_url.unwrap_or(CODEX_DEVICE_TOKEN_URL);
    let resp = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(url)
            .json(&json!({
                "device_auth_id": device_auth_id,
                "user_code": user_code,
            }))
            .send(),
    )
    .await
    .map_err(|_| DriverError::Transport("Codex device token poll timed out".to_string()))?
    .map_err(|e| DriverError::Transport(e.to_string()))?;

    let status_code = resp.status();
    let status = status_code.as_u16();
    if status == 403 || status == 404 {
        return Ok(DeviceTokenPollOutcome::Pending);
    }
    let body = resp
        .text()
        .await
        .map_err(|e| DriverError::Transport(e.to_string()))?;
    if !status_code.is_success() {
        return Err(DriverError::Upstream {
            status,
            detail: crate::subscriptions::redact_oauth_error_body(&body),
        });
    }
    let tok: DeviceTokenResponse = serde_json::from_str(&body)
        .map_err(|e| DriverError::InvalidInput(format!("invalid Codex device token JSON: {e}")))?;
    Ok(DeviceTokenPollOutcome::Authorized(tok))
}

pub fn codex_request_headers(
    account_id: Option<&str>,
    session_id: &str,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("originator".to_string(), "opencode".to_string());
    if let Some(acct) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.insert("chatgpt-account-id".to_string(), acct.to_string());
    }
    headers.insert("session-id".to_string(), session_id.to_string());
    headers
}

// --- GitHub Copilot (Enterprise Form + /copilot_internal/user Entitlement + Auto Router) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotEntitlement {
    pub chat_enabled: bool,
    pub can_signup_for_limited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sku: Option<String>,
}

impl Default for CopilotEntitlement {
    fn default() -> Self {
        Self {
            chat_enabled: true,
            can_signup_for_limited: false,
            api_endpoint: None,
            sku: None,
        }
    }
}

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
    reconsent_required: Arc<RwLock<HashMap<String, bool>>>,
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
    dirs: Vec<String>,
    cooldown_until_ms: Arc<RwLock<HashMap<String, i64>>>,
    cursor: Arc<RwLock<usize>>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::flows::validate_form_answers;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    #[test]
    fn builtin_catalog_covers_all_required_opencode_integrations() {
        let all = builtin_integrations();
        for required in [
            "fabushi",
            "opencode",
            "opencode-go",
            "chatgpt",
            "openai",
            "github-copilot",
            "google-ai-plan",
            "anthropic",
            "claude-agent",
            "xai",
            "gitlab",
            "openrouter",
            "poe",
            "digitalocean",
            "snowflake-cortex",
            "azure",
            "amazon-bedrock",
            "google-vertex",
            "ollama",
            "lmstudio",
            "vllm",
        ] {
            assert!(
                all.iter().any(|i| i.id == required),
                "missing builtin integration '{required}'"
            );
            assert!(
                driver_for_integration(required).is_some(),
                "missing driver descriptor for '{required}'"
            );
        }
        // Alias resolution
        assert_eq!(
            get_builtin_integration("openai-chatgpt").unwrap().id,
            "chatgpt"
        );
        assert!(driver_for_integration("google-ai-plan").unwrap().uses_dpop);
    }

    #[test]
    fn rs256_jwks_id_token_verification_accepts_valid_and_rejects_tampered_or_expired() {
        let n = "n0dRNhNIl_Nre7hagbf4pRuuLtqWg3C9yD-HeF-jMVnA9W5etWlH52ypO-Xze3GDF6BgtZ5Ai9t-0LPYL-Dvy6N3YvDLni60Ykm-w4tJsi0jculMfCKoRApvLKiY46nydgQWnuSgJrv1pSxyYUJwJ29QBaHZJpfxTeQzUJX-cboa4oRDuqqqg65OgFwH3SxDfc98xObZTgwbyAhon2JPPJCLoljdtsqL-ao-aTlJK2ryxKJeLhwbiwZXzRF4RGCNRh3w-nVYW6c8Ur9cHPg-6liL62NqqQNpzWx7LPze2XAr-YcrNAKAqJymrJgxa6pmf7_AnyzyPFOz7FUMd4sCHw";
        let jwt = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCIsImtpZCI6Im9wZW5haS1rZXktMSJ9.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsInN1YiI6InVzZXItNDIiLCJhdWQiOiJkeW5hbWljX2FnZW50X2NsaWVudCIsImVtYWlsIjoiYWxpY2VAZXhhbXBsZS5jb20iLCJleHAiOjE4OTM0NTYwMDAsImh0dHBzOi8vYXBpLm9wZW5haS5jb20vYXV0aCI6eyJjaGF0Z3B0X2FjY291bnRfaWQiOiJhY2N0X2NoYXRncHRfOTkifX0.j2wKBmI2V-ydVxTIB_OBEj9XODbhDs5YhFKfF4aS0klQO5S0TAXdIyWwXUV1CRaB8Z7fiyyj5lVZfjfMtPvOkcPbB1Vo6yXcw0M78Yr9zeI38J7I7sc5K6UuZULhGAWcugy_NNM84CtlXN5dSDTosMA1HVRaOQuYqO33KTK3qHXoY9lEQpByV7ZXtjNE_5w4_FklTlzPG5ui-1AbQBTRkGo3p5m-4m48jO2Ue_iF_dA6vncf1MPwVgdRlr6vXgpS1BJg45zi6XMFPa2JOySJUNHWwUc9R0_FuqA6JkiucEn8421mbG8IZTRHo0M1mgQE-Vn1pnknS8AguwNV7laJ4g";
        let jwks = JwksDocument {
            keys: vec![JwkRsaKey {
                kty: "RSA".to_string(),
                kid: Some("openai-key-1".to_string()),
                alg: Some("RS256".to_string()),
                key_use: Some("sig".to_string()),
                n: n.to_string(),
                e: "AQAB".to_string(),
            }],
        };

        let verified = verify_rs256_jwt_with_jwks(
            jwt,
            &jwks,
            1_750_000_000,
            Some("https://auth.openai.com"),
            Some("dynamic_agent_client"),
        )
        .expect("genuine RS256 ID token must verify");
        assert_eq!(verified.email.as_deref(), Some("alice@example.com"));
        assert_eq!(verified.account_id.as_deref(), Some("acct_chatgpt_99"));
        assert_eq!(verified.sub.as_deref(), Some("user-42"));

        // Expired token rejected
        assert!(verify_rs256_jwt_with_jwks(jwt, &jwks, 1_900_000_000, None, None).is_err());

        // Tampered signature rejected
        let mut tampered = jwt.to_string();
        tampered.pop();
        tampered.push('A');
        assert!(verify_rs256_jwt_with_jwks(&tampered, &jwks, 1_750_000_000, None, None).is_err());
    }

    #[test]
    fn chatgpt_expired_client_reconnect_vs_multi_account_and_headers() {
        let tracker = ChatGptExpiredClientTracker::new();
        let pkce = PkceChallenge::generate().unwrap();

        // Healthy active client -> registers fresh dynamic_agent_client (multi-account!)
        let healthy_plan = tracker.resolve_signin_plan(Some("dyn_client_1"), Some("a@b.com"));
        assert_eq!(healthy_plan, ChatGptSignInPlan::NewDynamicAccount);
        let url_new = build_chatgpt_authorize_url(
            "http://127.0.0.1:41000/auth/callback",
            &pkce,
            "st1",
            "11111111-2222-3333-4444-555555555555",
            &healthy_plan,
        )
        .unwrap();
        assert!(url_new.contains("client_id=dynamic_agent_client"));
        assert!(url_new.contains("ext_agent_host_id=urn%3Auuid%3A11111111-"));
        assert!(!url_new.contains("login_hint="));

        // Expired client -> reuses saved_client_id + login_hint & validates callback client_id
        tracker.mark_expired("dyn_client_1");
        let reconnect_plan = tracker.resolve_signin_plan(Some("dyn_client_1"), Some("a@b.com"));
        assert_eq!(
            reconnect_plan,
            ChatGptSignInPlan::ReconnectExpired {
                saved_client_id: "dyn_client_1".to_string(),
                login_hint: Some("a@b.com".to_string()),
            }
        );
        let url_rec = build_chatgpt_authorize_url(
            "http://127.0.0.1:41000/auth/callback",
            &pkce,
            "st2",
            "urn:uuid:11111111-2222-3333-4444-555555555555",
            &reconnect_plan,
        )
        .unwrap();
        assert!(url_rec.contains("client_id=dyn_client_1"));
        assert!(url_rec.contains("login_hint=a%40b.com"));
        assert!(ChatGptExpiredClientTracker::verify_reconnect_callback(
            &reconnect_plan,
            Some("dyn_client_1")
        )
        .is_ok());
        assert!(matches!(
            ChatGptExpiredClientTracker::verify_reconnect_callback(
                &reconnect_plan,
                Some("wrong_client")
            ),
            Err(DriverError::ReconnectClientMismatch { .. })
        ));

        let hdrs = chatgpt_request_headers("s1", "t1", "r1");
        assert_eq!(hdrs.get("session-id").map(String::as_str), Some("s1"));
        assert_eq!(hdrs.get("thread-id").map(String::as_str), Some("t1"));
        assert_eq!(hdrs.get("x-client-request-id").map(String::as_str), Some("r1"));
        assert_eq!(hdrs.get("Accept-Encoding").map(String::as_str), Some("zstd"));
        assert!(is_chatgpt_non_retryable_sharing_error(
            "subscription_sharing_usage_limit_exceeded"
        ));
    }

    #[tokio::test]
    async fn codex_loopback_cancel_takeover_fallback_and_3s_margin_device_flow() {
        assert_eq!(codex_device_poll_delay_ms(5), 8_000);
        let hdrs = codex_request_headers(Some("acct_1"), "sess_1");
        assert_eq!(hdrs.get("originator").map(String::as_str), Some("opencode"));
        assert_eq!(hdrs.get("chatgpt-account-id").map(String::as_str), Some("acct_1"));

        // Bind a blocker on ephemeral port P1 and ensure fallback port P2 succeeds when P1 won't release
        let blocker = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p1 = blocker.local_addr().unwrap().port();
        let probe_p2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p2 = probe_p2.local_addr().unwrap().port();
        drop(probe_p2);

        let mut handle = start_codex_browser_loopback_with_ports("st_codex".to_string(), p1, p2, 2)
            .await
            .expect("should fall back to secondary port");
        assert_eq!(handle.local_addr.port(), p2);
        handle.cancel();
        drop(blocker);

        // Mock Codex headless device auth: 403 -> Pending, 404 -> Pending, 200 -> Authorized
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_c = polls.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/api/accounts/deviceauth/token",
            post(move || {
                let polls_c = polls_c.clone();
                async move {
                    let n = polls_c.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => (StatusCode::FORBIDDEN, Json(json!({"error": "pending"}))),
                        1 => (StatusCode::NOT_FOUND, Json(json!({"error": "not_ready"}))),
                        _ => (
                            StatusCode::OK,
                            Json(json!({
                                "access_token": "codex_acc_1",
                                "refresh_token": "codex_rt_1",
                                "expires_in": 3600
                            })),
                        ),
                    }
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{port}/api/accounts/deviceauth/token");
        assert_eq!(
            poll_codex_device_token_once(&client, Some(&url), "da1", "CODE-1")
                .await
                .unwrap(),
            DeviceTokenPollOutcome::Pending
        );
        assert_eq!(
            poll_codex_device_token_once(&client, Some(&url), "da1", "CODE-1")
                .await
                .unwrap(),
            DeviceTokenPollOutcome::Pending
        );
        let third = poll_codex_device_token_once(&client, Some(&url), "da1", "CODE-1")
            .await
            .unwrap();
        assert!(matches!(third, DeviceTokenPollOutcome::Authorized(_)));
    }

    #[tokio::test]
    async fn copilot_enterprise_form_entitlement_check_and_headers_work() {
        let copilot = get_builtin_integration("github-copilot").unwrap();
        let dev_method = copilot.methods.iter().find(|m| m.id == "device").unwrap();

        // Public github.com does not require enterpriseUrl
        let public_ans = validate_form_answers(&dev_method.fields, &BTreeMap::new()).unwrap();
        assert_eq!(public_ans.get("deploymentType"), Some(&json!("github.com")));
        assert!(!public_ans.contains_key("enterpriseUrl"));

        // Enterprise requires enterpriseUrl
        let mut ent = BTreeMap::new();
        ent.insert("deploymentType".to_string(), json!("enterprise"));
        assert!(validate_form_answers(&dev_method.fields, &ent).is_err());
        ent.insert("enterpriseUrl".to_string(), json!("https://ghe.example.com"));
        let ent_ans = validate_form_answers(&dev_method.fields, &ent).unwrap();
        assert_eq!(
            ent_ans.get("enterpriseUrl"),
            Some(&json!("https://ghe.example.com"))
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/copilot_internal/user",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth.contains("no_seat") {
                    Json(json!({
                        "chat_enabled": false,
                        "can_signup_for_limited": true
                    }))
                } else {
                    Json(json!({
                        "chat_enabled": true,
                        "copilot_plan": "individual",
                        "endpoints": { "api": "https://api.individual.githubcopilot.com" }
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{port}");

        // Explicit chat_enabled == false blocks login
        let denied = verify_copilot_entitlement(&client, &base, "no_seat_tok")
            .await
            .unwrap_err();
        assert!(matches!(
            denied,
            DriverError::CopilotNotEntitled {
                can_signup_for_limited: true,
                ..
            }
        ));

        // Entitled user gets dynamic endpoints.api
        let ok = verify_copilot_entitlement(&client, &base, "good_tok")
            .await
            .unwrap();
        assert!(ok.chat_enabled);
        assert_eq!(
            ok.api_endpoint.as_deref(),
            Some("https://api.individual.githubcopilot.com")
        );

        // Network failure MUST NOT deny login!
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let offline_ok = verify_copilot_entitlement(
            &client,
            &format!("http://127.0.0.1:{dead_port}"),
            "good_tok",
        )
        .await
        .expect("network hiccup must not block Copilot login");
        assert!(offline_ok.chat_enabled);

        let hdrs = copilot_request_headers("sess_tok", "conversation", "user", true);
        assert_eq!(
            hdrs.get("Copilot-Session-Token").map(String::as_str),
            Some("sess_tok")
        );
        assert_eq!(
            hdrs.get("Copilot-Vision-Request").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            copilot_auto_router_url("https://api.githubcopilot.com/"),
            "https://api.githubcopilot.com/auto"
        );
        assert_eq!(
            copilot_env_token(&|k| (k == "COPILOT_GITHUB_TOKEN").then(|| "ghu_env".to_string())),
            Some("ghu_env".to_string())
        );
    }

    #[tokio::test]
    async fn google_ai_plan_dpop_reconsent_url_rewrite_and_401_retry_work() {
        let store = GoogleAiPlanReconsentStore::new();
        let pkce = PkceChallenge::generate().unwrap();

        // Missing refresh_token triggers reconsent_required -> next URL has prompt=consent
        assert!(matches!(
            enforce_google_refresh_token_presence(None, "u1", &store),
            Err(DriverError::GoogleReconsentRequired)
        ));
        assert!(store.is_reconsent_required("u1"));
        let url_reconsent = build_google_ai_plan_authorize_url(
            "g_cid",
            "http://127.0.0.1:42000/oauth2callback",
            &pkce,
            "st_g",
            store.is_reconsent_required("u1"),
        )
        .unwrap();
        assert!(url_reconsent.contains("prompt=consent"));
        assert!(url_reconsent.contains("generative-language.peruserquota"));

        assert_eq!(
            enforce_google_refresh_token_presence(Some("1//rt_ok"), "u1", &store).unwrap(),
            "1//rt_ok"
        );
        assert!(!store.is_reconsent_required("u1"));

        // URL rewrite /interactions -> /interactions:createPerUserQuota (idempotent)
        assert_eq!(
            rewrite_google_ai_plan_url(
                "https://generativelanguage.googleapis.com/v1beta/interactions?alt=sse"
            ),
            "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota?alt=sse"
        );
        assert_eq!(
            rewrite_google_ai_plan_url(
                "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota"
            ),
            "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota"
        );

        // 401 single-refresh replay
        let refresh_count = Arc::new(AtomicUsize::new(0));
        let rc = refresh_count.clone();
        let (st, val) = google_ai_plan_401_retry_once::<_, String, _, _, _, _>(
            "expired_tok".to_string(),
            |tok| async move {
                if tok == "expired_tok" {
                    Ok((401, "unauthorized"))
                } else {
                    Ok((200, "replayed_ok"))
                }
            },
            move || {
                let rc = rc.clone();
                async move {
                    rc.fetch_add(1, Ordering::SeqCst);
                    Ok("fresh_tok".to_string())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(st, 200);
        assert_eq!(val, "replayed_ok");
        assert_eq!(refresh_count.load(Ordering::SeqCst), 1);

        // Live DPoP sign-in refresh verification with nonce challenge retry
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = calls.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/token",
            post(move |headers: HeaderMap| {
                let calls_c = calls_c.clone();
                async move {
                    let dpop_hdr = headers
                        .get("dpop")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    assert!(!dpop_hdr.is_empty(), "DPoP header must be present");
                    let n = calls_c.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        let mut resp_hdrs = HeaderMap::new();
                        resp_hdrs.insert("DPoP-Nonce", "google-nonce-1".parse().unwrap());
                        (
                            StatusCode::BAD_REQUEST,
                            resp_hdrs,
                            Json(json!({"error": "use_dpop_nonce"})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            HeaderMap::new(),
                            Json(json!({"access_token": "ya29.dpop_ok", "expires_in": 3600})),
                        )
                    }
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let kp = DpopKeyPair::generate().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = verify_google_dpop_refresh_at_signin(
            &client,
            &format!("http://127.0.0.1:{port}/token"),
            "g_cid",
            "1//rt_ok",
            &kp,
        )
        .await
        .unwrap();
        assert_eq!(res.attempts, 2);
        assert_eq!(res.final_nonce.as_deref(), Some("google-nonce-1"));
        assert_eq!(res.response.payload["access_token"], "ya29.dpop_ok");
    }

    #[test]
    fn claude_agent_config_dir_rotator_rotates_on_rate_limits() {
        let rot = ClaudeConfigDirRotator::from_setting_value(&json!([
            "~/.claude",
            "~/.claude-1",
            "~/.claude-2"
        ]));
        let now = 1_750_000_000_000i64;
        assert_eq!(rot.select_active_dir(now).as_deref(), Some("~/.claude"));

        // Account 0 hits limit -> rotates cleanly to account 1
        let next1 = rot.rotate_on_limit("~/.claude", now, 60_000);
        assert_eq!(next1.as_deref(), Some("~/.claude-1"));

        // Account 1 hits limit -> rotates cleanly to account 2
        let next2 = rot.rotate_on_limit("~/.claude-1", now + 1_000, 60_000);
        assert_eq!(next2.as_deref(), Some("~/.claude-2"));

        // Account 2 hits limit (all cooled down) -> selects earliest expiring (~/.claude)
        let earliest = rot.rotate_on_limit("~/.claude-2", now + 2_000, 60_000);
        assert_eq!(earliest.as_deref(), Some("~/.claude"));

        // After cooldown elapses, ~/.claude is healthy again
        assert_eq!(
            rot.select_active_dir(now + 61_000).as_deref(),
            Some("~/.claude")
        );
    }

    #[tokio::test]
    async fn rfc8628_device_flow_org_scope_slow_down_sso_and_authorized() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_c = polls.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new()
            .route(
                "/auth/device/code",
                post(|body: String| async move {
                    assert!(body.contains("client_id=opencode-cli"));
                    assert!(body.contains("supports_org_scope=true"));
                    Json(json!({
                        "device_code": "dc_abc",
                        "user_code": "WXYZ-9876",
                        "verification_uri": "https://opencode.ai/device",
                        "expires_in": 600,
                        "interval": 5
                    }))
                }),
            )
            .route(
                "/auth/device/token",
                post(move || {
                    let polls_c = polls_c.clone();
                    async move {
                        match polls_c.fetch_add(1, Ordering::SeqCst) {
                            0 => (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error": "authorization_pending"})),
                            ),
                            1 => (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error": "slow_down"})),
                            ),
                            2 => (
                                StatusCode::FORBIDDEN,
                                Json(json!({
                                    "error": "SsoRequired",
                                    "sso_url": "https://sso.acme.example/login"
                                })),
                            ),
                            _ => (
                                StatusCode::OK,
                                Json(json!({
                                    "access_token": "oc_acc_1",
                                    "refresh_token": "oc_rt_1",
                                    "expires_in": 3600,
                                    "org_id": "org_42",
                                    "org_name": "Acme"
                                })),
                            ),
                        }
                    }
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let code = start_device_authorization(
            &client,
            &DeviceAuthRequest {
                device_code_url: format!("{base}/auth/device/code"),
                client_id: OPENCODE_CLI_CLIENT_ID.to_string(),
                scope: None,
                supports_org_scope: true,
                extra_params: BTreeMap::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(code.user_code, "WXYZ-9876");

        let token_url = format!("{base}/auth/device/token");
        assert_eq!(
            poll_device_token_once(&client, &token_url, OPENCODE_CLI_CLIENT_ID, "dc_abc")
                .await
                .unwrap(),
            DeviceTokenPollOutcome::Pending
        );
        assert_eq!(
            poll_device_token_once(&client, &token_url, OPENCODE_CLI_CLIENT_ID, "dc_abc")
                .await
                .unwrap(),
            DeviceTokenPollOutcome::SlowDown { extra_secs: 5 }
        );
        assert_eq!(
            poll_device_token_once(&client, &token_url, OPENCODE_CLI_CLIENT_ID, "dc_abc")
                .await
                .unwrap(),
            DeviceTokenPollOutcome::SsoRequired {
                sso_url: Some("https://sso.acme.example/login".to_string())
            }
        );
        let auth = poll_device_token_once(&client, &token_url, OPENCODE_CLI_CLIENT_ID, "dc_abc")
            .await
            .unwrap();
        assert!(matches!(
            auth,
            DeviceTokenPollOutcome::Authorized(tok) if tok.org_id.as_deref() == Some("org_42")
        ));
    }
}

