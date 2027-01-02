#![forbid(unsafe_code)]

//! Dual-Track Official Fabushi App Store CLI commands (`fabushi app inspect-url|preflight|publish|submissions|unpublish|republish`).
//!
//! Powered by Layer-1 `fabushi_harness::apps` (website inspection, deterministic Stage-1 preflight,
//! isolated local user-quota Official AI Review, OS Keyring Ed25519 signing, SQLite draft state,
//! and value-bound `ApprovalLedger` consent) and `fabushi_client::net::http_client::HttpClient`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use fabushi_harness::apps::manifest::FabushiAppManifestV1;
use fabushi_harness::apps::{
    AppDistributionKind, AppReviewAiCompletion, AppReviewAiDriver, AppSourceTrack,
    AppStoreListingSpec, AppTrustTier, DeveloperSigningKey, DeveloperSigningKeyStore,
    DomainVerificationMethod, FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH,
    MANIFEST_PATH, ModeratorDecisionAction, OFFICIAL_REVIEW_RUBRIC_VERSION, PreflightAnalysis,
    PreflightFinding, PreflightReport, ReviewDecision, ReviewTokenUsage, ReviewVerdict,
    ReviewerError, SIGNATURE_PATH, SubmissionDraft, SubmissionError, SubmissionService,
    SubmissionStatus, WebInspectError, WebsiteDraftOverrides, WebsiteInspectionReport,
    canonicalize_verifiable_domain, extract_standard_archive, format_reviewer_error_friendly,
    generate_ed25519_keypair, inspect_and_verify_fapp, inspect_website_url,
    is_supported_plugin_archive_filename, normalize_plugin_archive_for_store_publish,
    normalize_public_https_url, pack_miniapp_project_for_store, run_preflight_fapp,
    run_preflight_hosted_url, sha256_hex, signing_key_from_hex, validate_manifest,
};
use fabushi_harness::brand::{BrandConfigPaths, BrandEnvResolver};
use fabushi_harness::gateway::{
    ProtocolKind, UnifiedMessage, UnifiedRequest, UnifiedRole, build_gemini_generate_content_payload,
    build_proxy_aware_http_client, discover_subscriptions_in_home, is_loopback_server_url,
    parse_anthropic_response_json, parse_chat_completions_response_json, parse_dotenv_providers,
    parse_gemini_response_json, parse_responses_response_json, resolve_anthropic_messages_url,
    resolve_gemini_endpoint_url, resolve_preset_endpoints, unified_to_anthropic_request_json,
    unified_to_chat_completions_request_json, unified_to_responses_request_json,
};
use fabushi_harness::security::approval::ApprovalLedger;
use fabushi_harness::storage::FabushiStateDb;
use fabushi_client::net::http_client::{HttpClient, HttpClientError};
use fabushi_client::{ClientConfig, TelegramClient};
use fabushi_proto::miniapp_package_contracts::{
    AppDistributionKind as ProtoAppDistributionKind, AppSourceTrack as ProtoAppSourceTrack,
    FabushiAppManifestV1 as ProtoFabushiAppManifestV1, PersonalWebShortcutDto,
    PersonalWebShortcutsResponse, UpsertPersonalWebShortcutRequest,
};
use fabushi_proto::miniapp_submission_contracts::{
    AdminReviewDecisionRequest, AdminReviewDecisionResponse, AdminReviewQueueResponse,
    DomainChallengeDto, LocalAiReviewAttestationDto, ManageSubmissionStatusResponse,
    MyAppSubmissionsResponse, MyVerifiedDomainsResponse, PreflightReportDto, ReviewDecisionDto,
    ReviewDimensionScoresDto, ReviewTokenUsageDto, ReviewVerdictDto, SubmitStoreAppRequest,
    SubmitStoreAppResponse, VerifyDomainChallengeResponse,
};
use fabushi_proto::moderation_contracts::ContentVisibility;
use serde_json::{Value, json};

use crate::app_commands::{build_verification_policy, read_and_check_archive_for_signing};
use crate::app_parser::{FappCliOp, ShortcutsCliAction};
use crate::approval::is_interactive_tty;
use crate::cli_parser::{GlobalOptions, OutputFormat};
use crate::envelope::{CliOutcome, format_json, now_timestamp, ok_envelope};
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;

const STATE_DB_FILENAME: &str = "fabushi_state.db";
const MAX_LLM_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const LLM_REQUEST_TIMEOUT_SECS: u64 = 90;
const STORE_HTTP_TIMEOUT_SECS: u64 = 60;

/// Detected MiniApp submission target kind for `preflight` and `publish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedAppTarget {
    HostedUrl(String),
    ProjectDir(PathBuf),
    FappFile(PathBuf),
}

/// Auto-detects whether `<target>` is a Track A website URL / bare domain or a Track B local
/// `.fapp` file or MiniApp project directory.
pub fn detect_submission_target(raw: &str) -> Result<DetectedAppTarget, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::Validation(
            "Target cannot be empty (expected HTTPS URL, domain, local project directory, or .fapp file)"
                .into(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("://")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
    {
        return Ok(DetectedAppTarget::HostedUrl(trimmed.to_string()));
    }

    let path = Path::new(trimmed);
    if path.is_dir() {
        if !path.join(MANIFEST_PATH).is_file() {
            return Err(CliError::Validation(format!(
                "Directory '{}' does not contain `{MANIFEST_PATH}`. Run `fabushi app init <DIR>` or point to a valid MiniApp project.",
                path.display()
            )));
        }
        return Ok(DetectedAppTarget::ProjectDir(path.to_path_buf()));
    }
    if path.is_file() {
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(MANIFEST_PATH))
        {
            if let Some(parent) = path.parent() {
                let dir = if parent.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    parent.to_path_buf()
                };
                return Ok(DetectedAppTarget::ProjectDir(dir));
            }
        }
        return Ok(DetectedAppTarget::FappFile(path.to_path_buf()));
    }

    let looks_like_local_path = trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('~')
        || is_supported_plugin_archive_filename(&lower)
        || trimmed.contains('\\');
    if looks_like_local_path {
        return Err(CliError::Validation(format!(
            "Local MiniApp path '{trimmed}' does not exist"
        )));
    }

    Ok(DetectedAppTarget::HostedUrl(trimmed.to_string()))
}

/// Resolved local LLM provider configuration used for isolated user-quota Official AI Review.
#[derive(Debug, Clone)]
pub struct CliReviewProviderConfig {
    pub provider_name: String,
    pub model_id: String,
    pub protocol: ProtocolKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub is_oauth_bearer: bool,
    pub extra_headers: BTreeMap<String, String>,
}

/// Explicit CLI overrides for selecting the local user-quota AI review provider.
#[derive(Debug, Clone, Default)]
pub struct CliReviewProviderOverrides {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub api_base_url: Option<String>,
    pub api_key: Option<String>,
}

/// Isolated, zero-tool, single-turn `AppReviewAiDriver` executing on the user's configured LLM provider.
#[derive(Debug, Clone)]
pub struct CliReviewAiDriver {
    config: CliReviewProviderConfig,
}

impl CliReviewAiDriver {
    pub fn new(config: CliReviewProviderConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &CliReviewProviderConfig {
        &self.config
    }
}

#[async_trait]
impl AppReviewAiDriver for CliReviewAiDriver {
    async fn complete_isolated_review(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<AppReviewAiCompletion, ReviewerError> {
        let req = UnifiedRequest {
            model: self.config.model_id.clone(),
            system_prompt: system_prompt.to_string(),
            messages: vec![UnifiedMessage {
                role: UnifiedRole::User,
                content: user_prompt.to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning: None,
                images: Vec::new(),
                audio: Vec::new(),
            }],
            tools: Vec::new(),
            temperature: Some(0.0),
            max_tokens: Some(2048),
            thinking_budget_tokens: None,
            stream: false,
        };

        let (endpoint_url, payload) = match self.config.protocol {
            ProtocolKind::ChatCompletions => (
                resolve_chat_completions_url(&self.config.base_url),
                unified_to_chat_completions_request_json(&req),
            ),
            ProtocolKind::CodexResponses => (
                resolve_responses_url(&self.config.base_url),
                unified_to_responses_request_json(&req),
            ),
            ProtocolKind::AnthropicMessages => (
                resolve_anthropic_messages_url(&self.config.base_url),
                unified_to_anthropic_request_json(&req),
            ),
            ProtocolKind::GeminiGenerateContent => (
                resolve_gemini_endpoint_url(&self.config.base_url, &self.config.model_id, false),
                build_gemini_generate_content_payload(&req),
            ),
        };

        let timeout = Duration::from_secs(LLM_REQUEST_TIMEOUT_SECS);
        let client = if is_loopback_server_url(&endpoint_url) {
            static LOOPBACK_CLIENT: std::sync::OnceLock<
                std::result::Result<reqwest::Client, String>,
            > = std::sync::OnceLock::new();
            LOOPBACK_CLIENT
                .get_or_init(|| {
                    reqwest::Client::builder()
                        .no_proxy()
                        .timeout(timeout)
                        .build()
                        .map_err(|e| e.to_string())
                })
                .clone()
                .map_err(|e| ReviewerError::DriverFailed(format!("init HTTP client: {e}")))?
        } else {
            build_proxy_aware_http_client(Some(Duration::from_secs(15)), Some(timeout))
        };

        let mut http_req = client
            .post(&endpoint_url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&payload);

        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            match self.config.protocol {
                ProtocolKind::ChatCompletions | ProtocolKind::CodexResponses => {
                    http_req = http_req.bearer_auth(key);
                }
                ProtocolKind::AnthropicMessages => {
                    http_req = http_req.header("anthropic-version", "2023-06-01");
                    if self.config.is_oauth_bearer {
                        http_req = http_req.bearer_auth(key);
                    } else {
                        http_req = http_req.header("x-api-key", key);
                    }
                }
                ProtocolKind::GeminiGenerateContent => {
                    if self.config.is_oauth_bearer {
                        http_req = http_req.bearer_auth(key);
                    } else {
                        http_req = http_req.header("x-goog-api-key", key);
                    }
                }
            }
        } else if self.config.protocol == ProtocolKind::AnthropicMessages {
            http_req = http_req.header("anthropic-version", "2023-06-01");
        }

        for (k, v) in &self.config.extra_headers {
            if !k.trim().is_empty() && !v.trim().is_empty() {
                http_req = http_req.header(k.as_str(), v.as_str());
            }
        }

        let mut resp = http_req.send().await.map_err(|e| {
            ReviewerError::DriverFailed(format!(
                "LLM provider `{}` request failed: {e}",
                self.config.provider_name
            ))
        })?;

        let status = resp.status();
        let mut body_bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            ReviewerError::DriverFailed(format!(
                "failed reading LLM provider `{}` response: {e}",
                self.config.provider_name
            ))
        })? {
            if body_bytes.len().saturating_add(chunk.len()) > MAX_LLM_RESPONSE_BYTES {
                return Err(ReviewerError::DriverFailed(
                    "LLM review response exceeded 2 MiB safety cap".to_string(),
                ));
            }
            body_bytes.extend_from_slice(&chunk);
        }
        let body_text = String::from_utf8(body_bytes).map_err(|_| {
            ReviewerError::DriverFailed("LLM provider returned non-UTF-8 response body".to_string())
        })?;

        if !status.is_success() {
            let snippet: String = body_text.chars().take(280).collect();
            return Err(ReviewerError::DriverFailed(format!(
                "LLM provider `{}` returned HTTP {}: {}",
                self.config.provider_name,
                status.as_u16(),
                snippet.trim()
            )));
        }

        let unified = match self.config.protocol {
            ProtocolKind::ChatCompletions => parse_chat_completions_response_json(
                &self.config.provider_name,
                &self.config.model_id,
                &body_text,
            ),
            ProtocolKind::CodexResponses => parse_responses_response_json(
                &self.config.provider_name,
                &self.config.model_id,
                &body_text,
            ),
            ProtocolKind::AnthropicMessages => parse_anthropic_response_json(
                &self.config.provider_name,
                &self.config.model_id,
                &body_text,
            ),
            ProtocolKind::GeminiGenerateContent => parse_gemini_response_json(
                &self.config.provider_name,
                &self.config.model_id,
                &body_text,
            ),
        }
        .map_err(|e| ReviewerError::DriverFailed(e.to_string()))?;

