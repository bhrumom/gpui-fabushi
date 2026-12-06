//! Extended OpenCode link-subscription drivers (xAI SuperGrok, GitLab Duo, OpenRouter,
//! Poe, DigitalOcean, Snowflake Cortex), cloud external chains (Azure Entra ID, AWS Bedrock,
//! Google Vertex ADC), local runtime zero-auth auto-discovery (Ollama, LM Studio, vLLM),
//! and best-effort 5-second remote token revocation.

use crate::gateway::models_catalog::parse_openai_or_codex_models_response;
use crate::gateway::oauth::flows::{
    ConnectMethod, ConnectMethodKind, FormField, FormFieldType, FormOption, FormPredicate,
    IntegrationInfo, OAuthMode, PkceChallenge,
};
use crate::gateway::subscriptions::extract_jwt_exp_ms;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use url::Url;

pub const XAI_DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
pub const XAI_TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
pub const XAI_REVOKE_URL: &str = "https://auth.x.ai/oauth2/revoke";
pub const XAI_DEVICE_SCOPE: &str = "grok-cli:access api:access";

pub const GITLAB_DEFAULT_INSTANCE_URL: &str = "https://gitlab.com";
pub const GITLAB_LOOPBACK_PORT: u16 = 8080;
pub const GITLAB_CALLBACK_PATH: &str = "/callback";

pub const OPENROUTER_AUTH_URL: &str = "https://openrouter.ai/auth";
pub const POE_AUTHORIZE_URL: &str = "https://poe.com/oauth/authorize";
pub const POE_EXPECTED_ISSUER: &str = "https://poe.com";
pub const DIGITALOCEAN_AUTHORIZE_URL: &str = "https://cloud.digitalocean.com/v1/oauth/authorize";
pub const DIGITALOCEAN_REVOKE_URL: &str = "https://cloud.digitalocean.com/v1/oauth/revoke";
pub const DIGITALOCEAN_LOOPBACK_PORT: u16 = 1456;

pub const OLLAMA_DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";
pub const LMSTUDIO_DEFAULT_BASE_URL: &str = "http://127.0.0.1:1234";
pub const VLLM_DEFAULT_BASE_URL: &str = "http://127.0.0.1:8000";

pub const REVOKE_TIMEOUT_SECS: u64 = 5;

/// Resolves xAI OAuth token expiration, falling back to the JWT `exp` claim when
/// `expires_in` is absent from the token response.
pub fn resolve_xai_expiry_ms(
    expires_in_secs: Option<i64>,
    access_token: &str,
    now_ms: i64,
) -> Option<i64> {
    if let Some(secs) = expires_in_secs.filter(|s| *s > 0) {
        return Some(now_ms.saturating_add(secs.saturating_mul(1_000)));
    }
    extract_jwt_exp_ms(access_token)
}

/// Builds the GitLab Duo PKCE S256 authorize URL for a public or self-managed instance.
pub fn build_gitlab_authorize_url(
    instance_url: &str,
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
) -> Result<String, String> {
    let base = instance_url.trim().trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/oauth/authorize"))
        .map_err(|e| format!("invalid GitLab instanceUrl '{instance_url}': {e}"))?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "api read_user")
        .append_pair("state", state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method);
    Ok(url.to_string())
}

pub fn gitlab_revoke_url(instance_url: &str) -> String {
    format!("{}/oauth/revoke", instance_url.trim().trim_end_matches('/'))
}

/// Builds the OpenRouter OAuth PKCE authorize URL (`https://openrouter.ai/auth`).
pub fn build_openrouter_authorize_url(
    callback_url: &str,
    pkce: &PkceChallenge,
) -> Result<String, String> {
    let mut url = Url::parse(OPENROUTER_AUTH_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("callback_url", callback_url)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method);
    Ok(url.to_string())
}

/// Builds the Poe OAuth PKCE authorize URL (`scope: apikey:create`).
pub fn build_poe_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
) -> Result<String, String> {
    let mut url = Url::parse(POE_AUTHORIZE_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "apikey:create")
        .append_pair("state", state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method);
    Ok(url.to_string())
}

