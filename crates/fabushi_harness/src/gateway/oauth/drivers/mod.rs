//! Built-in OpenCode link-subscription provider catalog and native OAuth/device/DPoP
//! drivers covering Fabushi Cloud, OpenCode Console/Go, ChatGPT Token Sharing, OpenAI
//! Codex Legacy, GitHub Copilot, Google AI Ultra Plan, Anthropic Claude & Claude Agent,
//! plus extended, cloud external, and local runtime integrations.

use crate::gateway::oauth::dpop::{
    DPOP_HEADER_NAME, DPOP_NONCE_HEADER_NAME, DpopError, DpopHttpResponse, DpopKeyPair,
    DpopRetryResult, execute_dpop_request_with_retry, extract_dpop_error_code,
};
use crate::gateway::oauth::drivers_extended::{
    GITLAB_DEFAULT_INSTANCE_URL, OPENROUTER_AUTH_URL, POE_AUTHORIZE_URL, XAI_DEVICE_CODE_URL,
    XAI_TOKEN_URL, cloud_and_local_builtin_integrations, default_revoke_endpoint_for_integration,
    extended_builtin_integrations,
};
use crate::gateway::oauth::flows::{
    ConnectMethod, ConnectMethodKind, FormField, FormFieldType, FormOption, FormPredicate,
    IntegrationInfo, LoopbackBindOptions, LoopbackServerHandle, OAuthMode, PkceChallenge,
    start_loopback_listener,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use parking_lot::RwLock;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    #[error(
        "GitHub Copilot chat is not enabled for this account (can_signup_for_limited={can_signup_for_limited}): {message}"
    )]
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
            default_device_code_url: Some(
                "https://connect.ombhrum.com/auth/device/code".to_string(),
            ),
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
            default_device_code_url: Some(format!(
                "{OPENCODE_CONSOLE_DEFAULT_URL}/auth/device/code"
            )),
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
            default_client_id: Some(
                crate::gateway::subscriptions::DEFAULT_CODEX_CLIENT_ID.to_string(),
            ),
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

mod part_2;
pub use part_2::*;
mod part_3;
pub use part_3::*;