        let total_tokens = if unified.usage.total_tokens > 0 {
            unified.usage.total_tokens
        } else {
            unified
                .usage
                .input_tokens
                .saturating_add(unified.usage.output_tokens)
        };

        Ok(AppReviewAiCompletion {
            provider_name: self.config.provider_name.clone(),
            model_id: if unified.model.trim().is_empty() {
                self.config.model_id.clone()
            } else {
                unified.model
            },
            raw_text: unified.content,
            token_usage: ReviewTokenUsage {
                input_tokens: unified.usage.input_tokens,
                output_tokens: unified.usage.output_tokens,
                total_tokens,
            },
        })
    }
}

fn resolve_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1")
        || trimmed.ends_with("/v1beta")
        || trimmed.ends_with("/openai")
    {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

fn resolve_responses_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/responses") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/responses")
    } else {
        format!("{trimmed}/v1/responses")
    }
}

fn non_empty_env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn infer_protocol_from_provider_hint(hint: &str) -> ProtocolKind {
    let lower = hint.trim().to_ascii_lowercase();
    if lower.contains("anthropic") || lower.contains("claude") {
        ProtocolKind::AnthropicMessages
    } else if lower.contains("gemini") || lower.contains("vertex") || lower.contains("google") {
        ProtocolKind::GeminiGenerateContent
    } else if lower.contains("responses") || lower.contains("codex") {
        ProtocolKind::CodexResponses
    } else if let Some(resolved) = resolve_preset_endpoints(&lower, None, None) {
        resolved.protocol
    } else {
        ProtocolKind::ChatCompletions
    }
}