/// Verifies the RFC 9207 `iss` callback parameter returned by Poe OAuth.
pub fn verify_poe_issuer(callback_iss: Option<&str>) -> Result<(), String> {
    let got = callback_iss.map(str::trim).unwrap_or("");
    if got.trim_end_matches('/') == POE_EXPECTED_ISSUER {
        Ok(())
    } else {
        Err(format!(
            "Poe OAuth issuer mismatch: expected '{POE_EXPECTED_ISSUER}', got '{got}'"
        ))
    }
}

/// Builds the DigitalOcean implicit grant authorize URL (`localhost:1456`).
pub fn build_digitalocean_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> Result<String, String> {
    let mut url = Url::parse(DIGITALOCEAN_AUTHORIZE_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "token")
        .append_pair("scope", "read write")
        .append_pair("state", state);
    Ok(url.to_string())
}

/// Returns the HTML page served at `localhost:1456` that forwards the URL fragment
/// (`#access_token=...&state=...`) to `callback_path` as query parameters.
pub fn digitalocean_fragment_bootstrap_html(callback_path: &str) -> String {
    format!(
        "<!doctype html><html><body><p>Completing DigitalOcean sign-in...</p><script>\
         if(window.location.hash){{var q=window.location.hash.slice(1);\
         window.location.replace('{}?'+q);}}\
         </script></body></html>",
        callback_path
    )
}

/// Builds the Snowflake Cortex external browser PKCE authorize URL and HTTP Basic client auth header.
pub fn build_snowflake_authorize_url(
    account: &str,
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
    role: Option<&str>,
) -> Result<String, String> {
    let acct = account.trim().trim_end_matches(".snowflakecomputing.com");
    if acct.is_empty() {
        return Err("Snowflake account identifier cannot be empty".to_string());
    }
    let scope = match role.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!("refresh_token session:role:{r}"),
        None => "refresh_token".to_string(),
    };
    let mut url = Url::parse(&format!(
        "https://{acct}.snowflakecomputing.com/oauth/authorize"
    ))
    .map_err(|e| format!("invalid Snowflake account '{account}': {e}"))?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", &scope)
        .append_pair("state", state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method);
    Ok(url.to_string())
}

pub fn snowflake_basic_auth_header(client_id: &str, client_secret: &str) -> String {
    format!(
        "Basic {}",
        B64_STD.encode(format!("{client_id}:{client_secret}"))
    )
}