/// Resolves the user's configured local LLM provider/quota for Official AI Review.
/// Strictly fail-closed when no usable real LLM provider is configured.
pub fn resolve_cli_review_provider(
    overrides: &CliReviewProviderOverrides,
) -> Result<CliReviewProviderConfig, CliError> {
    let explicit_provider = overrides
        .provider
        .clone()
        .or_else(|| non_empty_env(&["FABUSHI_REVIEW_PROVIDER", "FABUSHI_LLM_PROVIDER"]));
    let explicit_model = overrides
        .model
        .clone()
        .or_else(|| non_empty_env(&["FABUSHI_REVIEW_MODEL", "FABUSHI_LLM_MODEL"]));
    let explicit_base = overrides
        .api_base_url
        .clone()
        .or_else(|| non_empty_env(&["FABUSHI_REVIEW_API_BASE", "FABUSHI_LLM_BASE_URL"]));
    let explicit_key = overrides
        .api_key
        .clone()
        .or_else(|| non_empty_env(&["FABUSHI_REVIEW_API_KEY", "FABUSHI_LLM_API_KEY"]));

    // 1. Explicit API base URL override (supports custom OpenAI/Anthropic/Gemini endpoints & loopback test/local servers).
    if let Some(base_url) = explicit_base {
        let provider_name = explicit_provider.unwrap_or_else(|| "custom".to_string());
        let protocol = infer_protocol_from_provider_hint(&provider_name);
        let default_model = match protocol {
            ProtocolKind::AnthropicMessages => "claude-sonnet-4-20250514",
            ProtocolKind::GeminiGenerateContent => "gemini-2.5-flash",
            ProtocolKind::ChatCompletions | ProtocolKind::CodexResponses => "gpt-4o-mini",
        };
        let model_id = explicit_model.unwrap_or_else(|| default_model.to_string());
        let api_key = explicit_key.or_else(|| {
            non_empty_env(&[
                "FABUSHI_OPENAI_API_KEY",
                "OPENAI_API_KEY",
                "FABUSHI_ANTHROPIC_API_KEY",
                "ANTHROPIC_API_KEY",
                "FABUSHI_GEMINI_API_KEY",
                "GEMINI_API_KEY",
            ])
        });
        if api_key.is_none() && !is_loopback_server_url(&base_url) {
            return Err(CliError::Validation(
                "Configured non-loopback review API base URL requires an API key (--api-key or FABUSHI_REVIEW_API_KEY)."
                    .into(),
            ));
        }
        return Ok(CliReviewProviderConfig {
            provider_name,
            model_id,
            protocol,
            base_url,
            api_key,
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }

    // 2. Explicit preset/provider selection.
    if let Some(prov) = explicit_provider {
        if let Some(resolved) = resolve_preset_endpoints(&prov, None, None) {
            let env_key = match resolved.protocol {
                ProtocolKind::AnthropicMessages => {
                    non_empty_env(&["FABUSHI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"])
                }
                ProtocolKind::GeminiGenerateContent => non_empty_env(&[
                    "FABUSHI_GEMINI_API_KEY",
                    "GEMINI_API_KEY",
                    "GOOGLE_API_KEY",
                ]),
                ProtocolKind::ChatCompletions | ProtocolKind::CodexResponses => {
                    match resolved.preset_id.as_str() {
                        "openrouter" => non_empty_env(&["OPENROUTER_API_KEY", "OPENAI_API_KEY"]),
                        "deepseek" => non_empty_env(&["DEEPSEEK_API_KEY", "OPENAI_API_KEY"]),
                        _ => non_empty_env(&["FABUSHI_OPENAI_API_KEY", "OPENAI_API_KEY"]),
                    }
                }
            };
            let api_key = explicit_key.or(env_key);
            if api_key.is_none() && !is_loopback_server_url(&resolved.base_url) {
                return Err(CliError::Validation(format!(
                    "Provider '{}' requires an API key (--api-key, FABUSHI_REVIEW_API_KEY, or provider env var).",
                    resolved.preset_id
                )));
            }
            return Ok(CliReviewProviderConfig {
                provider_name: resolved.preset_id,
                model_id: explicit_model.unwrap_or(resolved.default_model),
                protocol: resolved.protocol,
                base_url: resolved.base_url,
                api_key,
                is_oauth_bearer: false,
                extra_headers: BTreeMap::new(),
            });
        }
        return Err(CliError::Validation(format!(
            "Unknown review provider '{prov}'. Pass a supported preset (openai, anthropic, gemini, deepseek, openrouter) or specify --api-base-url."
        )));
    }

    // 3. Standard user-configured environment provider keys.
    if let Some(key) = non_empty_env(&["FABUSHI_OPENAI_API_KEY", "OPENAI_API_KEY"]) {
        return Ok(CliReviewProviderConfig {
            provider_name: "openai".to_string(),
            model_id: explicit_model
                .or_else(|| non_empty_env(&["OPENAI_MODEL"]))
                .unwrap_or_else(|| "gpt-4o-mini".to_string()),
            protocol: ProtocolKind::ChatCompletions,
            base_url: non_empty_env(&["OPENAI_BASE_URL"])
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string()),
            api_key: Some(key),
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }
    if let Some(key) = non_empty_env(&["FABUSHI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"]) {
        return Ok(CliReviewProviderConfig {
            provider_name: "anthropic".to_string(),
            model_id: explicit_model
                .or_else(|| non_empty_env(&["ANTHROPIC_MODEL"]))
                .unwrap_or_else(|| "claude-sonnet-4-20250514".to_string()),
            protocol: ProtocolKind::AnthropicMessages,
            base_url: non_empty_env(&["ANTHROPIC_BASE_URL"])
                .unwrap_or_else(|| "https://api.anthropic.com".to_string()),
            api_key: Some(key),
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }
    if let Some(key) = non_empty_env(&[
        "FABUSHI_GEMINI_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ]) {
        return Ok(CliReviewProviderConfig {
            provider_name: "gemini".to_string(),
            model_id: explicit_model
                .or_else(|| non_empty_env(&["GEMINI_MODEL"]))
                .unwrap_or_else(|| "gemini-2.5-flash".to_string()),
            protocol: ProtocolKind::GeminiGenerateContent,
            base_url: non_empty_env(&["GEMINI_BASE_URL"])
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com".to_string()),
            api_key: Some(key),
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }
    if let Some(key) = non_empty_env(&["OPENROUTER_API_KEY"]) {
        return Ok(CliReviewProviderConfig {
            provider_name: "openrouter".to_string(),
            model_id: explicit_model
                .or_else(|| non_empty_env(&["OPENROUTER_MODEL"]))
                .unwrap_or_else(|| "openai/gpt-4o-mini".to_string()),
            protocol: ProtocolKind::ChatCompletions,
            base_url: "https://openrouter.ai/api/v1".to_string(),
            api_key: Some(key),
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }
    if let Some(key) = non_empty_env(&["DEEPSEEK_API_KEY"]) {
        return Ok(CliReviewProviderConfig {
            provider_name: "deepseek".to_string(),
            model_id: explicit_model
                .or_else(|| non_empty_env(&["DEEPSEEK_MODEL"]))
                .unwrap_or_else(|| "deepseek-chat".to_string()),
            protocol: ProtocolKind::ChatCompletions,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: Some(key),
            is_oauth_bearer: false,
            extra_headers: BTreeMap::new(),
        });
    }

    // 4. Read-only discovery of local `~/.fabushi/.env` or active local AI subscriptions.
    let skip_discovery = std::env::var("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
    if !skip_discovery {
        if let Some(paths) = BrandConfigPaths::detect() {
            let dotenv_path = paths.primary_config_dir().join(".env");
            if let Ok(raw) = fs::read_to_string(&dotenv_path) {
                if let Some(spec) = parse_dotenv_providers(&raw)
                    .into_iter()
                    .find(|s| s.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()))
                {
                    return Ok(CliReviewProviderConfig {
                        provider_name: spec.id,
                        model_id: explicit_model.unwrap_or(spec.default_model),
                        protocol: spec.protocol,
                        base_url: spec.base_url,
                        api_key: spec.api_key,
                        is_oauth_bearer: false,
                        extra_headers: BTreeMap::new(),
                    });
                }
            }
            let subs = discover_subscriptions_in_home(paths.home_dir(), None);
            if let Some(acct) = subs.accounts.into_iter().find(|a| {
                a.active
                    && a.access_token
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty())
                    && a.base_url
                        .as_deref()
                        .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"))
            }) {
                let model_id = explicit_model
                    .or(acct.default_model)
                    .unwrap_or_else(|| match acct.protocol {
                        ProtocolKind::AnthropicMessages => "claude-sonnet-4-20250514".to_string(),
                        ProtocolKind::GeminiGenerateContent => "gemini-2.5-flash".to_string(),
                        ProtocolKind::ChatCompletions | ProtocolKind::CodexResponses => {
                            "gpt-4o-mini".to_string()
                        }
                    });
                return Ok(CliReviewProviderConfig {
                    provider_name: acct.label,
                    model_id,
                    protocol: acct.protocol,
                    base_url: acct.base_url.unwrap_or_default(),
                    api_key: acct.access_token,
                    is_oauth_bearer: true,
                    extra_headers: acct.headers,
                });
            }
        }
    }

    Err(CliError::Validation(
        "No local AI provider configured for Official Fabushi AI Review (runs locally on your own AI quota; never fabricated). Remediation: set OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY / DEEPSEEK_API_KEY / OPENROUTER_API_KEY, pass --api-base-url + --api-key + --model, or configure a provider in Fabushi Desktop."
            .into(),
    ))
}

/// Entrypoint dispatching all dual-track Official App Store CLI commands.
pub async fn execute_app_store_op(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    op: FappCliOp,
) -> Result<CliOutcome, CliError> {
    match op {
        FappCliOp::InspectUrl { url } => execute_inspect_url(opts, &url).await,
        FappCliOp::Preflight {
            target,
            allow_local_dev,
            allow_community,
        } => execute_preflight(opts, &target, allow_local_dev, allow_community).await,
        FappCliOp::Publish {
            target,
            name,
            description,
            category,
            tags,
            tagline,
            privacy_disclosure,
            release_notes,
            channel,
            source_rev_id,
            visibility,
            confirm_review_quota,
            provider,
            model,
            api_base_url,
            api_key,
            data_dir,
        } => {
            let overrides = WebsiteDraftOverrides {
                name,
                description,
                category,
                tagline,
                tags,
                privacy_disclosure,
                release_notes,
            };
            let provider_overrides = CliReviewProviderOverrides {
                provider,
                model,
                api_base_url,
                api_key,
            };
            execute_publish(
                opts,
                backend,
                &target,
                overrides,
                channel,
                source_rev_id,
                visibility,
                confirm_review_quota,
                provider_overrides,
                data_dir.as_deref(),
            )
            .await
        }
        FappCliOp::Submissions => execute_submissions(opts, backend).await,
        FappCliOp::Unpublish { app_id, reason } => {
            execute_unpublish(opts, backend, &app_id, reason.as_deref()).await
        }
        FappCliOp::Republish { app_id } => execute_republish(opts, backend, &app_id).await,
        FappCliOp::DomainChallenge { host_or_url } => {
            execute_domain_challenge(opts, backend, &host_or_url).await
        }
        FappCliOp::DomainVerify {
            challenge_id,
            method,
        } => execute_domain_verify(opts, backend, &challenge_id, method.as_deref()).await,
        FappCliOp::Domains => execute_domains(opts, backend).await,
        FappCliOp::ReviewQueue { status } => {
            execute_review_queue(opts, backend, status.as_deref()).await
        }
        FappCliOp::ReviewDecision {
            app_id,
            decision,
            notes,
            reason_codes,
            version,
        } => {
            execute_review_decision(
                opts,
                backend,
                &app_id,
                &decision,
                notes.as_deref(),
                reason_codes,
                version.as_deref(),
            )
            .await
        }
        FappCliOp::Shortcuts { action } => execute_shortcuts(opts, backend, action).await,
        _ => Err(CliError::Execution(
            "Internal dispatch error: non-store FappCliOp routed to execute_app_store_op".into(),
        )),
    }
}

async fn execute_inspect_url(opts: &GlobalOptions, url: &str) -> Result<CliOutcome, CliError> {
    let report = inspect_website_url(url).await.map_err(map_web_inspect_err)?;
    let data = serde_json::to_value(&report).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| format_inspect_url_text(&report))
}

async fn execute_preflight(
    opts: &GlobalOptions,
    target: &str,
    allow_local_dev: bool,
    allow_community: bool,
) -> Result<CliOutcome, CliError> {
    let detected = detect_submission_target(target)?;
    let (analysis, target_label, packed_in_memory) = match detected {
        DetectedAppTarget::HostedUrl(raw_url) => {
            let inspection = inspect_website_url(&raw_url)
                .await
                .map_err(map_web_inspect_err)?;
            let analysis = run_preflight_hosted_url(&inspection.suggested_manifest, Some(&inspection))
                .map_err(|e| CliError::Validation(e.to_string()))?;
            (analysis, inspection.final_url, false)
        }
        DetectedAppTarget::ProjectDir(dir) => {
            let (ephemeral_sk, _) = generate_ed25519_keypair()
                .map_err(|e| CliError::Execution(format!("generate ephemeral preflight key: {e}")))?;
            let (bytes, _manifest) =
                pack_miniapp_project_for_store(&dir, &ephemeral_sk, Some("preflight-ephemeral"))
                    .map_err(map_submission_err)?;
            let policy = build_verification_policy(None, None, false, true)?;
            let analysis = run_preflight_fapp(&bytes, &policy)
                .map_err(|e| CliError::Validation(e.to_string()))?;
            (analysis, dir.display().to_string(), true)
        }
        DetectedAppTarget::FappFile(path) => {
            let bytes = fs::read(&path).map_err(|e| {
                CliError::Validation(format!("read package '{}': {e}", path.display()))
            })?;
            let hint = path.file_name().and_then(|n| n.to_str());
            let extracted = extract_standard_archive(&bytes, hint)
                .map_err(|e| CliError::Validation(e.to_string()))?;
            if extracted.had_integrity_or_signature {
                let policy =
                    build_verification_policy(None, None, allow_local_dev, allow_community)?;
                let analysis = run_preflight_fapp(&bytes, &policy)
                    .map_err(|e| CliError::Validation(e.to_string()))?;
                (analysis, path.display().to_string(), false)
            } else {
                let (ephemeral_sk, _) = generate_ed25519_keypair().map_err(|e| {
                    CliError::Execution(format!("generate ephemeral preflight key: {e}"))
                })?;
                let policy = build_verification_policy(None, None, false, true)?;
                let normalized = normalize_plugin_archive_for_store_publish(
                    &bytes,
                    hint,
                    Some((&ephemeral_sk, "preflight-ephemeral")),
                    &policy,
                )
                .map_err(|e| CliError::Validation(e.to_string()))?;
                let analysis = run_preflight_fapp(&normalized.canonical_zip_bytes, &policy)
                    .map_err(|e| CliError::Validation(e.to_string()))?;
                (analysis, path.display().to_string(), true)
            }
        }
    };

    let passed = analysis.report.passed;
    let exit_code = if passed { 0 } else { 2 };
    let data = json!({
        "target": target_label,
        "packedInMemory": packed_in_memory,
        "appId": analysis.manifest.id,
        "slug": analysis.manifest.slug,
        "name": analysis.manifest.name,
        "version": analysis.manifest.version,
        "distributionKind": analysis.report.distribution_kind,
        "passed": analysis.report.passed,
        "contentSha256": analysis.report.content_sha256,
        "reportHash": analysis.report.report_hash,
        "estimatedInputTokens": analysis.report.estimated_input_tokens,
        "estimatedOutputTokens": analysis.report.estimated_output_tokens,
        "blockers": analysis.report.blockers,
        "warnings": analysis.report.warnings,
        "inspectedFiles": analysis.report.inspected_files,
        "summary": analysis.report.summary,
    });
    let err_meta = (!passed).then(|| {
        (
            "preflight_failed",
            format!(
                "Stage-1 preflight failed with {} blocker(s); fix blockers before publishing.",
                analysis.report.blockers.len()
            ),
        )
    });
    render_store_outcome(opts, data, exit_code, err_meta, |_| {
        format_preflight_text(&analysis, &target_label, packed_in_memory)
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_publish(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    target: &str,
    overrides: WebsiteDraftOverrides,
    channel: Option<String>,
    source_rev_id: Option<String>,
    visibility: Option<String>,
    confirm_review_quota: bool,
    provider_overrides: CliReviewProviderOverrides,
    explicit_data_dir: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let normalized_channel = match channel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            if !matches!(lower.as_str(), "stable" | "beta") {
                return Err(CliError::Validation(format!(
                    "Invalid --channel '{raw}' (expected: stable or beta)"
                )));
            }
            Some(lower)
        }
        None => None,
    };
    let parsed_visibility = match visibility
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => ContentVisibility::parse(raw).ok_or_else(|| {
            CliError::Validation(format!(
                "Invalid --visibility '{raw}' (expected: public or private)"
            ))
        })?,
        None => ContentVisibility::Public,
    };
    let normalized_source_rev_id = source_rev_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // 1. Validate authentication BEFORE running pre-check so user quota is never wasted on 401.
    let token = backend.require_token()?.to_string();
    let server_url = backend.server_url().to_string();
    validate_server_http_url(&server_url)?;

    let data_dir = resolve_cli_data_dir(explicit_data_dir)?;
    let user_id = resolve_developer_user_id(opts, backend);
    let dev_key = load_developer_signing_key(explicit_data_dir.is_some(), &data_dir, &user_id)?;
    let service = open_submission_service(&data_dir)?;

    // 2. Auto-detect Track A (URL) vs Track B (.fapp file or project dir) and run Stage-1 Preflight.
    let detected = detect_submission_target(target)?;
    let mut inspection_opt: Option<WebsiteInspectionReport> = None;
    let mut fapp_bytes_opt: Option<Vec<u8>> = None;
    let mut fapp_policy_opt: Option<FappVerificationPolicy> = None;

    let draft: SubmissionDraft = match detected {
        DetectedAppTarget::HostedUrl(raw_url) => {
            let inspection = inspect_website_url(&raw_url)
                .await
                .map_err(map_web_inspect_err)?;
            let ov = (!is_empty_overrides(&overrides)).then_some(overrides);
            let d = service
                .prepare_website_draft(&inspection, ov)
                .map_err(map_submission_err)?;
            inspection_opt = Some(inspection);
            d
        }
        DetectedAppTarget::ProjectDir(dir) => {
            let (signed_bytes, _manifest) =
                pack_project_dir_for_store_with_overrides(&dir, &dev_key, &overrides)?;
            let policy = build_verification_policy(None, None, false, true)?;
            let d = service
                .prepare_fapp_draft(
                    &signed_bytes,
                    Some(dir),
                    None,
                    AppSourceTrack::SdkUploaded,
                    &policy,
                )
                .map_err(map_submission_err)?;
            fapp_bytes_opt = Some(signed_bytes);
            fapp_policy_opt = Some(policy);
            d
        }
        DetectedAppTarget::FappFile(path) => {
            let raw_bytes = fs::read(&path).map_err(|e| {
                CliError::Validation(format!("read package '{}': {e}", path.display()))
            })?;
            let store_policy = build_verification_policy(None, None, false, true)?;
            let signed_bytes =
                prepare_fapp_file_for_store(&raw_bytes, &store_policy, &dev_key, &overrides)?;
            let d = service
                .prepare_fapp_draft(
                    &signed_bytes,
                    None,
                    Some(path),
                    AppSourceTrack::SdkUploaded,
                    &store_policy,
                )
                .map_err(map_submission_err)?;
            fapp_bytes_opt = Some(signed_bytes);
            fapp_policy_opt = Some(store_policy);
            d
        }
    };

    // Abort BEFORE touching any AI quota if Stage-1 Preflight failed.
    if !draft.preflight_report.passed {
        let data = json!({
            "stage": "preflight",
            "draftId": draft.draft_id,
            "appId": draft.app_id,
            "slug": draft.slug,
            "distributionKind": draft.distribution_kind,
            "visibility": parsed_visibility.as_str(),
            "passed": false,
            "contentSha256": draft.content_sha256,
            "blockers": draft.preflight_report.blockers,
            "warnings": draft.preflight_report.warnings,
            "summary": draft.preflight_report.summary,
        });
        return render_store_outcome(
            opts,
            data,
            2,
            Some((
                "preflight_failed",
                format!(
                    "Stage-1 preflight blocked publish with {} blocker(s); 0 AI tokens spent.",
                    draft.preflight_report.blockers.len()
                ),
            )),
            |_| format_preflight_report_only(&draft.manifest, &draft.preflight_report),
        );
    }

    // Private visibility (`--visibility private`) bypasses client & server AI moderation with 0 tokens,
    // keeping Stage-1 manifest/SSRF/package safety checks intact.
    let (submit_req, review_provider, review_model, review_usage) = if parsed_visibility.is_private()
    {
        let req = build_private_submit_store_request(
            &draft,
            fapp_bytes_opt.as_deref(),
            normalized_source_rev_id,
            normalized_channel,
        )?;
        (
            req,
            "private_bypass".to_string(),
            "none".to_string(),
            ReviewTokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                total_tokens: 0,
            },
        )
    } else {
        // 3. Resolve local pre-check LLM provider for client attestation packaging (non-authoritative;
        //    authoritative public moderation ALWAYS runs server-side on Fabushi official subscription models).
        let provider_cfg = resolve_cli_review_provider(&provider_overrides)?;
        let driver = CliReviewAiDriver::new(provider_cfg.clone());

        // 4. Value-bound explicit user consent (ApprovalLedger ApproveOnce bound to draft_id + content_sha256 + rubric_version).
        let session_id = format!("cli-publish-{}", draft.draft_id);
        let challenge = service
            .issue_review_consent_request(&session_id, &draft.draft_id)
            .map_err(map_submission_err)?;

        confirm_local_review_quota(
            opts,
            confirm_review_quota,
            &provider_cfg,
            &challenge.draft_id,
            &challenge.content_sha256,
            challenge.estimated_input_tokens,
            challenge.estimated_output_tokens,
        )?;

        service
            .confirm_review_consent(&session_id, &draft.draft_id, &challenge.content_sha256)
            .map_err(map_submission_err)?;

        // 5. Execute isolated pre-submission verification & sign Ed25519 attestation.
        let reviewed = service
            .run_official_review_for_draft(
                &session_id,
                &draft.draft_id,
                &driver,
                dev_key.signing_key(),
                env!("CARGO_PKG_VERSION"),
                fapp_bytes_opt.as_deref(),
                fapp_policy_opt.as_ref(),
                inspection_opt.as_ref(),
            )
            .await
            .map_err(map_submission_err)?;

        let attestation = reviewed.attestation.clone().ok_or_else(|| {
            CliError::Execution(
                "Pre-submission verification completed without producing an attestation".into(),
            )
        })?;

        if attestation.verdict.decision != ReviewDecision::Approve {
            let data = json!({
                "stage": "aiReview",
                "published": false,
                "visibility": parsed_visibility.as_str(),
                "draftId": reviewed.draft_id,
                "appId": reviewed.app_id,
                "slug": reviewed.slug,
                "distributionKind": reviewed.distribution_kind,
                "providerName": attestation.provider_name,
                "modelId": attestation.model_id,
                "tokenUsage": attestation.token_usage,
                "verdict": attestation.verdict,
            });
            let msg = format!(
                "Pre-submission verification returned '{}' (overall score {}/100, {} blocking issue(s)); app was NOT submitted.",
                attestation.verdict.decision.as_str(),
                attestation.verdict.overall_score,
                attestation.verdict.blocking_issues.len()
            );
            return render_store_outcome(
                opts,
                data,
                1,
                Some(("review_not_approved", msg)),
                |_| {
                    format_review_rejection_text(
                        &reviewed.manifest.name,
                        &reviewed.app_id,
                        &attestation.provider_name,
                        &attestation.model_id,
                        &attestation.token_usage,
                        &attestation.verdict,
                    )
                },
            );
        }

        // 6. Retrieve verified kernel-persisted payload and build public submission request.
        let approved = service
            .get_approved_submission_payload(&reviewed.draft_id)
            .map_err(map_submission_err)?;
        let req = build_submit_store_request(
            &approved,
            fapp_bytes_opt.as_deref(),
            normalized_source_rev_id,
            normalized_channel,
            parsed_visibility,
        )?;
        (
            req,
            attestation.provider_name,
            attestation.model_id,
            attestation.token_usage,
        )
    };

    let http = HttpClient::new_with_timeout(
        server_url,
        Duration::from_secs(STORE_HTTP_TIMEOUT_SECS),
    );
    match http.submit_fapp_store_submission(&token, &submit_req).await {
        Ok(resp) => {
            let is_live_published = resp.status.eq_ignore_ascii_case("published");
            let final_status = if is_live_published {
                SubmissionStatus::Published
            } else if resp.status.eq_ignore_ascii_case("rejected")
                || resp.status.eq_ignore_ascii_case("server_rejected")
            {
                SubmissionStatus::ServerRejected
            } else if resp.status.eq_ignore_ascii_case("changes_requested") {
                SubmissionStatus::ReviewChangesRequested
            } else {
                SubmissionStatus::PendingAdminReview
            };
            let _ = service.mark_submission_outcome(
                &draft.draft_id,
                final_status,
                Some(resp.audit_id.clone()),
                None,
            );
            let moderation_authority = if parsed_visibility.is_private() {
                "private_bypass"
            } else {
                "server_official_ai_reviewer"
            };
            let data = json!({
                "submitted": true,
                "published": is_live_published,
                "autoPublished": is_live_published && parsed_visibility.is_public(),
                "privateExempt": is_live_published && parsed_visibility.is_private(),
                "visibility": parsed_visibility.as_str(),
                "moderationAuthority": moderation_authority,
                "draftId": draft.draft_id,
                "appId": resp.app_id,
                "slug": resp.slug,
                "version": resp.version,
                "distributionKind": resp.distribution_kind,
                "status": resp.status,
                "trustTier": resp.trust_tier,
                "contentSha256": resp.content_sha256,
                "reviewScore": resp.review_score,
                "rubricVersion": resp.rubric_version,
                "deepLink": resp.deep_link,
                "auditId": resp.audit_id,
                "publishedAt": resp.published_at,
                "message": resp.message,
                "reviewProvider": review_provider,
                "reviewModel": review_model,
                "reviewTokenUsage": review_usage,
            });
            render_store_outcome(opts, data, 0, None, |_| {
                format_publish_success_text(
                    &resp,
                    parsed_visibility,
                    &review_provider,
                    &review_model,
                    &review_usage,
                )
            })
        }
        Err(err) => {
            let _ = service.mark_submission_outcome(
                &draft.draft_id,
                SubmissionStatus::ServerRejected,
                None,
                Some(err.to_string()),
            );
            Err(map_store_http_err(err))
        }
    }
}

async fn execute_submissions(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
) -> Result<CliOutcome, CliError> {
    let token = backend.require_token()?;
    let server_url = backend.server_url();
    validate_server_http_url(server_url)?;
    let http = HttpClient::new_with_timeout(
        server_url.to_string(),
        Duration::from_secs(STORE_HTTP_TIMEOUT_SECS),
    );
    let resp = http
        .list_my_fapp_submissions(token)
        .await
        .map_err(map_store_http_err)?;
    let data = json!({
        "count": resp.items.len(),
        "items": resp.items,
    });
    render_store_outcome(opts, data, 0, None, |_| format_submissions_table(&resp))
}

async fn execute_unpublish(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    reason: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let token = backend.require_token()?;
    let server_url = backend.server_url();
    validate_server_http_url(server_url)?;
    let http = HttpClient::new_with_timeout(
        server_url.to_string(),
        Duration::from_secs(STORE_HTTP_TIMEOUT_SECS),
    );
    let resp = http
        .unpublish_fapp_app(token, app_id, reason)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| {
        format_manage_status_text("Unpublished", &resp)
    })
}

async fn execute_republish(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
) -> Result<CliOutcome, CliError> {
    let token = backend.require_token()?;
    let server_url = backend.server_url();
    validate_server_http_url(server_url)?;
    let http = HttpClient::new_with_timeout(
        server_url.to_string(),
        Duration::from_secs(STORE_HTTP_TIMEOUT_SECS),
    );
    let resp = http
        .republish_fapp_app(token, app_id)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| {
        format_manage_status_text("Republished", &resp)
    })
}

fn build_authenticated_store_client(
    backend: &FabushiBackendClient,
) -> Result<TelegramClient, CliError> {
    let token = backend.require_token()?.to_string();
    let server_url = backend.server_url().to_string();
    validate_server_http_url(&server_url)?;
    let cfg = ClientConfig {
        server_url,
        http_timeout_secs: STORE_HTTP_TIMEOUT_SECS,
        ..ClientConfig::default()
    };
    let client = TelegramClient::new(cfg);
    client.set_token(Some(token));
    Ok(client)
}

async fn execute_domain_challenge(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    host_or_url: &str,
) -> Result<CliOutcome, CliError> {
    let normalized_host = canonicalize_verifiable_domain(host_or_url)
        .map_err(|e| CliError::Validation(format!("Invalid verifiable domain '{host_or_url}': {e}")))?;
    let client = build_authenticated_store_client(backend)?;
    let resp = client
        .create_fapp_domain_challenge(&normalized_host)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| format_domain_challenge_text(&resp))
}

async fn execute_domain_verify(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    challenge_id: &str,
    method: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let canonical_method = match method.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match DomainVerificationMethod::parse(raw) {
            Some(m) => Some(m.as_str()),
            None => {
                return Err(CliError::Validation(format!(
                    "Invalid --method '{raw}' (expected: well_known_file, well_known_json, dns_txt, or html_meta)"
                )));
            }
        },
        None => None,
    };
    let client = build_authenticated_store_client(backend)?;
    let resp = client
        .verify_fapp_domain_challenge(challenge_id, canonical_method)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    let exit_code = if resp.verified { 0 } else { 1 };
    let err_meta = (!resp.verified).then(|| {
        (
            "domain_verification_failed",
            if resp.message.trim().is_empty() {
                "Domain ownership proof was not found.".to_string()
            } else {
                resp.message.clone()
            },
        )
    });
    render_store_outcome(opts, data, exit_code, err_meta, |_| {
        format_domain_verify_text(&resp)
    })
}

async fn execute_domains(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
) -> Result<CliOutcome, CliError> {
    let client = build_authenticated_store_client(backend)?;
    let resp = client
        .list_my_fapp_verified_domains()
        .await
        .map_err(map_store_http_err)?;
    let data = json!({
        "count": resp.domains.len(),
        "domains": resp.domains,
    });
    render_store_outcome(opts, data, 0, None, |_| format_verified_domains_table(&resp))
}

async fn execute_review_queue(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    status: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let client = build_authenticated_store_client(backend)?;
    let resp = client
        .list_fapp_admin_review_queue(status)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| format_review_queue_table(&resp))
}

#[allow(clippy::too_many_arguments)]
async fn execute_review_decision(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    app_id: &str,
    decision: &str,
    notes: Option<&str>,
    reason_codes: Vec<String>,
    version: Option<&str>,
) -> Result<CliOutcome, CliError> {
    let parsed_action = ModeratorDecisionAction::parse(decision).ok_or_else(|| {
        CliError::Validation(format!(
            "Invalid --decision '{decision}' (expected: approve|request_changes|reject|suspend|revoke)"
        ))
    })?;
    let client = build_authenticated_store_client(backend)?;
    let req = AdminReviewDecisionRequest {
        decision: parsed_action.as_str().to_string(),
        reason_codes,
        notes: notes
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        version: version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let resp = client
        .submit_fapp_admin_review_decision(app_id, &req)
        .await
        .map_err(map_store_http_err)?;
    let data = serde_json::to_value(&resp).map_err(|e| CliError::Execution(e.to_string()))?;
    render_store_outcome(opts, data, 0, None, |_| format_review_decision_text(&resp))
}

fn derive_default_shortcut_id(normalized_url: &str, host: &str) -> String {
    let host_slug: String = host
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(32)
        .collect();
    let digest = sha256_hex(normalized_url.as_bytes());
    let short_hash = &digest[..8];
    if host_slug.is_empty() {
        format!("sc-{short_hash}")
    } else {
        format!("sc-{host_slug}-{short_hash}")
    }
}

async fn execute_shortcuts(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    action: ShortcutsCliAction,
) -> Result<CliOutcome, CliError> {
    let client = build_authenticated_store_client(backend)?;
    match action {
        ShortcutsCliAction::List => {
            let resp = client
                .list_personal_web_shortcuts()
                .await
                .map_err(map_store_http_err)?;
            let data = json!({
                "count": resp.shortcuts.len(),
                "shortcuts": resp.shortcuts,
            });
            render_store_outcome(opts, data, 0, None, |_| format_shortcuts_table(&resp))
        }
        ShortcutsCliAction::Add {
            shortcut_id,
            url,
            title,
            icon_url,
            icon_emoji,
            category,
            description,
            pinned,
        } => {
            let norm = normalize_public_https_url(&url).map_err(map_web_inspect_err)?;
            let resolved_id = shortcut_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| derive_default_shortcut_id(&norm.normalized_url, &norm.host));
            let resolved_title = title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| norm.host.clone());
            let req = UpsertPersonalWebShortcutRequest {
                shortcut_id: Some(resolved_id.clone()),
                title: resolved_title,
                url: norm.normalized_url,
                icon_url: icon_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                icon_emoji: icon_emoji
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                category: category
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                description: description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                pinned: Some(pinned),
            };
            let dto = client
                .upsert_personal_web_shortcut(&resolved_id, &req)
                .await
                .map_err(map_store_http_err)?;
            let data = serde_json::to_value(&dto).map_err(|e| CliError::Execution(e.to_string()))?;
            render_store_outcome(opts, data, 0, None, |_| format_shortcut_saved_text(&dto))
        }
        ShortcutsCliAction::Remove { shortcut_id } => {
            let trimmed_id = shortcut_id.trim();
            client
                .delete_personal_web_shortcut(trimmed_id)
                .await
                .map_err(map_store_http_err)?;
            let data = json!({
                "deleted": true,
                "shortcutId": trimmed_id,
            });
            render_store_outcome(opts, data, 0, None, |_| {
                format!("Removed personal web shortcut '{trimmed_id}'.\n")
            })
        }
    }
}

fn confirm_local_review_quota(
    opts: &GlobalOptions,
    confirm_flag: bool,
    provider: &CliReviewProviderConfig,
    draft_id: &str,
    content_sha256: &str,
    est_in: u32,
    est_out: u32,
) -> Result<(), CliError> {
    let summary_line = format!(
        "Official Local AI Review ({OFFICIAL_REVIEW_RUBRIC_VERSION}): provider='{}' model='{}' est_tokens=~{est_in}in/~{est_out}out draft={draft_id} sha256={}",
        provider.provider_name,
        provider.model_id,
        &content_sha256[..content_sha256.len().min(16)]
    );

    if confirm_flag {
        if opts.output_format != Some(OutputFormat::Json) {
            eprintln!("[Fabushi] {summary_line} (confirmed via --confirm-review-quota)");
        }
        return Ok(());
    }

    if !is_interactive_tty(opts.non_interactive) {
        return Err(CliError::Forbidden(format!(
            "{summary_line}. Explicit AI review quota confirmation is required in non-interactive mode (pass --confirm-review-quota)."
        )));
    }

    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{summary_line}");
    let _ = write!(
        stderr,
        "Spend your local AI provider quota to run the Official Fabushi AI Review? [y/N]: "
    );
    let _ = stderr.flush();
    drop(stderr);

    let mut line = String::new();
    let stdin = io::stdin();
    let mut handle = stdin.lock();
    if handle.read_line(&mut line).is_err() {
        return Err(CliError::Forbidden(
            "Failed reading confirmation from stdin; aborting before spending AI quota.".into(),
        ));
    }
    let ans = line.trim().to_ascii_lowercase();
    if ans == "y" || ans == "yes" {
        Ok(())
    } else {
        Err(CliError::Forbidden(
            "Official AI Review cancelled by user before spending AI quota.".into(),
        ))
    }
}

fn pack_project_dir_for_store_with_overrides(
    project_dir: &Path,
    dev_key: &fabushi_harness::apps::DeveloperSigningKey,
    overrides: &WebsiteDraftOverrides,
) -> Result<(Vec<u8>, FabushiAppManifestV1), CliError> {
    if is_empty_overrides(overrides) {
        return pack_miniapp_project_for_store(
            project_dir,
            dev_key.signing_key(),
            Some(&dev_key.key_id),
        )
        .map_err(map_submission_err);
    }
    let raw = fs::read(project_dir.join(MANIFEST_PATH)).map_err(|e| {
        CliError::Validation(format!(
            "read '{}/{MANIFEST_PATH}': {e}",
            project_dir.display()
        ))
    })?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_slice(&raw)
        .map_err(|e| CliError::Validation(format!("invalid manifest.json: {e}")))?;
    apply_cli_overrides_to_manifest(&mut manifest, overrides);
    manifest.trust_tier = AppTrustTier::Community;
    manifest.distribution_kind = AppDistributionKind::FappBundle;
    manifest.network.allow_localhost = false;
    manifest.author.public_key_id = Some(dev_key.key_id.clone());
    validate_manifest(&manifest).map_err(|e| CliError::Validation(e.to_string()))?;

    let mut builder = FappPackageBuilder::new(manifest.clone())
        .map_err(|e| CliError::Validation(e.to_string()))?;
    builder
        .add_directory(project_dir)
        .map_err(|e| CliError::Validation(e.to_string()))?;
    let bytes = builder
        .build_signed(dev_key.signing_key(), &dev_key.key_id)
        .map_err(|e| CliError::Validation(e.to_string()))?;
    Ok((bytes, manifest))
}

fn prepare_fapp_file_for_store(
    raw_bytes: &[u8],
    store_policy: &FappVerificationPolicy,
    dev_key: &fabushi_harness::apps::DeveloperSigningKey,
    overrides: &WebsiteDraftOverrides,
) -> Result<Vec<u8>, CliError> {
    if is_empty_overrides(overrides) {
        if let Ok(verified) = inspect_and_verify_fapp(raw_bytes, store_policy) {
            if verified.manifest.trust_tier != AppTrustTier::LocalDev {
                return Ok(raw_bytes.to_vec());
            }
        }
    }

    let extracted = extract_standard_archive(raw_bytes, None)
        .map_err(|e| CliError::Validation(e.to_string()))?;
    let (mut manifest, files) = if extracted.had_integrity_or_signature {
        read_and_check_archive_for_signing(raw_bytes)?
    } else {
        let normalized = normalize_plugin_archive_for_store_publish(
            raw_bytes,
            None,
            Some((dev_key.signing_key(), dev_key.key_id.as_str())),
            store_policy,
        )
        .map_err(|e| CliError::Validation(e.to_string()))?;
        (normalized.verified.manifest, normalized.verified.files)
    };
    apply_cli_overrides_to_manifest(&mut manifest, overrides);
    manifest.trust_tier = AppTrustTier::Community;
    manifest.distribution_kind = AppDistributionKind::FappBundle;
    manifest.network.allow_localhost = false;
    manifest.author.public_key_id = Some(dev_key.key_id.clone());
    validate_manifest(&manifest).map_err(|e| CliError::Validation(e.to_string()))?;

    let mut builder = FappPackageBuilder::new(manifest)
        .map_err(|e| CliError::Validation(e.to_string()))?;
    for (rel_path, data) in files {
        if matches!(
            rel_path.as_str(),
            MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
        ) {
            continue;
        }
        builder
            .add_file(&rel_path, data)
            .map_err(|e| CliError::Validation(e.to_string()))?;
    }
    builder
        .build_signed(dev_key.signing_key(), &dev_key.key_id)
        .map_err(|e| CliError::Validation(e.to_string()))
}

fn is_empty_overrides(ov: &WebsiteDraftOverrides) -> bool {
    ov.name.is_none()
        && ov.description.is_none()
        && ov.category.is_none()
        && ov.tagline.is_none()
        && ov.tags.is_none()
        && ov.privacy_disclosure.is_none()
        && ov.release_notes.is_none()
}

fn apply_cli_overrides_to_manifest(
    manifest: &mut FabushiAppManifestV1,
    ov: &WebsiteDraftOverrides,
) {
    if let Some(name) = ov.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        manifest.name = name.to_string();
    }
    if let Some(desc) = ov
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.description = desc.to_string();
    }
    if let Some(cat) = ov
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        manifest.category = cat.to_ascii_lowercase();
    }
    if ov.tagline.is_some()
        || ov.tags.is_some()
        || ov.privacy_disclosure.is_some()
        || ov.release_notes.is_some()
    {
        let listing = manifest
            .listing
            .get_or_insert_with(AppStoreListingSpec::default);
        if let Some(ref tagline) = ov.tagline {
            let t = tagline.trim().to_string();
            listing.tagline = (!t.is_empty()).then_some(t);
        }
        if let Some(ref tags) = ov.tags {
            listing.tags = tags.clone();
        }
        if let Some(ref privacy) = ov.privacy_disclosure {
            let p = privacy.trim().to_string();
            listing.privacy_disclosure = (!p.is_empty()).then_some(p);
        }
        if let Some(ref notes) = ov.release_notes {
            let n = notes.trim().to_string();
            listing.release_notes = (!n.is_empty()).then_some(n);
        }
    }
}

fn build_submit_store_request(
    approved: &fabushi_harness::apps::ApprovedSubmissionPayload,
    fapp_bytes: Option<&[u8]>,
    source_rev_id: Option<String>,
    channel: Option<String>,
    visibility: ContentVisibility,
) -> Result<SubmitStoreAppRequest, CliError> {
    let manifest: ProtoFabushiAppManifestV1 = serde_json::from_value(
        serde_json::to_value(&approved.manifest)
            .map_err(|e| CliError::Execution(format!("encode manifest DTO: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode manifest DTO: {e}")))?;
    let preflight_report: PreflightReportDto = serde_json::from_value(
        serde_json::to_value(&approved.preflight_report)
            .map_err(|e| CliError::Execution(format!("encode preflight DTO: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode preflight DTO: {e}")))?;
    let review_attestation: LocalAiReviewAttestationDto = serde_json::from_value(
        serde_json::to_value(&approved.attestation)
            .map_err(|e| CliError::Execution(format!("encode attestation DTO: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode attestation DTO: {e}")))?;
    let distribution_kind: ProtoAppDistributionKind = serde_json::from_value(
        serde_json::to_value(approved.distribution_kind)
            .map_err(|e| CliError::Execution(format!("encode distributionKind: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode distributionKind: {e}")))?;
    let source_track: ProtoAppSourceTrack = serde_json::from_value(
        serde_json::to_value(approved.source_track)
            .map_err(|e| CliError::Execution(format!("encode sourceTrack: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode sourceTrack: {e}")))?;

    let fapp_package_base64 = fapp_bytes
        .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));

    Ok(SubmitStoreAppRequest {
        distribution_kind,
        manifest,
        fapp_package_base64,
        preflight_report,
        review_attestation,
        source_track,
        source_rev_id,
        channel,
        upgrade_diff_summary: None,
        visibility,
    })
}

fn build_private_submit_store_request(
    draft: &SubmissionDraft,
    fapp_bytes: Option<&[u8]>,
    source_rev_id: Option<String>,
    channel: Option<String>,
) -> Result<SubmitStoreAppRequest, CliError> {
    let manifest: ProtoFabushiAppManifestV1 = serde_json::from_value(
        serde_json::to_value(&draft.manifest)
            .map_err(|e| CliError::Execution(format!("encode manifest DTO: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode manifest DTO: {e}")))?;
    let preflight_report: PreflightReportDto = serde_json::from_value(
        serde_json::to_value(&draft.preflight_report)
            .map_err(|e| CliError::Execution(format!("encode preflight DTO: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode preflight DTO: {e}")))?;
    let distribution_kind: ProtoAppDistributionKind = serde_json::from_value(
        serde_json::to_value(draft.distribution_kind)
            .map_err(|e| CliError::Execution(format!("encode distributionKind: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode distributionKind: {e}")))?;
    let source_track: ProtoAppSourceTrack = serde_json::from_value(
        serde_json::to_value(draft.source_track)
            .map_err(|e| CliError::Execution(format!("encode sourceTrack: {e}")))?,
    )
    .map_err(|e| CliError::Execution(format!("decode sourceTrack: {e}")))?;

    let fapp_package_base64 =
        fapp_bytes.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));

    let review_attestation = LocalAiReviewAttestationDto {
        rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
        rubric_prompt_sha256: String::new(),
        content_sha256: draft.content_sha256.clone(),
        provider_name: "private_bypass".to_string(),
        model_id: "private_bypass".to_string(),
        token_usage: ReviewTokenUsageDto::default(),
        stage1_report_hash: draft.preflight_report.report_hash.clone(),
        verdict: ReviewVerdictDto {
            decision: ReviewDecisionDto::Approve,
            rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
            content_sha256: draft.content_sha256.clone(),
            dimensions: ReviewDimensionScoresDto::default(),
            overall_score: 0,
            blocking_issues: Vec::new(),
            warnings: Vec::new(),
            summary: "Private owner-only submission (AI review bypassed; 0 AI tokens spent)."
                .to_string(),
            fix_hints: Vec::new(),
        },
        reviewed_at: now_timestamp(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        publisher_public_key_hex: String::new(),
        attestation_signature_hex: String::new(),
    };

    Ok(SubmitStoreAppRequest {
        distribution_kind,
        manifest,
        fapp_package_base64,
        preflight_report,
        review_attestation,
        source_track,
        source_rev_id,
        channel,
        upgrade_diff_summary: None,
        visibility: ContentVisibility::Private,
    })
}

pub(crate) fn validate_server_http_url(raw: &str) -> Result<(), CliError> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.len() <= "http://".len()
    {
        return Err(CliError::Validation(format!(
            "Invalid server URL '{raw}' (expected http:// or https:// URL; pass --server-url or set FABUSHI_SERVER_URL)"
        )));
    }
    Ok(())
}

pub(crate) fn resolve_cli_data_dir(explicit: Option<&str>) -> Result<PathBuf, CliError> {
    if let Some(dir) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(resolved) = BrandEnvResolver::resolve("DATA_DIR") {
        let trimmed = resolved.value.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Some(paths) = BrandConfigPaths::detect() {
        return Ok(paths.primary_config_dir().to_path_buf());
    }
    Ok(std::env::temp_dir().join(".fabushi"))
}

pub(crate) fn resolve_developer_user_id(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
) -> String {
    if let Some(uid) = opts.user_id {
        return format!("u{uid}");
    }
    if let Some(sess) = backend.saved_session() {
        if let Some(uid) = sess.user_id {
            return format!("u{uid}");
        }
        if let Some(ref uname) = sess.username {
            let trimmed = uname.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(env_uid) = non_empty_env(&["FABUSHI_USER_ID"]) {
        return env_uid;
    }
    "cli-default".to_string()
}

fn load_developer_signing_key(
    isolated_data_dir: bool,
    data_dir: &Path,
    user_id: &str,
) -> Result<DeveloperSigningKey, CliError> {
    if let Some(env_hex) = non_empty_env(&["FABUSHI_DEV_SIGNING_KEY_HEX", "FABUSHI_DEV_SIGNING_KEY"])
    {
        let sk = signing_key_from_hex(&env_hex).map_err(|e| {
            CliError::Validation(format!(
                "Invalid FABUSHI_DEV_SIGNING_KEY_HEX / FABUSHI_DEV_SIGNING_KEY: {e}"
            ))
        })?;
        return Ok(DeveloperSigningKey::from_signing_key(sk));
    }
    let store = if isolated_data_dir {
        DeveloperSigningKeyStore::with_isolated_keyfile_dir(data_dir.join("keys"))
    } else {
        DeveloperSigningKeyStore::open_default()
            .map_err(|e| CliError::Execution(format!("open developer signing key store: {e}")))?
    };
    store
        .load_or_create_signing_key(user_id)
        .map_err(|e| CliError::Execution(format!("load developer signing key: {e}")))
}

fn open_submission_service(data_dir: &Path) -> Result<SubmissionService, CliError> {
    fs::create_dir_all(data_dir).map_err(|e| {
        CliError::Execution(format!(
            "create Fabushi data directory '{}': {e}",
            data_dir.display()
        ))
    })?;
    let db_path = data_dir.join(STATE_DB_FILENAME);
    let db = Arc::new(FabushiStateDb::open(&db_path).map_err(|e| {
        CliError::Execution(format!(
            "open FabushiStateDb at '{}': {e}",
            db_path.display()
        ))
    })?);
    let approvals = Arc::new(ApprovalLedger::new());
    Ok(SubmissionService::new(db, approvals))
}

fn map_web_inspect_err(err: WebInspectError) -> CliError {
    match err {
        WebInspectError::Http(e) => CliError::Http(e.to_string()),
        other => CliError::Validation(other.to_string()),
    }
}

fn map_submission_err(err: SubmissionError) -> CliError {
    match err {
        SubmissionError::InvalidInput(_)
        | SubmissionError::WorkspaceConfinement(_)
        | SubmissionError::Manifest(_)
        | SubmissionError::Package(_)
        | SubmissionError::Preflight(_) => CliError::Validation(err.to_string()),
        SubmissionError::ConsentRequired { .. } | SubmissionError::NotApproved { .. } => {
            CliError::Forbidden(err.to_string())
        }
        SubmissionError::Reviewer(ReviewerError::ProviderUnavailable(m)) => {
            CliError::Validation(m)
        }
        SubmissionError::Reviewer(ref rev_err) => {
            CliError::Execution(format_reviewer_error_friendly(rev_err))
        }
        other => CliError::Execution(other.to_string()),
    }
}

pub(crate) fn map_store_http_err(err: HttpClientError) -> CliError {
    match err {
        HttpClientError::Unauthorized(msg) => CliError::Unauthorized(msg),
        HttpClientError::Conflict(msg) => CliError::ServerError {
            status: 409,
            body: json!({ "error": "conflict", "message": msg }),
        },
        HttpClientError::Api { status: 401, message } => CliError::Unauthorized(message),
        HttpClientError::Api { status: 403, message } => CliError::Forbidden(message),
        HttpClientError::Api { status, message } => CliError::ServerError {
            status,
            body: json!({ "error": "api_error", "message": message }),
        },
        HttpClientError::Network(e) => CliError::Http(e.to_string()),
        HttpClientError::Proxy(msg) => CliError::Http(format!("Proxy error: {msg}")),
        HttpClientError::Serialization(e) => {
            CliError::Execution(format!("Failed decoding App Store response JSON: {e}"))
        }
    }
}

pub(crate) fn render_store_outcome(
    opts: &GlobalOptions,
    data: Value,
    exit_code: i32,
    err_meta: Option<(&str, String)>,
    text_fn: impl FnOnce(&Value) -> String,
) -> Result<CliOutcome, CliError> {
    let stdout = if opts.output_format == Some(OutputFormat::Json) {
        let envelope = if exit_code == 0 {
            ok_envelope(data)
        } else {
            let (code, message) = err_meta.unwrap_or(("failed", "Command failed".to_string()));
            json!({
                "success": false,
                "data": data,
                "error": { "code": code, "message": message },
                "timestamp": now_timestamp(),
            })
        };
        format_json(&envelope, opts.pretty)?
    } else {
        text_fn(&data)
    };
    Ok(CliOutcome::with_exit_code(stdout, exit_code))
}

fn format_inspect_url_text(r: &WebsiteInspectionReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Website Inspection Report");
    let _ = writeln!(out, "  Requested URL   : {}", r.requested_url);
    let _ = writeln!(out, "  Normalized URL  : {}", r.normalized_url);
    let _ = writeln!(out, "  Final URL       : {}", r.final_url);
    let _ = writeln!(out, "  Canonical Origin: {}", r.final_origin);
    let _ = writeln!(
        out,
        "  Allowed Origins : {}",
        r.allowed_nav_origins.join(", ")
    );
    let _ = writeln!(out, "  HTTP Status     : {}", r.http_status);
    let _ = writeln!(out, "  Suggested App ID: {}", r.suggested_app_id);
    let _ = writeln!(out, "  Suggested Slug  : {}", r.suggested_slug);
    let _ = writeln!(out, "  Title           : {}", r.title);
    let _ = writeln!(out, "  Description     : {}", r.description);
    if let Some(ref icon) = r.icon_url {
        let _ = writeln!(out, "  Icon URL        : {icon}");
    }
    if let Some(ref cover) = r.cover_image_url {
        let _ = writeln!(out, "  Cover Image URL : {cover}");
    }
    if let Some(ref color) = r.theme_color {
        let _ = writeln!(out, "  Theme Color     : {color}");
    }
    let _ = writeln!(
        out,
        "  Embeddability   : xfo={}, csp={}, nativeWebView={}, responsive={}",
        r.embeddability.x_frame_options.as_deref().unwrap_or("none"),
        r.embeddability
            .csp_frame_ancestors
            .as_deref()
            .unwrap_or("none"),
        r.embeddability.prefers_native_webview,
        r.embeddability.viewport_responsive
    );
    let _ = writeln!(out, "  Attribution     : {}", r.attribution_text);
    out
}

fn format_findings_list(out: &mut String, heading: &str, findings: &[PreflightFinding]) {
    if findings.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{heading} ({}):", findings.len());
    for f in findings {
        let path_part = f
            .path
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        let _ = writeln!(out, "  - [{}]{} {}", f.code, path_part, f.message);
        if let Some(ref hint) = f.fix_hint {
            let _ = writeln!(out, "      fix: {hint}");
        }
    }
}

fn format_preflight_text(
    analysis: &PreflightAnalysis,
    target_label: &str,
    packed_in_memory: bool,
) -> String {
    let mut out = String::new();
    let status = if analysis.report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "Stage-1 Preflight: {status}");
    let _ = writeln!(out, "  Target          : {target_label}");
    if packed_in_memory {
        let _ = writeln!(out, "  Source Mode     : local project directory (packed Community in memory for store preflight)");
    }
    let _ = writeln!(
        out,
        "  App             : {} ({} v{})",
        analysis.manifest.name, analysis.manifest.id, analysis.manifest.version
    );
    let _ = writeln!(
        out,
        "  Distribution    : {}",
        analysis.report.distribution_kind.as_str()
    );
    let _ = writeln!(out, "  Content SHA-256 : {}", analysis.report.content_sha256);
    let _ = writeln!(
        out,
        "  Est. AI Tokens  : ~{} input / ~{} output (Stage-1 cost: 0 tokens)",
        analysis.report.estimated_input_tokens, analysis.report.estimated_output_tokens
    );
    let _ = writeln!(
        out,
        "  Findings        : {} blocker(s), {} warning(s), {} file(s) inspected",
        analysis.report.blockers.len(),
        analysis.report.warnings.len(),
        analysis.report.inspected_files.len()
    );
    format_findings_list(&mut out, "Blockers", &analysis.report.blockers);
    format_findings_list(&mut out, "Warnings", &analysis.report.warnings);
    out
}

fn format_preflight_report_only(
    manifest: &FabushiAppManifestV1,
    report: &PreflightReport,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Stage-1 Preflight: FAIL (0 AI tokens spent)");
    let _ = writeln!(out, "  App             : {} ({})", manifest.name, manifest.id);
    let _ = writeln!(out, "  Content SHA-256 : {}", report.content_sha256);
    format_findings_list(&mut out, "Blockers", &report.blockers);
    format_findings_list(&mut out, "Warnings", &report.warnings);
    out
}

fn format_review_rejection_text(
    app_name: &str,
    app_id: &str,
    provider_name: &str,
    model_id: &str,
    usage: &ReviewTokenUsage,
    verdict: &ReviewVerdict,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Official AI Review Result: {} (NOT PUBLISHED)",
        verdict.decision.as_str().to_uppercase()
    );
    let _ = writeln!(out, "  App             : {app_name} ({app_id})");
    let _ = writeln!(out, "  Reviewer Model  : {provider_name} / {model_id}");
    let _ = writeln!(
        out,
        "  Token Usage     : {} input / {} output ({} total)",
        usage.input_tokens, usage.output_tokens, usage.total_tokens
    );
    let _ = writeln!(out, "  Overall Score   : {}/100", verdict.overall_score);
    let d = &verdict.dimensions;
    let _ = writeln!(out, "\n6-Dimension Scorecard:");
    let _ = writeln!(out, "  securityMalware            : {:>3}/100 (min 80)", d.security_malware);
    let _ = writeln!(out, "  privacyPermissions         : {:>3}/100 (min 75)", d.privacy_permissions);
    let _ = writeln!(out, "  contentLegalSafety         : {:>3}/100 (min 80)", d.content_legal_safety);
    let _ = writeln!(
        out,
        "  functionalityRenderability : {:>3}/100",
        d.functionality_renderability
    );
    let _ = writeln!(
        out,
        "  metadataStoreQuality       : {:>3}/100",
        d.metadata_store_quality
    );
    let _ = writeln!(out, "  urlWebSafety               : {:>3}/100", d.url_web_safety);
    if !verdict.summary.trim().is_empty() {
        let _ = writeln!(out, "\nSummary:\n  {}", verdict.summary.trim());
    }
    if !verdict.blocking_issues.is_empty() {
        let _ = writeln!(out, "\nBlocking Issues ({}):", verdict.blocking_issues.len());
        for issue in &verdict.blocking_issues {
            let path_part = issue
                .path
                .as_deref()
                .map(|p| format!(" [{p}]"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - [{} / {}]{} {}",
                issue.dimension, issue.code, path_part, issue.message
            );
            if let Some(ref hint) = issue.fix_hint {
                let _ = writeln!(out, "      fix: {hint}");
            }
        }
    }
    if !verdict.fix_hints.is_empty() {
        let _ = writeln!(out, "\nFix Hints:");
        for hint in &verdict.fix_hints {
            let _ = writeln!(out, "  * {hint}");
        }
    }
    out
}

fn format_publish_success_text(
    resp: &SubmitStoreAppResponse,
    visibility: ContentVisibility,
    provider_name: &str,
    model_id: &str,
    usage: &ReviewTokenUsage,
) -> String {
    let mut out = String::new();
    let heading = if resp.status.eq_ignore_ascii_case("published") {
        if visibility.is_private() {
            "Fabushi App Store Private Submission Saved (仅自己可见 · 免审核)"
        } else {
            "Fabushi App Store Submission Approved & Auto-Published (官方 AI 审核通过 · 自动上架)"
        }
    } else {
        "Fabushi App Store Submission Recorded"
    };
    let _ = writeln!(out, "{heading}");
    let _ = writeln!(out, "  App ID          : {}", resp.app_id);
    let _ = writeln!(out, "  Slug            : {}", resp.slug);
    let _ = writeln!(out, "  Version         : {}", resp.version);
    let _ = writeln!(out, "  Distribution    : {}", resp.distribution_kind.as_str());
    let _ = writeln!(out, "  Visibility      : {}", visibility.as_str());
    let _ = writeln!(out, "  Status          : {}", resp.status);
    let _ = writeln!(
        out,
        "  AI Review Score : {}/100 ({})",
        resp.review_score, resp.rubric_version
    );
    let _ = writeln!(
        out,
        "  Moderation Mode : {}",
        if visibility.is_private() {
            "Private bypass (owner-only, zero moderation quota)"
        } else {
            "Server-side Official AI Reviewer (official subscription designated model)"
        }
    );
    let _ = writeln!(out, "  Deep Link       : {}", resp.deep_link);
    let _ = writeln!(out, "  Audit ID        : {}", resp.audit_id);
    if visibility.is_private() {
        let _ = writeln!(
            out,
            "  Local Pre-Check : Skipped (private visibility — 0 AI tokens)"
        );
    } else {
        let _ = writeln!(
            out,
            "  Local Pre-Check : {provider_name} / {model_id} ({} tokens, non-authoritative)",
            usage.total_tokens
        );
    }
    if !resp.message.trim().is_empty() {
        let _ = writeln!(out, "  Message         : {}", resp.message.trim());
    }
    out
}

fn format_submissions_table(resp: &MyAppSubmissionsResponse) -> String {
    if resp.items.is_empty() {
        return "No MiniApp store submissions found.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<8} {:<11} {:<9} {:<16} {:<6} {:<8} NAME",
        "APP_ID", "VERSION", "KIND", "VIS", "STATUS", "SCORE", "INSTALLS"
    );
    let _ = writeln!(out, "{}", "-".repeat(110));
    for item in &resp.items {
        let score = item
            .review_score
            .map(|s| format!("{s}/100"))
            .unwrap_or_else(|| "-".to_string());
        let _ = writeln!(
            out,
            "{:<32} {:<8} {:<11} {:<9} {:<16} {:<6} {:<8} {}",
            item.app_id,
            item.version,
            item.distribution_kind.as_str(),
            item.visibility.as_str(),
            item.status,
            score,
            item.install_count,
            item.name
        );
    }
    out
}

fn format_manage_status_text(action: &str, resp: &ManageSubmissionStatusResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{action} MiniApp: {}", resp.app_id);
    let _ = writeln!(out, "  Status : {}", resp.status);
    if !resp.message.trim().is_empty() {
        let _ = writeln!(out, "  Message: {}", resp.message.trim());
    }
    out
}

fn format_domain_challenge_text(chg: &DomainChallengeDto) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Domain Ownership Verification Challenge");
    let _ = writeln!(out, "  Challenge ID    : {}", chg.challenge_id);
    let _ = writeln!(out, "  Domain          : {}", chg.normalized_host);
    let _ = writeln!(out, "  Status          : {}", chg.status);
    let _ = writeln!(out, "  Token           : {}", chg.token);
    let _ = writeln!(out, "  Expires At      : {}", chg.expires_at);
    let _ = writeln!(out, "\nChoose ONE proof method:");
    let _ = writeln!(
        out,
        "  1. .well-known file : {}",
        chg.instructions.well_known_txt_url
    );
    let _ = writeln!(
        out,
        "     (or JSON)        : {}",
        chg.instructions.well_known_json_url
    );
    let _ = writeln!(
        out,
        "  2. DNS TXT record   : {} (or apex {})",
        chg.instructions.dns_txt_host, chg.instructions.dns_txt_apex_host
    );
    let _ = writeln!(
        out,
        "  3. HTML <head> meta : {}",
        chg.instructions.html_meta_tag
    );
    let _ = writeln!(
        out,
        "\nThen run: fabushi app domain-verify {}",
        chg.challenge_id
    );
    out
}

fn format_domain_verify_text(resp: &VerifyDomainChallengeResponse) -> String {
    let mut out = String::new();
    let badge = if resp.verified { "VERIFIED" } else { "NOT VERIFIED" };
    let _ = writeln!(out, "Domain Ownership Verification: {badge}");
    let _ = writeln!(out, "  Challenge ID    : {}", resp.challenge_id);
    let _ = writeln!(out, "  Domain          : {}", resp.normalized_host);
    let _ = writeln!(out, "  Method          : {}", resp.method);
    let _ = writeln!(out, "  Probe Target    : {}", resp.probe_target);
    if !resp.verified_at.trim().is_empty() {
        let _ = writeln!(out, "  Verified At     : {}", resp.verified_at);
    }
    if !resp.reverify_due_at.trim().is_empty() {
        let _ = writeln!(out, "  Reverify Due At : {}", resp.reverify_due_at);
    }
    if !resp.resolved_ips.is_empty() {
        let _ = writeln!(out, "  Resolved IPs    : {}", resp.resolved_ips.join(", "));
    }
    if !resp.message.trim().is_empty() {
        let _ = writeln!(out, "  Message         : {}", resp.message.trim());
    }
    out
}

fn format_verified_domains_table(resp: &MyVerifiedDomainsResponse) -> String {
    if resp.domains.is_empty() {
        return "No verified domains found.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<16} {:<10} {:<24} REVERIFY_DUE",
        "DOMAIN", "METHOD", "STATUS", "VERIFIED_AT"
    );
    let _ = writeln!(out, "{}", "-".repeat(108));
    for d in &resp.domains {
        let _ = writeln!(
            out,
            "{:<32} {:<16} {:<10} {:<24} {}",
            d.normalized_host, d.method, d.status, d.verified_at, d.reverify_due_at
        );
    }
    out
}

fn format_review_queue_table(resp: &AdminReviewQueueResponse) -> String {
    if resp.items.is_empty() {
        return "Review queue is empty.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<8} {:<22} {:<10} {:<8} {:<16} NAME",
        "APP_ID", "VERSION", "STATUS", "DOMAIN", "AI_SCORE", "PUBLISHER"
    );
    let _ = writeln!(out, "{}", "-".repeat(118));
    for item in &resp.items {
        let domain_flag = if item.domain_verified {
            "verified"
        } else {
            "unverified"
        };
        let ai_score = item
            .ai_advisory_score
            .map(|s| format!("{s}/100"))
            .unwrap_or_else(|| "-".to_string());
        let publisher = item
            .publisher_username
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|u| format!("@{u}"))
            .unwrap_or_else(|| format!("u{}", item.publisher_user_id));
        let _ = writeln!(
            out,
            "{:<32} {:<8} {:<22} {:<10} {:<8} {:<16} {}",
            item.app_id, item.version, item.status, domain_flag, ai_score, publisher, item.name
        );
    }
    out
}

fn format_review_decision_text(resp: &AdminReviewDecisionResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Moderator Review Decision Recorded");
    let _ = writeln!(out, "  App ID          : {}", resp.app_id);
    let _ = writeln!(out, "  Version         : {}", resp.version);
    let _ = writeln!(
        out,
        "  Transition      : {} -> {}",
        resp.previous_status, resp.status
    );
    let _ = writeln!(out, "  Reviewed By     : user #{}", resp.reviewed_by_user_id);
    let _ = writeln!(out, "  Reviewed At     : {}", resp.reviewed_at);
    let _ = writeln!(out, "  Audit ID        : {}", resp.audit_id);
    if !resp.message.trim().is_empty() {
        let _ = writeln!(out, "  Message         : {}", resp.message.trim());
    }
    out
}

fn format_shortcuts_table(resp: &PersonalWebShortcutsResponse) -> String {
    if resp.shortcuts.is_empty() {
        return "No personal web shortcuts saved.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<28} {:<6} {:<24} URL",
        "SHORTCUT_ID", "PIN", "TITLE"
    );
    let _ = writeln!(out, "{}", "-".repeat(96));
    for sc in &resp.shortcuts {
        let pin = if sc.pinned { "yes" } else { "no" };
        let _ = writeln!(
            out,
            "{:<28} {:<6} {:<24} {}",
            sc.shortcut_id, pin, sc.title, sc.url
        );
    }
    out
}

fn format_shortcut_saved_text(sc: &PersonalWebShortcutDto) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Saved Personal Web Shortcut (private — never enters public store)");
    let _ = writeln!(out, "  Shortcut ID     : {}", sc.shortcut_id);
    let _ = writeln!(out, "  Title           : {}", sc.title);
    let _ = writeln!(out, "  URL             : {}", sc.url);
    let _ = writeln!(out, "  Origin          : {}", sc.canonical_origin);
    let _ = writeln!(out, "  Pinned          : {}", sc.pinned);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_parser::parse_args;
    use crate::registry::{build_default_registry, default_cli_schema};
    use crate::unified_parser::{AppOp, UnifiedCommand};
    use fabushi_harness::apps::{
        DeveloperSigningKeyStore, build_hosted_web_manifest_from_metadata, parse_html_metadata,
        verify_review_attestation,
    };

    #[test]
    fn detect_submission_target_handles_urls_bare_domains_dirs_and_fapp_files() {
        assert_eq!(
            detect_submission_target("sarvakosa.com").unwrap(),
            DetectedAppTarget::HostedUrl("sarvakosa.com".to_string())
        );
        assert_eq!(
            detect_submission_target("https://sarvakosa.com/dict").unwrap(),
            DetectedAppTarget::HostedUrl("https://sarvakosa.com/dict".to_string())
        );
        assert_eq!(
            detect_submission_target("http://127.0.0.1:8080").unwrap(),
            DetectedAppTarget::HostedUrl("http://127.0.0.1:8080".to_string())
        );
        assert!(detect_submission_target("./does-not-exist.fapp").is_err());
        assert!(detect_submission_target("   ").is_err());

        let td = tempfile::tempdir().expect("tempdir");
        assert!(detect_submission_target(td.path().to_str().unwrap()).is_err());
        fs::write(td.path().join(MANIFEST_PATH), "{}").unwrap();
        assert_eq!(
            detect_submission_target(td.path().to_str().unwrap()).unwrap(),
            DetectedAppTarget::ProjectDir(td.path().to_path_buf())
        );

        let fapp_file = td.path().join("demo.fapp");
        fs::write(&fapp_file, b"PK").unwrap();
        assert_eq!(
            detect_submission_target(fapp_file.to_str().unwrap()).unwrap(),
            DetectedAppTarget::FappFile(fapp_file)
        );
    }

    #[test]
    fn parse_all_new_app_store_subcommands() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let p1 = parse_args(
            &to_args(&["app", "inspect-url", "sarvakosa.com", "--json"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert_eq!(p1.options.output_format, Some(OutputFormat::Json));
        assert!(matches!(
            p1.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::InspectUrl { ref url })
            }) if url == "sarvakosa.com"
        ));

        let p2 = parse_args(
            &to_args(&["app", "preflight", "sarvakosa.com", "--json"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p2.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Preflight { ref target, .. })
            }) if target == "sarvakosa.com"
        ));

        let p3 = parse_args(
            &to_args(&[
                "app",
                "publish",
                "sarvakosa.com",
                "--name",
                "Sarvakosa",
                "--description",
                "Comprehensive Sanskrit dictionary and reference site.",
                "--category",
                "reference",
                "--tags",
                "sanskrit, dictionary, sanskrit",
                "--tagline",
                "Sanskrit reference",
                "--confirm-review-quota",
                "--server-url",
                "https://api.fabushi.example",
                "--token",
                "tok-123",
                "--json",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert_eq!(p3.options.server_url, "https://api.fabushi.example");
        assert_eq!(p3.options.token.as_deref(), Some("tok-123"));
        assert!(matches!(
            p3.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Publish {
                    ref target,
                    name: Some(ref n),
                    tags: Some(ref t),
                    confirm_review_quota: true,
                    ..
                })
            }) if target == "sarvakosa.com" && n == "Sarvakosa" && t == &vec!["sanskrit".to_string(), "dictionary".to_string()]
        ));

        let p4 = parse_args(
            &to_args(&["app", "submissions", "--json"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p4.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Submissions)
            })
        ));

        let p5 = parse_args(
            &to_args(&[
                "app",
                "unpublish",
                "web.thirdparty.com.sarvakosa",
                "--reason",
                "maintenance",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p5.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Unpublish { ref app_id, reason: Some(ref r) })
            }) if app_id == "web.thirdparty.com.sarvakosa" && r == "maintenance"
        ));

        let p6 = parse_args(
            &to_args(&["app", "republish", "web.thirdparty.com.sarvakosa"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p6.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Republish { ref app_id })
            }) if app_id == "web.thirdparty.com.sarvakosa"
        ));
    }

    #[test]
    fn endpoint_url_normalization_handles_v1_and_full_paths() {
        assert_eq!(
            resolve_chat_completions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_completions_url("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_completions_url("https://proxy.example/v1/chat/completions"),
            "https://proxy.example/v1/chat/completions"
        );
        assert_eq!(
            resolve_responses_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/responses"
        );
    }

    #[tokio::test]
    async fn track_a_hosted_url_submission_dto_roundtrip_with_verified_attestation() {
        struct ApproveMockDriver;
        #[async_trait]
        impl AppReviewAiDriver for ApproveMockDriver {
            async fn complete_isolated_review(
                &self,
                _system_prompt: &str,
                user_prompt: &str,
            ) -> Result<AppReviewAiCompletion, ReviewerError> {
                let sha = user_prompt
                    .lines()
                    .find_map(|l| l.strip_prefix("contentSha256: "))
                    .unwrap_or("")
                    .trim();
                let payload = json!({
                    "decision": "approve",
                    "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "contentSha256": sha,
                    "dimensions": {
                        "securityMalware": 92,
                        "privacyPermissions": 98,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 90,
                        "metadataStoreQuality": 91,
                        "urlWebSafety": 94
                    },
                    "overallScore": 93,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Public HTTPS third-party website with clean headers, zero bridge injection, and accurate attribution.",
                    "fixHints": []
                });
                Ok(AppReviewAiCompletion {
                    provider_name: "openai".to_string(),
                    model_id: "gpt-4o-mini".to_string(),
                    raw_text: payload.to_string(),
                    token_usage: ReviewTokenUsage {
                        input_tokens: 900,
                        output_tokens: 210,
                        total_tokens: 1110,
                    },
                })
            }
        }

        let html = r#"<!doctype html><html><head>
            <title>Sarvakosa</title>
            <meta name="description" content="Comprehensive Sanskrit dictionary and lexical reference.">
            <meta name="viewport" content="width=device-width, initial-scale=1">
            </head><body><h1>Sarvakosa</h1><p>Explore Sanskrit roots, grammar, and classical texts online.</p></body></html>"#;
        let meta = parse_html_metadata("https://sarvakosa.com/", html, &BTreeMap::new(), None)
            .expect("parse html");
        let (suggested_app_id, suggested_slug, attribution_text, manifest) =
            build_hosted_web_manifest_from_metadata(
                "https://sarvakosa.com/",
                "https://sarvakosa.com",
                "sarvakosa.com",
                vec!["https://sarvakosa.com".to_string()],
                &meta,
            )
            .expect("build hosted manifest");
        let report = WebsiteInspectionReport {
            requested_url: "sarvakosa.com".to_string(),
            normalized_url: "https://sarvakosa.com/".to_string(),
            final_url: "https://sarvakosa.com/".to_string(),
            final_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
            http_status: 200,
            content_type: Some("text/html; charset=utf-8".to_string()),
            title: meta.title.clone(),
            description: meta.description.clone(),
            icon_url: meta.icon_url.clone(),
            cover_image_url: meta.cover_image_url.clone(),
            theme_color: meta.theme_color.clone(),
            pwa_manifest_url: meta.pwa_manifest_url.clone(),
            embeddability: meta.embeddability.clone(),
            text_excerpt: meta.text_excerpt.clone(),
            raw_head_and_scripts_snippet: meta.raw_head_and_scripts_snippet.clone(),
            html_excerpt_sha256: meta.html_excerpt_sha256.clone(),
            suggested_app_id,
            suggested_slug,
            attribution_text,
            suggested_manifest: manifest,
        };

        let td = tempfile::tempdir().expect("tempdir");
        let service = open_submission_service(td.path()).expect("service");
        let key_store = DeveloperSigningKeyStore::with_isolated_keyfile_dir(td.path().join("keys"));
        let dev_key = key_store.load_or_create_signing_key("u42").expect("dev key");

        let draft = service
            .prepare_website_draft(
                &report,
                Some(WebsiteDraftOverrides {
                    category: Some("reference".to_string()),
                    tags: Some(vec!["sanskrit".to_string(), "dictionary".to_string()]),
                    ..WebsiteDraftOverrides::default()
                }),
            )
            .expect("prepare website draft");
        assert!(draft.preflight_report.passed);

        let session_id = "test-hosted-session";
        service
            .confirm_review_consent(session_id, &draft.draft_id, &draft.content_sha256)
            .expect("confirm consent");
        let reviewed = service
            .run_official_review_for_draft(
                session_id,
                &draft.draft_id,
                &ApproveMockDriver,
                dev_key.signing_key(),
                "2.7.1",
                None,
                None,
                Some(&report),
            )
            .await
            .expect("run review");
        assert_eq!(reviewed.status, SubmissionStatus::ReviewApproved);

        let approved = service
            .get_approved_submission_payload(&reviewed.draft_id)
            .expect("approved payload");
        let req = build_submit_store_request(
            &approved,
            None,
            None,
            None,
            ContentVisibility::Public,
        )
        .expect("build submit dto");
        assert_eq!(req.distribution_kind, ProtoAppDistributionKind::HostedUrl);
        assert!(req.fapp_package_base64.is_none());
        assert_eq!(req.manifest.id, "web.thirdparty.com.sarvakosa");
        verify_review_attestation(&approved.attestation, &approved.content_sha256, Some(1800))
            .expect("attestation verifies");
    }

    #[test]
    fn parse_domain_moderation_and_shortcuts_subcommands() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let c1 = parse_args(
            &to_args(&["app", "domain-challenge", "sarvakosa.com", "--json"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            c1.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::DomainChallenge { ref host_or_url })
            }) if host_or_url == "sarvakosa.com"
        ));

        let c2 = parse_args(
            &to_args(&[
                "app",
                "domain-verify",
                "chg_1234",
                "--method",
                "dns_txt",
                "--json",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            c2.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::DomainVerify {
                    ref challenge_id,
                    method: Some(ref m),
                })
            }) if challenge_id == "chg_1234" && m == "dns_txt"
        ));

        let c3 = parse_args(&to_args(&["app", "domains"]), &registry, &schema, None).unwrap();
        assert!(matches!(
            c3.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Domains)
            })
        ));

        let c4 = parse_args(
            &to_args(&["app", "review-queue", "--status", "pending_admin_review"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            c4.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::ReviewQueue { status: Some(ref st) })
            }) if st == "pending_admin_review"
        ));

        let c5 = parse_args(
            &to_args(&[
                "app",
                "review-decision",
                "web.thirdparty.com.sarvakosa",
                "--decision",
                "request_changes",
                "--notes",
                "Add privacy policy link",
                "--reason",
                "privacy_policy_missing,metadata_incomplete",
                "--reason",
                "privacy_policy_missing",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            c5.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::ReviewDecision {
                    ref app_id,
                    ref decision,
                    notes: Some(ref n),
                    ref reason_codes,
                    version: None,
                })
            }) if app_id == "web.thirdparty.com.sarvakosa"
                && decision == "request_changes"
                && n == "Add privacy policy link"
                && reason_codes == &vec![
                    "privacy_policy_missing".to_string(),
                    "metadata_incomplete".to_string()
                ]
        ));

        // Shortcuts default (list), add, remove.
        let s_list =
            parse_args(&to_args(&["app", "shortcuts"]), &registry, &schema, None).unwrap();
        assert!(matches!(
            s_list.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::List
                })
            })
        ));

        let s_add = parse_args(
            &to_args(&[
                "app",
                "shortcuts",
                "add",
                "https://sarvakosa.com/",
                "--id",
                "sc-sarvakosa",
                "--title",
                "Sarvakosa",
                "--pinned",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            s_add.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::Add {
                        shortcut_id: Some(ref id),
                        ref url,
                        title: Some(ref t),
                        pinned: true,
                        ..
                    }
                })
            }) if id == "sc-sarvakosa" && url == "https://sarvakosa.com/" && t == "Sarvakosa"
        ));

        let s_rm = parse_args(
            &to_args(&["app", "shortcuts", "remove", "sc-sarvakosa"]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            s_rm.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Shortcuts {
                    action: ShortcutsCliAction::Remove { ref shortcut_id }
                })
            }) if shortcut_id == "sc-sarvakosa"
        ));

        let p_priv = parse_args(
            &to_args(&[
                "app",
                "publish",
                "sarvakosa.com",
                "--visibility",
                "private",
                "--confirm-review-quota",
            ]),
            &registry,
            &schema,
            None,
        )
        .unwrap();
        assert!(matches!(
            p_priv.command,
            crate::cli_parser::CliCommand::Unified(UnifiedCommand::App {
                op: AppOp::Fapp(FappCliOp::Publish {
                    ref target,
                    visibility: Some(ref vis),
                    confirm_review_quota: true,
                    ..
                })
            }) if target == "sarvakosa.com" && vis == "private"
        ));
    }

    #[test]
    fn publish_success_text_reflects_official_ai_auto_publish_and_private_bypass() {
        let resp = SubmitStoreAppResponse {
            app_id: "community.demo.lotus".to_string(),
            slug: "lotus".to_string(),
            version: "1.0.0".to_string(),
            distribution_kind: ProtoAppDistributionKind::FappBundle,
            status: "published".to_string(),
            trust_tier: fabushi_proto::miniapp_package_contracts::AppTrustTier::Community,
            content_sha256: "a".repeat(64),
            review_score: 94,
            rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
            deep_link: "fabushi://apps/lotus".to_string(),
            audit_id: "aud_1".to_string(),
            published_at: "2026-12-10T00:00:00Z".to_string(),
            message: "Approved and auto-published.".to_string(),
        };
        let usage = ReviewTokenUsage {
            input_tokens: 500,
            output_tokens: 120,
            total_tokens: 620,
        };
        let public_text =
            format_publish_success_text(&resp, ContentVisibility::Public, "openai", "gpt-4o-mini", &usage);
        assert!(public_text.contains("Auto-Published"));
        assert!(public_text.contains("official subscription designated model"));
        assert!(public_text.contains("non-authoritative"));
        assert!(!public_text.contains("Human Review"));
        assert!(!public_text.contains("pending_admin_review"));

        let private_text =
            format_publish_success_text(&resp, ContentVisibility::Private, "openai", "gpt-4o-mini", &usage);
        assert!(private_text.contains("Private Submission Saved"));
        assert!(private_text.contains("仅自己可见"));
        assert!(private_text.contains("Visibility      : private"));
        assert!(!private_text.contains("Human Review"));
    }
}