/// Built-in integration descriptors for extended OAuth providers, cloud external chains,
/// and local zero-auth runtimes.
pub fn extended_builtin_integrations() -> Vec<IntegrationInfo> {
    vec![
        IntegrationInfo {
            id: "xai".to_string(),
            name: "xAI SuperGrok".to_string(),
            description: Some(
                "Link SuperGrok subscription via RFC 8628 device flow or xAI API key".to_string(),
            ),
            popular: false,
            methods: vec![
                ConnectMethod {
                    id: "device".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with SuperGrok (Device Code)".to_string(),
                    description: Some("RFC 8628 device authorization via auth.x.ai".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: false,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "xAI API Key".to_string(),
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
                    label: "XAI_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["XAI_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "gitlab".to_string(),
            name: "GitLab Duo".to_string(),
            description: Some(
                "GitLab Duo PKCE OAuth with self-managed instance support".to_string(),
            ),
            popular: false,
            methods: vec![ConnectMethod {
                id: "pkce".to_string(),
                kind: ConnectMethodKind::OAuth,
                label: "Sign in with GitLab".to_string(),
                description: Some("PKCE S256 loopback on 127.0.0.1:8080/callback".to_string()),
                mode: Some(OAuthMode::Auto),
                paste: true,
                fields: vec![FormField {
                    id: "instanceUrl".to_string(),
                    label: "GitLab Instance URL".to_string(),
                    description: Some(
                        "Leave default for gitlab.com or enter self-managed host".to_string(),
                    ),
                    field_type: FormFieldType::Text,
                    required: true,
                    hidden: false,
                    default_value: Some(json!(GITLAB_DEFAULT_INSTANCE_URL)),
                    placeholder: Some("https://gitlab.com".to_string()),
                    options: vec![],
                    when: None,
                }],
                env_vars: vec![],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "openrouter".to_string(),
            name: "OpenRouter".to_string(),
            description: Some("Unified multi-model router via OAuth PKCE or API key".to_string()),
            popular: true,
            methods: vec![
                ConnectMethod {
                    id: "oauth".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with OpenRouter".to_string(),
                    description: Some("PKCE S256 via openrouter.ai/auth".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "OpenRouter API Key".to_string(),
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
                    label: "OPENROUTER_API_KEY".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![],
                    env_vars: vec!["OPENROUTER_API_KEY".to_string()],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "poe".to_string(),
            name: "Poe".to_string(),
            description: Some("Poe OAuth PKCE (scope apikey:create) or API key".to_string()),
            popular: false,
            methods: vec![
                ConnectMethod {
                    id: "browser".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with Poe".to_string(),
                    description: Some("OAuth PKCE issuing an API key".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "Poe API Key".to_string(),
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
            id: "digitalocean".to_string(),
            name: "DigitalOcean Gradient AI".to_string(),
            description: Some(
                "DigitalOcean implicit OAuth fragment bootstrap or API key".to_string(),
            ),
            popular: false,
            methods: vec![
                ConnectMethod {
                    id: "browser".to_string(),
                    kind: ConnectMethodKind::OAuth,
                    label: "Sign in with DigitalOcean".to_string(),
                    description: Some("Implicit fragment loopback on localhost:1456".to_string()),
                    mode: Some(OAuthMode::Auto),
                    paste: true,
                    fields: vec![],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "DigitalOcean API Token".to_string(),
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
            id: "snowflake-cortex".to_string(),
            name: "Snowflake Cortex".to_string(),
            description: Some(
                "Snowflake external browser PKCE with account & role form".to_string(),
            ),
            popular: false,
            methods: vec![ConnectMethod {
                id: "browser".to_string(),
                kind: ConnectMethodKind::OAuth,
                label: "Sign in with Snowflake".to_string(),
                description: Some("OAuth PKCE with HTTP Basic client auth".to_string()),
                mode: Some(OAuthMode::Auto),
                paste: true,
                fields: vec![
                    FormField {
                        id: "account".to_string(),
                        label: "Snowflake Account".to_string(),
                        description: Some(
                            "Account identifier (e.g. xy12345.us-east-1)".to_string(),
                        ),
                        field_type: FormFieldType::Text,
                        required: true,
                        hidden: false,
                        default_value: None,
                        placeholder: Some("org-account".to_string()),
                        options: vec![],
                        when: None,
                    },
                    FormField {
                        id: "customRole".to_string(),
                        label: "Specify Custom Role".to_string(),
                        description: None,
                        field_type: FormFieldType::Boolean,
                        required: false,
                        hidden: false,
                        default_value: Some(json!(false)),
                        placeholder: None,
                        options: vec![],
                        when: None,
                    },
                    FormField {
                        id: "role".to_string(),
                        label: "Role".to_string(),
                        description: Some("Optional Snowflake session role".to_string()),
                        field_type: FormFieldType::Text,
                        required: true,
                        hidden: false,
                        default_value: None,
                        placeholder: Some("CORTEX_USER".to_string()),
                        options: vec![],
                        when: Some(FormPredicate::Equals {
                            field: "customRole".to_string(),
                            value: json!(true),
                        }),
                    },
                ],
                env_vars: vec![],
                command: vec![],
            }],
            connections: vec![],
        },
    ]
}

/// Cloud external credential chains (Azure Entra ID, AWS Bedrock, Google Vertex ADC)
/// and local zero-auth runtimes (Ollama, LM Studio, vLLM).
pub fn cloud_and_local_builtin_integrations() -> Vec<IntegrationInfo> {
    let resource_name_field = FormField {
        id: "resourceName".to_string(),
        label: "Azure Resource Name".to_string(),
        description: Some("Azure OpenAI / AI Foundry resource name".to_string()),
        field_type: FormFieldType::Text,
        required: true,
        hidden: false,
        default_value: None,
        placeholder: Some("my-openai-resource".to_string()),
        options: vec![],
        when: None,
    };

    vec![
        IntegrationInfo {
            id: "azure".to_string(),
            name: "Azure OpenAI / Entra ID".to_string(),
            description: Some("Azure CLI Entra ID chain or Azure API key with resourceName".to_string()),
            popular: false,
            methods: vec![
                ConnectMethod {
                    id: "azure-cli".to_string(),
                    kind: ConnectMethodKind::External,
                    label: "Azure Entra ID (az login)".to_string(),
                    description: Some("Uses local Azure CLI / DefaultAzureCredential chain".to_string()),
                    mode: None,
                    paste: false,
                    fields: vec![resource_name_field.clone()],
                    env_vars: vec![],
                    command: vec![],
                },
                ConnectMethod {
                    id: "key".to_string(),
                    kind: ConnectMethodKind::Key,
                    label: "Azure API Key".to_string(),
                    description: None,
                    mode: None,
                    paste: false,
                    fields: vec![resource_name_field],
                    env_vars: vec![],
                    command: vec![],
                },
            ],
            connections: vec![],
        },
        IntegrationInfo {
            id: "amazon-bedrock".to_string(),
            name: "Amazon Bedrock".to_string(),
            description: Some("AWS default credential chain (profiles, SSO, IAM, container)".to_string()),
            popular: false,
            methods: vec![ConnectMethod {
                id: "aws-bedrock".to_string(),
                kind: ConnectMethodKind::External,
                label: "AWS Default Credential Chain".to_string(),
                description: Some("Configure AWS profile & region".to_string()),
                mode: None,
                paste: false,
                fields: vec![
                    FormField {
                        id: "profile".to_string(),
                        label: "AWS Profile".to_string(),
                        description: None,
                        field_type: FormFieldType::Text,
                        required: false,
                        hidden: false,
                        default_value: Some(json!("default")),
                        placeholder: Some("default".to_string()),
                        options: vec![],
                        when: None,
                    },
                    FormField {
                        id: "region".to_string(),
                        label: "AWS Region".to_string(),
                        description: None,
                        field_type: FormFieldType::Text,
                        required: true,
                        hidden: false,
                        default_value: Some(json!("us-east-1")),
                        placeholder: Some("us-east-1".to_string()),
                        options: vec![],
                        when: None,
                    },
                ],
                env_vars: vec!["AWS_PROFILE".to_string(), "AWS_REGION".to_string()],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "google-vertex".to_string(),
            name: "Google Vertex AI (ADC)".to_string(),
            description: Some("Google Application Default Credentials via gcloud".to_string()),
            popular: false,
            methods: vec![ConnectMethod {
                id: "google-vertex-adc".to_string(),
                kind: ConnectMethodKind::External,
                label: "Google Vertex ADC".to_string(),
                description: Some("Uses gcloud auth application-default login".to_string()),
                mode: None,
                paste: false,
                fields: vec![
                    FormField {
                        id: "project".to_string(),
                        label: "GCP Project ID".to_string(),
                        description: None,
                        field_type: FormFieldType::Text,
                        required: true,
                        hidden: false,
                        default_value: None,
                        placeholder: Some("my-gcp-project".to_string()),
                        options: vec![],
                        when: None,
                    },
                    FormField {
                        id: "location".to_string(),
                        label: "Vertex Location".to_string(),
                        description: None,
                        field_type: FormFieldType::Select,
                        required: true,
                        hidden: false,
                        default_value: Some(json!("global")),
                        placeholder: None,
                        options: vec![
                            FormOption { value: "global".to_string(), label: "Global".to_string() },
                            FormOption { value: "us-central1".to_string(), label: "us-central1".to_string() },
                            FormOption { value: "europe-west4".to_string(), label: "europe-west4".to_string() },
                        ],
                        when: None,
                    },
                ],
                env_vars: vec!["GOOGLE_APPLICATION_CREDENTIALS".to_string()],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "ollama".to_string(),
            name: "Ollama (Local)".to_string(),
            description: Some("Zero-auth local model server at http://127.0.0.1:11434".to_string()),
            popular: false,
            methods: vec![ConnectMethod {
                id: "local".to_string(),
                kind: ConnectMethodKind::External,
                label: "Local Ollama Auto-Discovery".to_string(),
                description: None,
                mode: None,
                paste: false,
                fields: vec![],
                env_vars: vec!["OLLAMA_HOST".to_string()],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "lmstudio".to_string(),
            name: "LM Studio (Local)".to_string(),
            description: Some("Zero-auth local OpenAI-compatible server at http://127.0.0.1:1234".to_string()),
            popular: false,
            methods: vec![ConnectMethod {
                id: "local".to_string(),
                kind: ConnectMethodKind::External,
                label: "Local LM Studio Auto-Discovery".to_string(),
                description: None,
                mode: None,
                paste: false,
                fields: vec![],
                env_vars: vec!["LMSTUDIO_BASE_URL".to_string()],
                command: vec![],
            }],
            connections: vec![],
        },
        IntegrationInfo {
            id: "vllm".to_string(),
            name: "vLLM (Local)".to_string(),
            description: Some("Zero-auth local vLLM OpenAI-compatible server at http://127.0.0.1:8000 (tools off by default)".to_string()),
            popular: false,
            methods: vec![ConnectMethod {
                id: "local".to_string(),
                kind: ConnectMethodKind::External,
                label: "Local vLLM Auto-Discovery".to_string(),
                description: None,
                mode: None,
                paste: false,
                fields: vec![],
                env_vars: vec!["VLLM_BASE_URL".to_string()],
                command: vec![],
            }],
            connections: vec![],
        },
    ]
}

#[derive(Debug, Clone, Default)]
pub struct LocalRuntimeOverrides {
    pub ollama_base_url: Option<String>,
    pub lmstudio_base_url: Option<String>,
    pub vllm_base_url: Option<String>,
    pub probe_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredLocalRuntime {
    pub integration_id: String,
    pub base_url: String,
    pub reachable: bool,
    pub models: Vec<String>,
    pub tools_enabled_default: bool,
}

async fn probe_single_local_runtime(
    client: &reqwest::Client,
    integration_id: &str,
    base_url: &str,
    probe_path: &str,
    tools_enabled_default: bool,
    timeout: Duration,
) -> DiscoveredLocalRuntime {
    let trimmed = base_url.trim().trim_end_matches('/');
    let url = format!("{trimmed}{probe_path}");
    let res = tokio::time::timeout(timeout, client.get(&url).send()).await;
    let Ok(Ok(resp)) = res else {
        return DiscoveredLocalRuntime {
            integration_id: integration_id.to_string(),
            base_url: trimmed.to_string(),
            reachable: false,
            models: Vec::new(),
            tools_enabled_default,
        };
    };
    if !resp.status().is_success() {
        return DiscoveredLocalRuntime {
            integration_id: integration_id.to_string(),
            base_url: trimmed.to_string(),
            reachable: false,
            models: Vec::new(),
            tools_enabled_default,
        };
    }
    let models = match resp.json::<Value>().await {
        Ok(val) => parse_openai_or_codex_models_response(&val),
        Err(_) => Vec::new(),
    };
    DiscoveredLocalRuntime {
        integration_id: integration_id.to_string(),
        base_url: trimmed.to_string(),
        reachable: true,
        models,
        tools_enabled_default,
    }
}

/// Probes a single local zero-auth inference runtime without touching any other localhost ports.
pub async fn probe_local_runtime(
    client: &reqwest::Client,
    integration_id: &str,
    base_url: &str,
    timeout: Duration,
) -> DiscoveredLocalRuntime {
    let normalized = integration_id.trim().to_ascii_lowercase();
    let (probe_path, tools_enabled_default) = match normalized.as_str() {
        "ollama" => ("/api/tags", true),
        "lmstudio" => ("/v1/models", true),
        "vllm" => ("/v1/models", false),
        _ => ("/v1/models", false),
    };
    probe_single_local_runtime(
        client,
        integration_id,
        base_url,
        probe_path,
        tools_enabled_default,
        timeout,
    )
    .await
}

mod part_2;
pub use part_2::*;
