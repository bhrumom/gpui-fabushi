//! Layer-2 Bot MiniApp Studio & Official Local AI Reviewer Tools (`gpui_telegram_agent::hermes`).
//!
//! Bridges the canonical Layer-1 `fabushi_harness::apps::*` dual-track publishing pipeline
//! (Track A `hostedUrl` third-party HTTPS websites + Track B `fappBundle` Bot co-created MiniApps)
//! into the live Bot runtime (`HermesEngine` / `FabushiBotHost`) via [`MiniAppStudioHostBridge`].
//!
//! Security & anti-spoofing guarantees:
//! - Every tool invocation sanitizes LLM arguments through `fabushi_harness::security::sanitize_tool_arguments`.
//! - ZERO trust, approval, verdict, score, or signature fields exist in any tool JSON schema.
//! - [`HermesAppReviewAiDriver`] executes a strictly isolated zero-tool, zero-history single-turn
//!   completion on the user's own real configured LLM provider (fail-closed; refuses `local_hermes` stub).
//! - `miniapp_request_official_review` NEVER self-approves consent; explicit human confirmation must
//!   record value-bound `ApproveOnce` in `SubmissionService::approvals()` using [`review_consent_session_id`].
//! - `miniapp_publish_submission` reads ONLY the kernel-persisted signed attestation from
//!   `SubmissionService::get_approved_submission_payload`, re-verifying SHA-256 and Ed25519 signature.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use fabushi_harness::apps::{
    AppDistributionKind, AppReviewAiCompletion, AppReviewAiDriver, AppSourceTrack,
    ApprovedSubmissionPayload, DeveloperSigningKey, DeveloperSigningKeyStore,
    FabushiAppManifestV1, FappVerificationPolicy, MANIFEST_PATH, MAX_FAPP_COMPRESSED_BYTES,
    MiniAppScaffoldRequest, MiniAppTemplateKind, OFFICIAL_REVIEW_RUBRIC_VERSION, ReviewDecision,
    ReviewProgressEvent, ReviewTokenUsage, ReviewerError, SubmissionDraft, SubmissionService,
    SubmissionStatus, WebInspectError, WebsiteDraftOverrides, WebsiteInspectionReport,
    default_miniapp_studio_root, inspect_website_url, normalize_public_https_url,
    pack_miniapp_project_for_store, scaffold_miniapp_project, sha256_hex, validate_manifest,
};
use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::security::approval::sanitize_tool_arguments;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind as ProtoAppDistributionKind, AppSourceTrack as ProtoAppSourceTrack,
    FabushiAppManifestV1 as ProtoFabushiAppManifestV1,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    LocalAiReviewAttestationDto, ManageSubmissionStatusResponse, MyAppSubmissionsResponse,
    PreflightReportDto, SubmitStoreAppRequest, SubmitStoreAppResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::mcp::ToolRiskLevel;

use super::providers::{
    ApiMode, ProviderChatMessage, ProviderError, ProviderRequest, ProviderRouter, SystemPromptTier,
};
use super::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};

/// All 8 progressive Bot MiniApp Studio & Official Store Publishing tool names.
pub const MINIAPP_STUDIO_TOOL_NAMES: &[&str] = &[
    "miniapp_inspect_website",
    "miniapp_scaffold_project",
    "miniapp_preview_install",
    "miniapp_prepare_submission",
    "miniapp_request_official_review",
    "miniapp_publish_submission",
    "miniapp_list_my_submissions",
    "miniapp_manage_submission",
];

/// Returns `true` if `name` is one of the 8 built-in MiniApp Studio & App Store tools.
pub fn is_miniapp_studio_tool(name: &str) -> bool {
    MINIAPP_STUDIO_TOOL_NAMES.contains(&name)
}

/// Canonical `ApprovalLedger` session scope shared between Desktop Consent UI and
/// `miniapp_request_official_review` when calling `SubmissionService::confirm_review_consent`
/// and `SubmissionService::run_official_review_for_draft`.
pub fn review_consent_session_id(draft_id: &str) -> String {
    format!("miniapp-review:{}", draft_id.trim())
}

// ---------------------------------------------------------------------------
// Canonical Host Bridge Contract (locked 1:1 with `desktop-runtime`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppPreviewOutcome {
    pub app_id: String,
    pub slug: String,
    pub version: String,
    pub launch_url: String,
    pub opened_in_desktop: bool,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewQuotaProviderInfo {
    pub provider_name: String,
    pub model_id: String,
    pub ready: bool,
    pub message: Option<String>,
}

#[async_trait]
pub trait MiniAppStudioHostBridge: Send + Sync {
    /// Local user ID (for OS Keyring developer signing key & draft ownership).
    fn current_user_id(&self) -> String;
    /// Client version string (e.g. "2.8.0").
    fn client_version(&self) -> String;
    /// Shared SubmissionService (backed by FabushiStateDb + ApprovalLedger).
    fn submission_service(&self) -> Arc<SubmissionService>;
    /// Inspect user's active local LLM provider/quota readiness for Official AI Review.
    fn review_provider_info(&self) -> ReviewQuotaProviderInfo;
    /// Build an isolated zero-tool AppReviewAiDriver running on the user's own local AI quota!
    fn build_review_ai_driver(&self) -> Result<Arc<dyn AppReviewAiDriver>, String>;
    /// Request explicit human confirmation in Desktop UI before spending user AI quota for `draft_id`.
    /// Must NOT auto-approve on LLM's behalf! Opens the Desktop Consent & Live Review Modal and awaits
    /// user approval (which calls `SubmissionService::confirm_review_consent`), or returns `Ok(false)` if declined/timed out.
    async fn request_user_review_consent(
        &self,
        draft: &SubmissionDraft,
        provider: &ReviewQuotaProviderInfo,
    ) -> Result<bool, String>;
    /// Notify Desktop UI of live review progress / store refresh / draft status update.
    fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent);
    /// Pack & install a local `.fapp` project into DesktopFappHost localDev preview slot and open it live!
    async fn preview_install_fapp_project(
        &self,
        project_dir: &str,
    ) -> Result<MiniAppPreviewOutcome, String>;
    /// Submit an approved submission payload to Official Fabushi App Store Server (via authenticated TelegramClient).
    async fn submit_to_official_store(
        &self,
        req: &SubmitStoreAppRequest,
    ) -> Result<SubmitStoreAppResponse, String>;
    /// List user's submissions from Official Fabushi App Store Server.
    async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String>;
    /// Manage (unpublish/republish) an existing store app on Official Fabushi App Store Server.
    async fn manage_store_submission(
        &self,
        app_id: &str,
        action: &str,
        reason: Option<&str>,
    ) -> Result<ManageSubmissionStatusResponse, String>;
}

// ---------------------------------------------------------------------------
// Isolated User-Quota Official AI Review Driver (ProviderRouter -> AppReviewAiDriver)
// ---------------------------------------------------------------------------

/// Inspects whether `router` has a real, usable LLM provider or subscription configured for
/// Official Local AI Review (never treats the offline `local_hermes` stub as ready).
pub fn inspect_review_provider_info(router: &ProviderRouter) -> ReviewQuotaProviderInfo {
    router.reconcile_active_provider();
    if router.needs_provider_selection() {
        return ReviewQuotaProviderInfo {
            provider_name: String::new(),
            model_id: String::new(),
            ready: false,
            message: Some(
                "No real LLM provider or active subscription is configured. Open Settings -> AI Providers to configure a real model before running Official Local AI Review."
                    .to_string(),
            ),
        };
    }

    let (provider_id, model_id, api_mode) = router.active_info();
    if provider_id.trim().is_empty()
        || provider_id == "local_hermes"
        || api_mode == ApiMode::LocalHermes
    {
        let snap = router.snapshot();
        if let Some(usable) = snap.providers.values().find(|p| {
            p.enabled && p.id != "local_hermes" && p.api_mode != ApiMode::LocalHermes
        }) {
            return ReviewQuotaProviderInfo {
                provider_name: usable.id.clone(),
                model_id: usable.default_model.clone(),
                ready: true,
                message: None,
            };
        }
        return ReviewQuotaProviderInfo {
            provider_name: provider_id,
            model_id,
            ready: false,
            message: Some(
                "Official Local AI Review requires a real configured LLM provider; local_hermes offline stub is strictly disallowed."
                    .to_string(),
            ),
        };
    }

    ReviewQuotaProviderInfo {
        provider_name: provider_id,
        model_id,
        ready: true,
        message: None,
    }
}

/// Adapts the user's live [`ProviderRouter`] into a strictly isolated, zero-tool, zero-history
/// [`AppReviewAiDriver`] running on the user's own local AI quota.
#[derive(Clone)]
pub struct HermesAppReviewAiDriver {
    router: ProviderRouter,
    model_override: Option<String>,
}

impl HermesAppReviewAiDriver {
    pub fn new(router: ProviderRouter) -> Self {
        Self {
            router,
            model_override: None,
        }
    }

    pub fn with_model_override(mut self, model: impl Into<String>) -> Self {
        let trimmed = model.into().trim().to_string();
        if !trimmed.is_empty() {
            self.model_override = Some(trimmed);
        }
        self
    }

    pub fn provider_info(&self) -> ReviewQuotaProviderInfo {
        inspect_review_provider_info(&self.router)
    }
}

#[async_trait]
impl AppReviewAiDriver for HermesAppReviewAiDriver {
    async fn complete_isolated_review(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<AppReviewAiCompletion, ReviewerError> {
        let info = inspect_review_provider_info(&self.router);
        if !info.ready {
            return Err(ReviewerError::ProviderUnavailable(
                info.message.unwrap_or_else(|| {
                    "No usable real LLM provider is configured for Official Local AI Review"
                        .to_string()
                }),
            ));
        }

        let requested_model = self
            .model_override
            .clone()
            .unwrap_or_else(|| info.model_id.clone());

        // Strictly isolated single-turn completion:
        // - Zero tools (`tools: Vec::new()`)
        // - Zero prior conversation history (single User turn with nonce-fenced artifacts)
        // - Immutable official review prompt as the sole SystemPromptTier
        let mut request = ProviderRequest::new(
            requested_model,
            vec![ProviderChatMessage::user(user_prompt)],
        );
        request.system_tiers = vec![SystemPromptTier::stable(
            "official_miniapp_review_rubric",
            system_prompt,
        )];
        request.tools = Vec::new();
        request.temperature = Some(0.0);
        request.max_tokens = Some(2048);
        request.stream = false;
        request.metadata = json!({
            "isolated_review": true,
            "rubric_version": OFFICIAL_REVIEW_RUBRIC_VERSION,
        });

        let response = self
            .router
            .complete(request, None)
            .await
            .map_err(|err| match err {
                ProviderError::Configuration(msg) | ProviderError::Authentication(msg) => {
                    ReviewerError::ProviderUnavailable(msg)
                }
                other => ReviewerError::DriverFailed(other.to_string()),
            })?;

        if response.provider_id == "local_hermes" || response.api_mode == ApiMode::LocalHermes {
            return Err(ReviewerError::ProviderUnavailable(
                "Official Local AI Review refused to use local_hermes offline stub; configure a real LLM provider."
                    .to_string(),
            ));
        }

        if response.content.trim().is_empty() {
            return Err(ReviewerError::DriverFailed(
                "LLM provider returned empty content for Official Local AI Review".to_string(),
            ));
        }

        let input_tokens = response.usage.input_tokens;
        let output_tokens = response.usage.output_tokens;
        let total_tokens = if response.usage.total_tokens > 0 {
            response.usage.total_tokens
        } else {
            input_tokens.saturating_add(output_tokens)
        };

        Ok(AppReviewAiCompletion {
            provider_name: response.provider_id,
            model_id: response.model,
            raw_text: response.content,
            token_usage: ReviewTokenUsage {
                input_tokens,
                output_tokens,
                total_tokens,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Tool Specs (8 Progressive MiniApp Studio Tools — ZERO Trust/Verdict Fields)
// ---------------------------------------------------------------------------

/// Returns the 8 built-in `HermesToolSpec` definitions for Fabushi MiniApp Studio & Official Store Publishing.
///
/// Registered under `ToolsetId::Core` (so Desktop Bots are never blocked by server-only `PlatformIm`
/// restrictions) and exposed progressively via the `"miniapp_studio"` scene.
pub fn miniapp_studio_tool_specs() -> Vec<HermesToolSpec> {
    vec![
        HermesToolSpec::new(
            "miniapp_inspect_website",
            ToolsetId::Core,
            "Safely inspect a public HTTPS website URL (e.g. sarvakosa.com) for Track A Official Fabushi App Store publishing: normalizes URL, validates public HTTPS/SSRF rules, extracts title, description, canonical origin, icon, cover, embeddability, attribution, and suggested app_id/slug.",
            json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Public HTTPS website URL or bare domain (e.g. 'sarvakosa.com' or 'https://sarvakosa.com/')."
                    }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "miniapp_scaffold_project",
            ToolsetId::Core,
            "Scaffold a new Bot co-created .fapp MiniApp project inside ~/.fabushi/miniapp-studio/<slug>/ with manifest.json, ui/web/index.html (fabushi.host.v1 SDK ready), ui/schema.json, SVG icon, and README, returning exact file paths for immediate customization.",
            json!({
                "type": "object",
                "properties": {
                    "slug": {
                        "type": "string",
                        "description": "Lowercase URL-safe slug (e.g. 'pomodoro-timer', matching ^[a-z0-9][a-z0-9-]{0,63}$)."
                    },
                    "name": {
                        "type": "string",
                        "description": "Human-readable MiniApp display name (at least 2 visible characters)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Clear store description explaining what the MiniApp does (>= 10 visible characters)."
                    },
                    "category": {
                        "type": "string",
                        "description": "App Store category (e.g. productivity, reference, utilities, education, tools, lifestyle, developer)."
                    },
                    "template": {
                        "type": "string",
                        "enum": ["webCanvas", "declarativeL1", "hybridWasm"],
                        "description": "Starter template kind (default: webCanvas)."
                    },
                    "capabilities": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional minimal fabushi.host.v1 capabilities (defaults to ['storage.local', 'ui.toast'])."
                    },
                    "allow_hosts": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional minimal public HTTPS hostnames accessed via net.fetch."
                    },
                    "icon_emoji": {
                        "type": "string",
                        "description": "Optional fallback emoji icon."
                    }
                },
                "required": ["slug", "name", "description", "category"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_preview_install",
            ToolsetId::Core,
            "Pack a local MiniApp project directory as localDev, install it into DesktopFappHost local preview slot, open it live in the Desktop MiniApp panel, and return the launch URL and runtime diagnostics.",
            json!({
                "type": "object",
                "properties": {
                    "project_dir": {
                        "type": "string",
                        "description": "Path to the local MiniApp project directory (e.g. ~/.fabushi/miniapp-studio/<slug>)."
                    }
                },
                "required": ["project_dir"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_prepare_submission",
            ToolsetId::Core,
            "Prepare a dual-track Official Fabushi App Store submission draft (Track A 'hostedUrl' public HTTPS website OR Track B 'fappBundle' local project directory/.fapp archive), run Stage-1 deterministic Preflight & SAST (0 LLM tokens), and return draft_id, content_sha256, preflight_report, estimated review tokens, and active local AI provider readiness.",
            json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["hostedUrl", "fappBundle"],
                        "description": "Distribution track: 'hostedUrl' for a live public HTTPS website, or 'fappBundle' for a local .fapp project directory or archive."
                    },
                    "target": {
                        "type": "string",
                        "description": "For hostedUrl: public HTTPS URL or domain (e.g. 'sarvakosa.com'). For fappBundle: path to local MiniApp project directory or .fapp file."
                    },
                    "name": { "type": "string", "description": "Optional display name override." },
                    "description": { "type": "string", "description": "Optional store description override." },
                    "category": { "type": "string", "description": "Optional store category override." },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional up to 8 discovery tags."
                    },
                    "tagline": { "type": "string", "description": "Optional concise <= 80-char tagline." },
                    "icon_url": { "type": "string", "description": "Optional public HTTPS icon URL override (hostedUrl track)." },
                    "release_notes": { "type": "string", "description": "Optional release notes for this version." },
                    "privacy_disclosure": { "type": "string", "description": "Optional user privacy disclosure statement." },
                    "source_track": {
                        "type": "string",
                        "enum": ["thirdPartyUrl", "botCoCreated", "sdkUploaded"],
                        "description": "Optional source track tag."
                    }
                },
                "required": ["kind", "target"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_request_official_review",
            ToolsetId::Core,
            "Request explicit user confirmation in Desktop UI to spend their own local AI quota, then execute the isolated zero-tool Official Fabushi AI Reviewer Bot against a prepared draft_id, sign the Ed25519 attestation, and return the full 6-dimension verdict, scores, blockingIssues, warnings, fixHints, and tokenUsage.",
            json!({
                "type": "object",
                "properties": {
                    "draft_id": {
                        "type": "string",
                        "description": "Submission draft ID returned by miniapp_prepare_submission."
                    }
                },
                "required": ["draft_id"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_publish_submission",
            ToolsetId::Core,
            "Publish an Official-AI-Review-approved draft_id to the Official Fabushi App Store Server using ONLY the kernel-persisted signed attestation from SQLite, and return app_id, status, deep_link, review_score, and message.",
            json!({
                "type": "object",
                "properties": {
                    "draft_id": {
                        "type": "string",
                        "description": "Submission draft ID that passed Official Local AI Review with decision 'approve'."
                    }
                },
                "required": ["draft_id"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_list_my_submissions",
            ToolsetId::Core,
            "List the user's local MiniApp submission drafts and published/pending Official Fabushi App Store submissions, optionally filtered by status.",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Optional status filter (e.g. draft, preflightFailed, readyForReview, reviewChangesRequested, reviewApproved, published, pendingAdminReview, serverRejected, unpublished)."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "miniapp_manage_submission",
            ToolsetId::Core,
            "Unpublish or republish one of the user's existing Official Fabushi App Store apps.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Canonical reverse-DNS app_id (e.g. 'web.thirdparty.com.sarvakosa' or 'community.fabushi-studio.pomodoro')."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["unpublish", "republish"],
                        "description": "Lifecycle action: 'unpublish' or 'republish'."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional human-readable reason (used when unpublishing)."
                    }
                },
                "required": ["app_id", "action"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
    ]
}

// ---------------------------------------------------------------------------
// Wire Payload Conversion Helper (1:1 Kernel -> Proto)
// ---------------------------------------------------------------------------

/// Converts a kernel-verified [`ApprovedSubmissionPayload`] into a wire [`SubmitStoreAppRequest`].
///
/// For `FappBundle` submissions, reads the staged `.fapp` artifact (bounded to 64 MiB) and
/// independently verifies its SHA-256 matches `approved.content_sha256` before base64 encoding.
pub fn approved_payload_to_submit_request(
    approved: &ApprovedSubmissionPayload,
) -> Result<SubmitStoreAppRequest, String> {
    let distribution_kind: ProtoAppDistributionKind = serde_json::from_value(
        serde_json::to_value(approved.distribution_kind)
            .map_err(|e| format!("failed serializing distribution_kind: {e}"))?,
    )
    .map_err(|e| format!("failed converting distribution_kind: {e}"))?;

    let source_track: ProtoAppSourceTrack = serde_json::from_value(
        serde_json::to_value(approved.source_track)
            .map_err(|e| format!("failed serializing source_track: {e}"))?,
    )
    .map_err(|e| format!("failed converting source_track: {e}"))?;

    let manifest: ProtoFabushiAppManifestV1 = serde_json::from_value(
        serde_json::to_value(&approved.manifest)
            .map_err(|e| format!("failed serializing manifest: {e}"))?,
    )
    .map_err(|e| format!("failed converting manifest to wire DTO: {e}"))?;

    let preflight_report: PreflightReportDto = serde_json::from_value(
        serde_json::to_value(&approved.preflight_report)
            .map_err(|e| format!("failed serializing preflight_report: {e}"))?,
    )
    .map_err(|e| format!("failed converting preflight_report to wire DTO: {e}"))?;

    let review_attestation: LocalAiReviewAttestationDto = serde_json::from_value(
        serde_json::to_value(&approved.attestation)
            .map_err(|e| format!("failed serializing review_attestation: {e}"))?,
    )
    .map_err(|e| format!("failed converting review_attestation to wire DTO: {e}"))?;

    let fapp_package_base64 = match approved.distribution_kind {
        AppDistributionKind::HostedUrl => None,
        AppDistributionKind::FappBundle => {
            let fapp_path = approved.fapp_path.as_ref().ok_or_else(|| {
                "approved fappBundle draft is missing its staged .fapp artifact path".to_string()
            })?;
            let bytes = read_bounded_fapp_bytes(fapp_path)?;
            let actual_sha = sha256_hex(&bytes);
            if !actual_sha.eq_ignore_ascii_case(&approved.content_sha256) {
                return Err(format!(
                    "staged .fapp artifact at '{}' changed after Official AI Review (expected sha256={}, got {}); re-prepare and re-review before publishing",
                    fapp_path.display(),
                    approved.content_sha256,
                    actual_sha
                ));
            }
            Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
        }
    };

    Ok(SubmitStoreAppRequest {
        distribution_kind,
        manifest,
        fapp_package_base64,
        preflight_report,
        review_attestation,
        source_track,
    })
}

// ---------------------------------------------------------------------------
// Bounded Inspection Cache & Test-Only Scoped Overrides
// ---------------------------------------------------------------------------

const MAX_CACHED_INSPECTIONS: usize = 64;

fn inspection_cache() -> &'static Mutex<HashMap<String, WebsiteInspectionReport>> {
    static CACHE: OnceLock<Mutex<HashMap<String, WebsiteInspectionReport>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_website_inspection(draft_id: &str, report: WebsiteInspectionReport) {
    if let Ok(mut guard) = inspection_cache().lock() {
        if guard.len() >= MAX_CACHED_INSPECTIONS && !guard.contains_key(draft_id) {
            if let Some(first_key) = guard.keys().next().cloned() {
                guard.remove(&first_key);
            }
        }
        guard.insert(draft_id.to_string(), report);
    }
}

fn get_cached_website_inspection(draft_id: &str) -> Option<WebsiteInspectionReport> {
    inspection_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(draft_id).cloned())
}

#[cfg(test)]
type TestWebsiteInspectorFn =
    Arc<dyn Fn(&str) -> Result<WebsiteInspectionReport, WebInspectError> + Send + Sync>;

#[cfg(test)]
tokio::task_local! {
    static TEST_STUDIO_ROOT_OVERRIDE: PathBuf;
    static TEST_KEYS_DIR_OVERRIDE: PathBuf;
    static TEST_WEBSITE_INSPECTOR_OVERRIDE: TestWebsiteInspectorFn;
}

async fn inspect_website_for_tool(url: &str) -> Result<WebsiteInspectionReport, WebInspectError> {
    #[cfg(test)]
    if let Ok(override_fn) = TEST_WEBSITE_INSPECTOR_OVERRIDE.try_with(Arc::clone) {
        return override_fn(url);
    }
    inspect_website_url(url).await
}

fn resolve_studio_root() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Ok(override_root) = TEST_STUDIO_ROOT_OVERRIDE.try_with(Clone::clone) {
        return Ok(override_root);
    }
    default_miniapp_studio_root().map_err(|e| e.to_string())
}

fn load_developer_signing_key(user_id: &str) -> Result<DeveloperSigningKey, String> {
    #[cfg(test)]
    if let Ok(keys_dir) = TEST_KEYS_DIR_OVERRIDE.try_with(Clone::clone) {
        let store = DeveloperSigningKeyStore::with_isolated_keyfile_dir(keys_dir);
        return store
            .load_or_create_signing_key(user_id)
            .map_err(|e| e.to_string());
    }
    let store = DeveloperSigningKeyStore::open_default().map_err(|e| e.to_string())?;
    store
        .load_or_create_signing_key(user_id)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Central Dispatcher for All 8 MiniApp Studio Tools
// ---------------------------------------------------------------------------

pub async fn execute_miniapp_studio_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    // Defense-in-depth: strip any smuggled trust/approval/verdict fields before parsing.
    let sanitized = sanitize_tool_arguments(&args);
    let clean_args = sanitized.value;

    match name {
        "miniapp_inspect_website" => tool_inspect_website(clean_args).await,
        "miniapp_scaffold_project" => tool_scaffold_project(clean_args, ctx),
        "miniapp_preview_install" => tool_preview_install(clean_args, ctx).await,
        "miniapp_prepare_submission" => tool_prepare_submission(clean_args, ctx).await,
        "miniapp_request_official_review" => tool_request_official_review(clean_args, ctx).await,
        "miniapp_publish_submission" => tool_publish_submission(clean_args, ctx).await,
        "miniapp_list_my_submissions" => tool_list_my_submissions(clean_args, ctx).await,
        "miniapp_manage_submission" => tool_manage_submission(clean_args, ctx).await,
        _ => HermesToolResult::err(name, format!("Unknown MiniApp Studio tool '{name}'")),
    }
}

// ---------------------------------------------------------------------------
// Individual Tool Implementations
// ---------------------------------------------------------------------------

async fn tool_inspect_website(args: Value) -> HermesToolResult {
    let Some(url) = get_non_empty_str(&args, "url") else {
        return HermesToolResult::err(
            "miniapp_inspect_website",
            "Missing required parameter 'url'",
        );
    };

    match inspect_website_for_tool(url).await {
        Ok(report) => {
            let payload = json!({
                "requestedUrl": report.requested_url,
                "normalizedUrl": report.normalized_url,
                "finalUrl": report.final_url,
                "canonicalOrigin": report.final_origin,
                "allowedNavOrigins": report.allowed_nav_origins,
                "httpStatus": report.http_status,
                "contentType": report.content_type,
                "title": report.title,
                "description": report.description,
                "iconUrl": report.icon_url,
                "coverImageUrl": report.cover_image_url,
                "themeColor": report.theme_color,
                "pwaManifestUrl": report.pwa_manifest_url,
                "embeddability": report.embeddability,
                "attributionText": report.attribution_text,
                "suggestedAppId": report.suggested_app_id,
                "suggestedSlug": report.suggested_slug,
                "suggestedManifest": report.suggested_manifest,
            });
            let summary = format!(
                "Inspected website '{}' ({}): origin={}, suggested app_id='{}', slug='{}', title='{}'. Ready for miniapp_prepare_submission(kind=\"hostedUrl\").",
                report.final_url,
                report.http_status,
                report.final_origin,
                report.suggested_app_id,
                report.suggested_slug,
                report.title
            );
            HermesToolResult::ok("miniapp_inspect_website", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_inspect_website", err.to_string()),
    }
}

fn tool_scaffold_project(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(slug) = get_non_empty_str(&args, "slug") else {
        return HermesToolResult::err(
            "miniapp_scaffold_project",
            "Missing required parameter 'slug'",
        );
    };
    let Some(name) = get_non_empty_str(&args, "name") else {
        return HermesToolResult::err(
            "miniapp_scaffold_project",
            "Missing required parameter 'name'",
        );
    };
    let Some(description) = get_non_empty_str(&args, "description") else {
        return HermesToolResult::err(
            "miniapp_scaffold_project",
            "Missing required parameter 'description'",
        );
    };
    let Some(category) = get_non_empty_str(&args, "category") else {
        return HermesToolResult::err(
            "miniapp_scaffold_project",
            "Missing required parameter 'category'",
        );
    };

    let template = match get_non_empty_str(&args, "template") {
        Some(raw) => match parse_template_kind(raw) {
            Some(kind) => kind,
            None => {
                return HermesToolResult::err(
                    "miniapp_scaffold_project",
                    format!(
                        "Unsupported template '{raw}'. Supported: webCanvas, declarativeL1, hybridWasm"
                    ),
                );
            }
        },
        None => MiniAppTemplateKind::WebCanvas,
    };

    let capabilities = parse_string_array(args.get("capabilities"));
    let allow_hosts = parse_string_array(args.get("allow_hosts"));
    let icon_emoji = get_non_empty_str(&args, "icon_emoji").map(ToOwned::to_owned);
    let author_name = ctx
        .miniapp_studio_bridge
        .as_ref()
        .map(|b| format!("Fabushi Developer ({})", b.current_user_id()))
        .unwrap_or_else(|| "Fabushi Developer".to_string());

    let studio_root = match resolve_studio_root() {
        Ok(root) => root,
        Err(err) => return HermesToolResult::err("miniapp_scaffold_project", err),
    };

    let req = MiniAppScaffoldRequest {
        slug: slug.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        category: category.to_string(),
        author_name,
        template,
        capabilities,
        allow_hosts,
        app_id: None,
        icon_emoji,
    };

    match scaffold_miniapp_project(&studio_root, &req) {
        Ok(scaffolded) => {
            let project_dir_str = scaffolded.project_dir.to_string_lossy().to_string();
            let absolute_files: Vec<String> = scaffolded
                .created_files
                .iter()
                .map(|rel| scaffolded.project_dir.join(rel).to_string_lossy().to_string())
                .collect();
            let manifest_path = scaffolded
                .project_dir
                .join(MANIFEST_PATH)
                .to_string_lossy()
                .to_string();
            let web_index_path = scaffolded
                .project_dir
                .join("ui/web/index.html")
                .to_string_lossy()
                .to_string();
            let ui_schema_path = scaffolded
                .project_dir
                .join("ui/schema.json")
                .to_string_lossy()
                .to_string();
            let icon_path = scaffolded
                .project_dir
                .join("assets/icon.svg")
                .to_string_lossy()
                .to_string();

            let payload = json!({
                "projectDir": project_dir_str,
                "appId": scaffolded.manifest.id,
                "slug": scaffolded.manifest.slug,
                "version": scaffolded.manifest.version,
                "manifestPath": manifest_path,
                "webIndexPath": web_index_path,
                "uiSchemaPath": ui_schema_path,
                "iconPath": icon_path,
                "createdFiles": scaffolded.created_files,
                "absoluteFiles": absolute_files,
                "manifest": scaffolded.manifest,
            });
            let summary = format!(
                "Scaffolded MiniApp project '{}' ({}) at '{}'. Key files: {}, {}. Customize the HTML/JS/CSS and call miniapp_preview_install(project_dir) to preview live.",
                scaffolded.manifest.name,
                scaffolded.manifest.id,
                project_dir_str,
                web_index_path,
                manifest_path
            );
            HermesToolResult::ok("miniapp_scaffold_project", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_scaffold_project", err.to_string()),
    }
}

async fn tool_preview_install(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_dir) = get_non_empty_str(&args, "project_dir") else {
        return HermesToolResult::err(
            "miniapp_preview_install",
            "Missing required parameter 'project_dir'",
        );
    };
    let bridge = match require_bridge("miniapp_preview_install", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    let verified_dir = match resolve_confined_studio_or_workspace_path(raw_dir, ctx) {
        Ok(p) => p,
        Err(err) => return HermesToolResult::err("miniapp_preview_install", err),
    };
    if !verified_dir.is_dir() {
        return HermesToolResult::err(
            "miniapp_preview_install",
            format!(
                "MiniApp project directory '{}' does not exist or is not a directory",
                verified_dir.display()
            ),
        );
    }

    let dir_str = verified_dir.to_string_lossy().to_string();
    match bridge.preview_install_fapp_project(&dir_str).await {
        Ok(outcome) => {
            let payload = serde_json::to_value(&outcome).unwrap_or_else(|_| json!({}));
            let summary = format!(
                "Installed localDev preview for '{}' ({} v{}), launch_url={}, opened_in_desktop={}, diagnostics={}.",
                outcome.slug,
                outcome.app_id,
                outcome.version,
                outcome.launch_url,
                outcome.opened_in_desktop,
                outcome.diagnostics.len()
            );
            HermesToolResult::ok("miniapp_preview_install", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_preview_install", err),
    }
}

async fn tool_prepare_submission(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_kind) = get_non_empty_str(&args, "kind") else {
        return HermesToolResult::err(
            "miniapp_prepare_submission",
            "Missing required parameter 'kind' ('hostedUrl' or 'fappBundle')",
        );
    };
    let Some(kind) = parse_distribution_kind(raw_kind) else {
        return HermesToolResult::err(
            "miniapp_prepare_submission",
            format!("Unsupported submission kind '{raw_kind}'. Expected 'hostedUrl' or 'fappBundle'."),
        );
    };
    let Some(target) = get_non_empty_str(&args, "target") else {
        return HermesToolResult::err(
            "miniapp_prepare_submission",
            "Missing required parameter 'target'",
        );
    };

    let bridge = match require_bridge("miniapp_prepare_submission", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    let svc = bridge.submission_service();
    let provider_info = bridge.review_provider_info();

    let name_ov = get_non_empty_str(&args, "name").map(ToOwned::to_owned);
    let desc_ov = get_non_empty_str(&args, "description").map(ToOwned::to_owned);
    let cat_ov = get_non_empty_str(&args, "category").map(ToOwned::to_owned);
    let tagline_ov = get_non_empty_str(&args, "tagline").map(ToOwned::to_owned);
    let tags_ov = args
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        });
    let icon_url_ov = get_non_empty_str(&args, "icon_url").map(ToOwned::to_owned);
    let release_notes_ov = get_non_empty_str(&args, "release_notes").map(ToOwned::to_owned);
    let privacy_ov = get_non_empty_str(&args, "privacy_disclosure").map(ToOwned::to_owned);
    let source_track_ov = match get_non_empty_str(&args, "source_track") {
        Some(raw) => match parse_source_track(raw) {
            Some(st) => Some(st),
            None => {
                return HermesToolResult::err(
                    "miniapp_prepare_submission",
                    format!(
                        "Unsupported source_track '{raw}'. Expected 'thirdPartyUrl', 'botCoCreated', or 'sdkUploaded'."
                    ),
                );
            }
        },
        None => None,
    };

    let draft = match kind {
        AppDistributionKind::HostedUrl => {
            let mut inspection = match inspect_website_for_tool(target).await {
                Ok(r) => r,
                Err(err) => {
                    return HermesToolResult::err(
                        "miniapp_prepare_submission",
                        format!("Website inspection failed for '{target}': {err}"),
                    );
                }
            };

            if let Some(ref icon_url) = icon_url_ov {
                match normalize_public_https_url(icon_url) {
                    Ok(norm) => {
                        inspection.icon_url = Some(norm.normalized_url.clone());
                        if let Some(hw) = inspection.suggested_manifest.hosted_web.as_mut() {
                            hw.icon_url = Some(norm.normalized_url);
                        }
                    }
                    Err(err) => {
                        return HermesToolResult::err(
                            "miniapp_prepare_submission",
                            format!("Invalid icon_url override '{icon_url}': {err}"),
                        );
                    }
                }
            }
            if let Some(st) = source_track_ov {
                if let Some(listing) = inspection.suggested_manifest.listing.as_mut() {
                    listing.source_track = st;
                }
            }

            let overrides = WebsiteDraftOverrides {
                name: name_ov,
                description: desc_ov,
                category: cat_ov,
                tagline: tagline_ov,
                tags: tags_ov,
                privacy_disclosure: privacy_ov,
                release_notes: release_notes_ov,
            };

            match svc.prepare_website_draft(&inspection, Some(overrides)) {
                Ok(draft) => {
                    cache_website_inspection(&draft.draft_id, inspection);
                    draft
                }
                Err(err) => {
                    return HermesToolResult::err("miniapp_prepare_submission", err.to_string());
                }
            }
        }
        AppDistributionKind::FappBundle => {
            let verified_target = match resolve_confined_studio_or_workspace_path(target, ctx) {
                Ok(p) => p,
                Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
            };

            let (fapp_bytes, project_dir, fapp_path, default_track) = if verified_target.is_dir() {
                if name_ov.is_some()
                    || desc_ov.is_some()
                    || cat_ov.is_some()
                    || tagline_ov.is_some()
                    || tags_ov.is_some()
                    || release_notes_ov.is_some()
                    || privacy_ov.is_some()
                {
                    if let Err(err) = apply_project_manifest_overrides(
                        &verified_target,
                        name_ov,
                        desc_ov,
                        cat_ov,
                        tagline_ov,
                        tags_ov,
                        release_notes_ov,
                        privacy_ov,
                    ) {
                        return HermesToolResult::err("miniapp_prepare_submission", err);
                    }
                }

                let dev_key = match load_developer_signing_key(&bridge.current_user_id()) {
                    Ok(k) => k,
                    Err(err) => {
                        return HermesToolResult::err(
                            "miniapp_prepare_submission",
                            format!("Developer signing key unavailable: {err}"),
                        );
                    }
                };
                let (bytes, packed_manifest) = match pack_miniapp_project_for_store(
                    &verified_target,
                    dev_key.signing_key(),
                    Some(&dev_key.key_id),
                ) {
                    Ok(res) => res,
                    Err(err) => {
                        return HermesToolResult::err(
                            "miniapp_prepare_submission",
                            format!("Failed packing MiniApp project for Store: {err}"),
                        );
                    }
                };

                let staged_path = match write_staged_fapp_artifact(&packed_manifest.slug, &bytes) {
                    Ok(p) => p,
                    Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
                };
                (
                    bytes,
                    Some(verified_target),
                    Some(staged_path),
                    AppSourceTrack::BotCoCreated,
                )
            } else if verified_target.is_file() {
                let bytes = match read_bounded_fapp_bytes(&verified_target) {
                    Ok(b) => b,
                    Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
                };
                (bytes, None, Some(verified_target), AppSourceTrack::SdkUploaded)
            } else {
                return HermesToolResult::err(
                    "miniapp_prepare_submission",
                    format!(
                        "Target path '{}' does not exist as a directory or .fapp file",
                        verified_target.display()
                    ),
                );
            };

            let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
            let source_track = source_track_ov.unwrap_or(default_track);
            match svc.prepare_fapp_draft(
                &fapp_bytes,
                project_dir,
                fapp_path,
                source_track,
                &policy,
            ) {
                Ok(draft) => draft,
                Err(err) => {
                    return HermesToolResult::err("miniapp_prepare_submission", err.to_string());
                }
            }
        }
    };

    bridge.notify_review_progress(
        &draft.draft_id,
        &ReviewProgressEvent::Stage1Completed {
            passed: draft.preflight_report.passed,
            blocker_count: draft.preflight_report.blockers.len(),
            warning_count: draft.preflight_report.warnings.len(),
        },
    );

    let next_step = if draft.preflight_report.passed {
        format!(
            "Stage-1 preflight passed. Call miniapp_request_official_review(draft_id=\"{}\") to prompt the user to confirm local AI quota spend and run the Official Fabushi AI Reviewer Bot.",
            draft.draft_id
        )
    } else {
        "Stage-1 preflight found blocking issues; fix all blockers before calling miniapp_prepare_submission again. Zero AI tokens were spent."
            .to_string()
    };

    let payload = json!({
        "draftId": draft.draft_id,
        "appId": draft.app_id,
        "slug": draft.slug,
        "distributionKind": draft.distribution_kind,
        "sourceTrack": draft.source_track,
        "status": draft.status,
        "contentSha256": draft.content_sha256,
        "preflightReport": draft.preflight_report,
        "estimatedInputTokens": draft.preflight_report.estimated_input_tokens,
        "estimatedOutputTokens": draft.preflight_report.estimated_output_tokens,
        "reviewProviderInfo": provider_info,
        "nextStep": next_step,
    });

    let summary = format!(
        "Prepared {} submission draft '{}' for '{}' (app_id={}, status={:?}, preflight_passed={}, blockers={}, warnings={}, est_tokens=~{}/{}). {}",
        draft.distribution_kind.as_str(),
        draft.draft_id,
        draft.manifest.name,
        draft.app_id,
        draft.status,
        draft.preflight_report.passed,
        draft.preflight_report.blockers.len(),
        draft.preflight_report.warnings.len(),
        draft.preflight_report.estimated_input_tokens,
        draft.preflight_report.estimated_output_tokens,
        next_step
    );
    HermesToolResult::ok("miniapp_prepare_submission", summary, Some(payload))
}

async fn tool_request_official_review(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(draft_id) = get_non_empty_str(&args, "draft_id") else {
        return HermesToolResult::err(
            "miniapp_request_official_review",
            "Missing required parameter 'draft_id'",
        );
    };
    let bridge = match require_bridge("miniapp_request_official_review", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    let svc = bridge.submission_service();

    let draft = match svc.store().get(draft_id) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return HermesToolResult::err(
                "miniapp_request_official_review",
                format!("Submission draft '{draft_id}' not found"),
            );
        }
        Err(err) => {
            return HermesToolResult::err("miniapp_request_official_review", err.to_string());
        }
    };

    if !draft.preflight_report.passed {
        let reason = format!(
            "Draft '{}' failed Stage-1 preflight with {} blocker(s); fix preflight blockers before requesting Official AI Review.",
            draft.draft_id,
            draft.preflight_report.blockers.len().max(1)
        );
        bridge.notify_review_progress(
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: reason.clone(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", reason);
    }

    let provider = bridge.review_provider_info();
    if !provider.ready {
        let reason = provider.message.clone().unwrap_or_else(|| {
            "No usable local LLM provider/quota is configured for Official Local AI Review. Configure a real AI provider in Settings first."
                .to_string()
        });
        bridge.notify_review_progress(
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: reason.clone(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", reason);
    }

    let consent_session_id = review_consent_session_id(&draft.draft_id);
    if let Err(err) = svc.issue_review_consent_request(&consent_session_id, &draft.draft_id) {
        bridge.notify_review_progress(
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: err.to_string(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", err.to_string());
    }

    bridge.notify_review_progress(
        &draft.draft_id,
        &ReviewProgressEvent::AwaitingUserConsent {
            draft_id: draft.draft_id.clone(),
            content_sha256: draft.content_sha256.clone(),
            estimated_input_tokens: draft.preflight_report.estimated_input_tokens,
            estimated_output_tokens: draft.preflight_report.estimated_output_tokens,
        },
    );

    match bridge.request_user_review_consent(&draft, &provider).await {
        Ok(true) => {}
        Ok(false) => {
            let reason = "User declined or timed out confirming local AI quota spend for Official Review. Zero AI tokens were spent.".to_string();
            bridge.notify_review_progress(
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: reason.clone(),
                },
            );
            let payload = json!({
                "draftId": draft.draft_id,
                "approvedByUser": false,
                "status": "cancelled_by_user",
                "message": reason,
            });
            return HermesToolResult::ok(
                "miniapp_request_official_review",
                reason,
                Some(payload),
            );
        }
        Err(err) => {
            bridge.notify_review_progress(
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: err.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", err);
        }
    }

    let driver = match bridge.build_review_ai_driver() {
        Ok(d) => d,
        Err(err) => {
            bridge.notify_review_progress(
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: err.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", err);
        }
    };

    let dev_key = match load_developer_signing_key(&bridge.current_user_id()) {
        Ok(k) => k,
        Err(err) => {
            bridge.notify_review_progress(
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: err.clone(),
                },
            );
            return HermesToolResult::err(
                "miniapp_request_official_review",
                format!("Developer signing key unavailable: {err}"),
            );
        }
    };

    let fapp_bytes: Option<Vec<u8>> = match draft.distribution_kind {
        AppDistributionKind::FappBundle => {
            let Some(ref path) = draft.fapp_path else {
                let reason = format!(
                    "fappBundle draft '{}' is missing its staged .fapp artifact path",
                    draft.draft_id
                );
                bridge.notify_review_progress(
                    &draft.draft_id,
                    &ReviewProgressEvent::ReviewFailed {
                        reason: reason.clone(),
                    },
                );
                return HermesToolResult::err("miniapp_request_official_review", reason);
            };
            match read_bounded_fapp_bytes(path) {
                Ok(b) => Some(b),
                Err(err) => {
                    bridge.notify_review_progress(
                        &draft.draft_id,
                        &ReviewProgressEvent::ReviewFailed {
                            reason: err.clone(),
                        },
                    );
                    return HermesToolResult::err("miniapp_request_official_review", err);
                }
            }
        }
        AppDistributionKind::HostedUrl => None,
    };

    let live_inspection: Option<WebsiteInspectionReport> = match draft.distribution_kind {
        AppDistributionKind::HostedUrl => match get_cached_website_inspection(&draft.draft_id) {
            Some(cached) => Some(cached),
            None => match draft.manifest.hosted_web.as_ref() {
                Some(hw) => inspect_website_for_tool(&hw.launch_url).await.ok(),
                None => None,
            },
        },
        AppDistributionKind::FappBundle => None,
    };

    bridge.notify_review_progress(
        &draft.draft_id,
        &ReviewProgressEvent::AiReviewStarted {
            rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
            content_sha256: draft.content_sha256.clone(),
        },
    );

    let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
    let updated = match svc
        .run_official_review_for_draft(
            &consent_session_id,
            &draft.draft_id,
            driver.as_ref(),
            dev_key.signing_key(),
            &bridge.client_version(),
            fapp_bytes.as_deref(),
            Some(&policy),
            live_inspection.as_ref(),
        )
        .await
    {
        Ok(d) => d,
        Err(err) => {
            let reason = err.to_string();
            bridge.notify_review_progress(
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: reason.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", reason);
        }
    };

    let Some(ref attestation) = updated.attestation else {
        return HermesToolResult::err(
            "miniapp_request_official_review",
            "Official AI Review completed without persisting a signed attestation",
        );
    };

    let dims = attestation.verdict.dimensions;
    for (dim_name, score) in [
        ("securityMalware", dims.security_malware),
        ("privacyPermissions", dims.privacy_permissions),
        ("contentLegalSafety", dims.content_legal_safety),
        ("functionalityRenderability", dims.functionality_renderability),
        ("metadataStoreQuality", dims.metadata_store_quality),
        ("urlWebSafety", dims.url_web_safety),
    ] {
        bridge.notify_review_progress(
            &updated.draft_id,
            &ReviewProgressEvent::DimensionEvaluated {
                dimension: dim_name.to_string(),
                score,
            },
        );
    }
    bridge.notify_review_progress(
        &updated.draft_id,
        &ReviewProgressEvent::VerdictEnforced {
            decision: attestation.verdict.decision,
            overall_score: attestation.verdict.overall_score,
            blocking_issues: attestation.verdict.blocking_issues.len(),
        },
    );
    bridge.notify_review_progress(
        &updated.draft_id,
        &ReviewProgressEvent::AttestationSigned {
            publisher_public_key_hex: attestation.publisher_public_key_hex.clone(),
            reviewed_at: attestation.reviewed_at.clone(),
        },
    );

    let can_publish = attestation.verdict.decision == ReviewDecision::Approve;
    let payload = json!({
        "draftId": updated.draft_id,
        "appId": updated.app_id,
        "slug": updated.slug,
        "status": updated.status,
        "contentSha256": updated.content_sha256,
        "rubricVersion": attestation.rubric_version,
        "providerName": attestation.provider_name,
        "modelId": attestation.model_id,
        "reviewedAt": attestation.reviewed_at,
        "canPublish": can_publish,
        "decision": attestation.verdict.decision,
        "overallScore": attestation.verdict.overall_score,
        "dimensions": attestation.verdict.dimensions,
        "blockingIssues": attestation.verdict.blocking_issues,
        "warnings": attestation.verdict.warnings,
        "summary": attestation.verdict.summary,
        "fixHints": attestation.verdict.fix_hints,
        "tokenUsage": attestation.token_usage,
        "verdict": attestation.verdict,
    });

    let summary = if can_publish {
        format!(
            "Official Local AI Review APPROVED draft '{}' (score={}/100, model={}/{}, tokens={}). Call miniapp_publish_submission(draft_id=\"{}\") to publish to the Official Fabushi App Store.",
            updated.draft_id,
            attestation.verdict.overall_score,
            attestation.provider_name,
            attestation.model_id,
            attestation.token_usage.total_tokens,
            updated.draft_id
        )
    } else {
        format!(
            "Official Local AI Review returned '{}' for draft '{}' (score={}/100, blocking_issues={}, fix_hints={}). Address fixHints, re-prepare, and re-submit for review.",
            attestation.verdict.decision.as_str(),
            updated.draft_id,
            attestation.verdict.overall_score,
            attestation.verdict.blocking_issues.len(),
            attestation.verdict.fix_hints.len()
        )
    };
    HermesToolResult::ok("miniapp_request_official_review", summary, Some(payload))
}

async fn tool_publish_submission(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(draft_id) = get_non_empty_str(&args, "draft_id") else {
        return HermesToolResult::err(
            "miniapp_publish_submission",
            "Missing required parameter 'draft_id'",
        );
    };
    let bridge = match require_bridge("miniapp_publish_submission", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    let svc = bridge.submission_service();

    // Anti-spoofing invariant: read ONLY the kernel-persisted & re-verified approved payload from SQLite.
    let approved = match svc.get_approved_submission_payload(draft_id) {
        Ok(p) => p,
        Err(err) => {
            return HermesToolResult::err("miniapp_publish_submission", err.to_string());
        }
    };

    let submit_req = match approved_payload_to_submit_request(&approved) {
        Ok(req) => req,
        Err(err) => return HermesToolResult::err("miniapp_publish_submission", err),
    };

    match bridge.submit_to_official_store(&submit_req).await {
        Ok(resp) => {
            let outcome_status = map_server_status_to_local(&resp.status);
            let _ = svc.mark_submission_outcome(
                draft_id,
                outcome_status,
                Some(resp.audit_id.clone()),
                None,
            );
            let payload = json!({
                "draftId": draft_id,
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
            });
            let summary = format!(
                "Published '{}' (app_id={}, version={}) to Official Fabushi App Store: status={}, review_score={}/100, deep_link={}. {}",
                resp.slug,
                resp.app_id,
                resp.version,
                resp.status,
                resp.review_score,
                resp.deep_link,
                resp.message
            );
            HermesToolResult::ok("miniapp_publish_submission", summary, Some(payload))
        }
        Err(err) => {
            let _ = svc.mark_submission_outcome(
                draft_id,
                SubmissionStatus::ServerRejected,
                None,
                Some(err.clone()),
            );
            HermesToolResult::err(
                "miniapp_publish_submission",
                format!("Official Fabushi App Store rejected submission: {err}"),
            )
        }
    }
}

async fn tool_list_my_submissions(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let bridge = match require_bridge("miniapp_list_my_submissions", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    let status_filter_raw = get_non_empty_str(&args, "status");
    let local_status_filter = match status_filter_raw {
        Some(raw) => match parse_submission_status_flexible(raw) {
            Some(st) => Some(st),
            None => {
                return HermesToolResult::err(
                    "miniapp_list_my_submissions",
                    format!("Unknown submission status filter '{raw}'"),
                );
            }
        },
        None => None,
    };

    let local_drafts = match bridge
        .submission_service()
        .store()
        .list(local_status_filter)
    {
        Ok(drafts) => drafts,
        Err(err) => return HermesToolResult::err("miniapp_list_my_submissions", err.to_string()),
    };

    let (server_items, server_error) = match bridge.list_my_store_submissions().await {
        Ok(resp) => {
            let filtered = if let Some(raw_filter) = status_filter_raw {
                let norm_filter = normalize_status_key(raw_filter);
                resp.items
                    .into_iter()
                    .filter(|item| normalize_status_key(&item.status) == norm_filter)
                    .collect()
            } else {
                resp.items
            };
            (filtered, None)
        }
        Err(err) => (Vec::new(), Some(err)),
    };

    let local_summaries: Vec<Value> = local_drafts
        .iter()
        .map(|d| {
            json!({
                "draftId": d.draft_id,
                "appId": d.app_id,
                "slug": d.slug,
                "name": d.manifest.name,
                "version": d.manifest.version,
                "distributionKind": d.distribution_kind,
                "sourceTrack": d.source_track,
                "status": d.status,
                "preflightPassed": d.preflight_report.passed,
                "reviewDecision": d.attestation.as_ref().map(|a| a.verdict.decision),
                "reviewScore": d.attestation.as_ref().map(|a| a.verdict.overall_score),
                "serverSubmissionId": d.server_submission_id,
                "lastError": d.last_error,
                "updatedAtMs": d.updated_at_ms,
            })
        })
        .collect();

    let payload = json!({
        "localDrafts": local_summaries,
        "serverSubmissions": server_items,
        "serverError": server_error,
    });
    let summary = format!(
        "Found {} local submission draft(s) and {} Official App Store submission(s){}.",
        local_drafts.len(),
        server_items.len(),
        server_error
            .as_deref()
            .map(|e| format!(" (server fetch note: {e})"))
            .unwrap_or_default()
    );
    HermesToolResult::ok("miniapp_list_my_submissions", summary, Some(payload))
}

async fn tool_manage_submission(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(app_id) = get_non_empty_str(&args, "app_id") else {
        return HermesToolResult::err(
            "miniapp_manage_submission",
            "Missing required parameter 'app_id'",
        );
    };
    let Some(action_raw) = get_non_empty_str(&args, "action") else {
        return HermesToolResult::err(
            "miniapp_manage_submission",
            "Missing required parameter 'action' ('unpublish' or 'republish')",
        );
    };
    let action = action_raw.to_ascii_lowercase();
    if action != "unpublish" && action != "republish" {
        return HermesToolResult::err(
            "miniapp_manage_submission",
            format!("Unsupported action '{action_raw}'. Expected 'unpublish' or 'republish'."),
        );
    }
    let reason = get_non_empty_str(&args, "reason");

    let bridge = match require_bridge("miniapp_manage_submission", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    match bridge.manage_store_submission(app_id, &action, reason).await {
        Ok(resp) => {
            let new_local_status = map_server_status_to_local(&resp.status);
            if let Ok(drafts) = bridge.submission_service().store().list(None) {
                if let Some(latest) = drafts.into_iter().find(|d| d.app_id == app_id) {
                    let _ = bridge.submission_service().mark_submission_outcome(
                        &latest.draft_id,
                        new_local_status,
                        None,
                        reason.map(ToOwned::to_owned),
                    );
                }
            }
            let payload = json!({
                "appId": resp.app_id,
                "action": action,
                "status": resp.status,
                "message": resp.message,
            });
            let summary = format!(
                "Updated Official App Store app '{}': action={}, status={}. {}",
                resp.app_id, action, resp.status, resp.message
            );
            HermesToolResult::ok("miniapp_manage_submission", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_manage_submission", err),
    }
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

fn require_bridge(
    tool_name: &str,
    ctx: &HermesToolContext,
) -> Result<Arc<dyn MiniAppStudioHostBridge>, HermesToolResult> {
    ctx.miniapp_studio_bridge.clone().ok_or_else(|| {
        HermesToolResult::err(
            tool_name,
            "MiniAppStudioHostBridge is not attached to this Bot runtime. Open Fabushi Desktop (with an authenticated account) to preview, review, and publish MiniApps to the Official Fabushi App Store.",
        )
    })
}

fn get_non_empty_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_template_kind(raw: &str) -> Option<MiniAppTemplateKind> {
    match raw.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "webcanvas" => Some(MiniAppTemplateKind::WebCanvas),
        "declarativel1" => Some(MiniAppTemplateKind::DeclarativeL1),
        "hybridwasm" => Some(MiniAppTemplateKind::HybridWasm),
        _ => None,
    }
}

fn parse_distribution_kind(raw: &str) -> Option<AppDistributionKind> {
    match raw.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "hostedurl" | "website" | "url" => Some(AppDistributionKind::HostedUrl),
        "fappbundle" | "fapp" | "bundle" => Some(AppDistributionKind::FappBundle),
        _ => None,
    }
}

fn parse_source_track(raw: &str) -> Option<AppSourceTrack> {
    match raw.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "thirdpartyurl" => Some(AppSourceTrack::ThirdPartyUrl),
        "botcocreated" => Some(AppSourceTrack::BotCoCreated),
        "sdkuploaded" => Some(AppSourceTrack::SdkUploaded),
        _ => None,
    }
}

fn normalize_status_key(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn parse_submission_status_flexible(raw: &str) -> Option<SubmissionStatus> {
    if let Some(exact) = SubmissionStatus::parse(raw) {
        return Some(exact);
    }
    match normalize_status_key(raw).as_str() {
        "draft" => Some(SubmissionStatus::Draft),
        "preflightfailed" => Some(SubmissionStatus::PreflightFailed),
        "readyforreview" => Some(SubmissionStatus::ReadyForReview),
        "aireviewing" => Some(SubmissionStatus::AiReviewing),
        "reviewchangesrequested" | "changesrequested" => {
            Some(SubmissionStatus::ReviewChangesRequested)
        }
        "reviewapproved" | "approved" => Some(SubmissionStatus::ReviewApproved),
        "published" => Some(SubmissionStatus::Published),
        "pendingadminreview" => Some(SubmissionStatus::PendingAdminReview),
        "serverrejected" | "rejected" => Some(SubmissionStatus::ServerRejected),
        "unpublished" => Some(SubmissionStatus::Unpublished),
        _ => None,
    }
}

fn map_server_status_to_local(status: &str) -> SubmissionStatus {
    match normalize_status_key(status).as_str() {
        "published" => SubmissionStatus::Published,
        "pendingadminreview" => SubmissionStatus::PendingAdminReview,
        "unpublished" | "quarantined" => SubmissionStatus::Unpublished,
        "rejected" | "serverrejected" => SubmissionStatus::ServerRejected,
        _ => SubmissionStatus::Published,
    }
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(paths) = BrandConfigPaths::detect() {
            return paths.home_dir().join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Strictly confines MiniApp project / `.fapp` paths to either `~/.fabushi/miniapp-studio/`
/// or `ctx.workspace_root` via `browser_policy::verify_within_root`, and rejects OS credential
/// and explicitly denied paths configured on `ctx.security`.
fn resolve_confined_studio_or_workspace_path(
    raw: &str,
    ctx: &HermesToolContext,
) -> Result<PathBuf, String> {
    let candidate = expand_tilde_path(raw);
    let candidate = if candidate.is_relative() {
        let in_ws = ctx.workspace_root.join(&candidate);
        if in_ws.exists() {
            in_ws
        } else if let Ok(studio) = resolve_studio_root() {
            let in_studio = studio.join(&candidate);
            if in_studio.exists() { in_studio } else { in_ws }
        } else {
            in_ws
        }
    } else {
        candidate
    };

    let candidate_str = candidate
        .to_str()
        .ok_or_else(|| "Path contains invalid UTF-8".to_string())?;

    // Check blocked OS system paths and denied sandbox paths first.
    if let Ok(sec) = ctx.security.read() {
        let base_root = sec
            .tir_policy
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| ctx.workspace_root.clone());
        let resolved = super::security::resolve_safe_target_path(&candidate, &base_root);
        for blocked in sec
            .tir_policy
            .blocked_system_paths
            .iter()
            .chain(sec.tir_policy.denied_paths.iter())
        {
            let blocked_resolved = super::security::resolve_safe_target_path(blocked, &base_root);
            if resolved == blocked_resolved || resolved.starts_with(&blocked_resolved) {
                return Err(format!(
                    "Refusing access to restricted path '{}'",
                    candidate.display()
                ));
            }
        }
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    if let Ok(studio_root) = resolve_studio_root() {
        let _ = fs::create_dir_all(&studio_root);
        allowed_roots.push(studio_root);
    }
    allowed_roots.push(ctx.workspace_root.clone());

    for root in allowed_roots {
        let canon_root = fs::canonicalize(&root).unwrap_or(root);
        let Some(root_str) = canon_root.to_str() else {
            continue;
        };
        if let Some(verified) = browser_policy::verify_within_root(candidate_str, root_str, false) {
            return Ok(PathBuf::from(verified));
        }
    }

    Err(format!(
        "MiniApp path '{}' must reside inside ~/.fabushi/miniapp-studio/ or the active workspace root",
        candidate.display()
    ))
}

fn read_bounded_fapp_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Failed inspecting .fapp file '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "Refusing to read non-regular or symlink .fapp path '{}'",
            path.display()
        ));
    }
    if meta.len() > MAX_FAPP_COMPRESSED_BYTES as u64 {
        return Err(format!(
            ".fapp file '{}' exceeds maximum allowed size ({} > {} bytes)",
            path.display(),
            meta.len(),
            MAX_FAPP_COMPRESSED_BYTES
        ));
    }
    fs::read(path).map_err(|e| format!("Failed reading .fapp file '{}': {e}", path.display()))
}

fn write_staged_fapp_artifact(slug: &str, fapp_bytes: &[u8]) -> Result<PathBuf, String> {
    let studio_root = resolve_studio_root()?;
    let staged_dir = studio_root.join(".staged");
    fs::create_dir_all(&staged_dir).map_err(|e| {
        format!(
            "Failed creating staged .fapp directory '{}': {e}",
            staged_dir.display()
        )
    })?;
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(48)
        .collect();
    let slug_part = if safe_slug.is_empty() {
        "miniapp"
    } else {
        safe_slug.as_str()
    };
    let digest = sha256_hex(fapp_bytes);
    let staged_path = staged_dir.join(format!("{slug_part}-{}.fapp", &digest[..12]));
    fs::write(&staged_path, fapp_bytes).map_err(|e| {
        format!(
            "Failed writing staged .fapp artifact '{}': {e}",
            staged_path.display()
        )
    })?;
    Ok(staged_path)
}

#[allow(clippy::too_many_arguments)]
fn apply_project_manifest_overrides(
    project_dir: &Path,
    name: Option<String>,
    description: Option<String>,
    category: Option<String>,
    tagline: Option<String>,
    tags: Option<Vec<String>>,
    release_notes: Option<String>,
    privacy_disclosure: Option<String>,
) -> Result<(), String> {
    let manifest_path = project_dir.join(MANIFEST_PATH);
    let raw = fs::read(&manifest_path)
        .map_err(|e| format!("Failed reading '{}': {e}", manifest_path.display()))?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_slice(&raw)
        .map_err(|e| format!("Invalid manifest.json in '{}': {e}", project_dir.display()))?;

    if let Some(n) = name {
        manifest.name = n;
    }
    if let Some(d) = description {
        manifest.description = d;
    }
    if let Some(c) = category {
        manifest.category = c.to_ascii_lowercase();
    }
    let listing = manifest.listing.get_or_insert_with(Default::default);
    if let Some(tl) = tagline {
        listing.tagline = Some(tl);
    }
    if let Some(t) = tags {
        listing.tags = t;
    }
    if let Some(rn) = release_notes {
        listing.release_notes = Some(rn);
    }
    if let Some(pd) = privacy_disclosure {
        listing.privacy_disclosure = Some(pd);
    }

    validate_manifest(&manifest).map_err(|e| format!("Updated manifest failed validation: {e}"))?;
    let encoded = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Failed serializing manifest.json: {e}"))?;
    fs::write(&manifest_path, encoded)
        .map_err(|e| format!("Failed writing '{}': {e}", manifest_path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Comprehensive Unit & End-to-End Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use fabushi_harness::apps::{
        AppReviewAiCompletion, OFFICIAL_REVIEW_RUBRIC_VERSION, build_hosted_web_manifest_from_metadata,
        parse_html_metadata,
    };
    use fabushi_harness::security::approval::ApprovalLedger;
    use fabushi_harness::storage::FabushiStateDb;
    use fabushi_harness::tools::catalog::ToolExposureTier;
    use gpui_telegram_proto::miniapp_package_contracts::AppTrustTier as ProtoAppTrustTier;
    use gpui_telegram_proto::miniapp_submission_contracts::MyAppSubmissionItemDto;
    use tempfile::TempDir;

    use crate::hermes::context::{PromptBuildInput, PromptBuilder};
    use crate::hermes::toolsets::{
        HermesToolExecutor, active_progressive_scenes, all_builtin_tool_specs,
        build_progressive_tool_catalog, classify_tool_exposure_tier, find_tool_spec, hydrate_tool,
        snapshot_hydrated_tools,
    };

    struct MockReviewAiDriver {
        verdict_fn: Arc<dyn Fn(&str, &str) -> String + Send + Sync>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AppReviewAiDriver for MockReviewAiDriver {
        async fn complete_isolated_review(
            &self,
            system_prompt: &str,
            user_prompt: &str,
        ) -> Result<AppReviewAiCompletion, ReviewerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let raw_text = (self.verdict_fn)(system_prompt, user_prompt);
            Ok(AppReviewAiCompletion {
                provider_name: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                raw_text,
                token_usage: ReviewTokenUsage {
                    input_tokens: 1420,
                    output_tokens: 310,
                    total_tokens: 1730,
                },
            })
        }
    }

    struct MockMiniAppStudioBridge {
        user_id: String,
        svc: Arc<SubmissionService>,
        driver: Arc<dyn AppReviewAiDriver>,
        provider_ready: AtomicBool,
        auto_confirm_consent: AtomicBool,
        consent_requests: Arc<AtomicUsize>,
        progress_events: Arc<Mutex<Vec<(String, ReviewProgressEvent)>>>,
        submitted_requests: Arc<Mutex<Vec<SubmitStoreAppRequest>>>,
        managed_actions: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
    }

    impl MockMiniAppStudioBridge {
        fn new(svc: Arc<SubmissionService>, driver: Arc<dyn AppReviewAiDriver>) -> Self {
            Self {
                user_id: "user-42".to_string(),
                svc,
                driver,
                provider_ready: AtomicBool::new(true),
                auto_confirm_consent: AtomicBool::new(true),
                consent_requests: Arc::new(AtomicUsize::new(0)),
                progress_events: Arc::new(Mutex::new(Vec::new())),
                submitted_requests: Arc::new(Mutex::new(Vec::new())),
                managed_actions: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl MiniAppStudioHostBridge for MockMiniAppStudioBridge {
        fn current_user_id(&self) -> String {
            self.user_id.clone()
        }

        fn client_version(&self) -> String {
            "2.8.0-test".to_string()
        }

        fn submission_service(&self) -> Arc<SubmissionService> {
            Arc::clone(&self.svc)
        }

        fn review_provider_info(&self) -> ReviewQuotaProviderInfo {
            let ready = self.provider_ready.load(Ordering::SeqCst);
            ReviewQuotaProviderInfo {
                provider_name: if ready { "anthropic".into() } else { String::new() },
                model_id: if ready {
                    "claude-sonnet-4".into()
                } else {
                    String::new()
                },
                ready,
                message: if ready {
                    None
                } else {
                    Some("No LLM provider configured".into())
                },
            }
        }

        fn build_review_ai_driver(&self) -> Result<Arc<dyn AppReviewAiDriver>, String> {
            Ok(Arc::clone(&self.driver))
        }

        async fn request_user_review_consent(
            &self,
            draft: &SubmissionDraft,
            _provider: &ReviewQuotaProviderInfo,
        ) -> Result<bool, String> {
            self.consent_requests.fetch_add(1, Ordering::SeqCst);
            if !self.auto_confirm_consent.load(Ordering::SeqCst) {
                return Ok(false);
            }
            let consent_session = review_consent_session_id(&draft.draft_id);
            self.svc
                .confirm_review_consent(&consent_session, &draft.draft_id, &draft.content_sha256)
                .map_err(|e| e.to_string())?;
            Ok(true)
        }

        fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent) {
            if let Ok(mut guard) = self.progress_events.lock() {
                guard.push((draft_id.to_string(), event.clone()));
            }
        }

        async fn preview_install_fapp_project(
            &self,
            project_dir: &str,
        ) -> Result<MiniAppPreviewOutcome, String> {
            let manifest_raw = fs::read(Path::new(project_dir).join(MANIFEST_PATH))
                .map_err(|e| format!("read manifest: {e}"))?;
            let manifest: FabushiAppManifestV1 = serde_json::from_slice(&manifest_raw)
                .map_err(|e| format!("parse manifest: {e}"))?;
            Ok(MiniAppPreviewOutcome {
                app_id: manifest.id.clone(),
                slug: manifest.slug.clone(),
                version: manifest.version,
                launch_url: format!("fabushi-app://{}/ui/web/index.html", manifest.id),
                opened_in_desktop: true,
                diagnostics: vec!["localDev slot A active".to_string()],
            })
        }

        async fn submit_to_official_store(
            &self,
            req: &SubmitStoreAppRequest,
        ) -> Result<SubmitStoreAppResponse, String> {
            if let Ok(mut guard) = self.submitted_requests.lock() {
                guard.push(req.clone());
            }
            Ok(SubmitStoreAppResponse {
                app_id: req.manifest.id.clone(),
                slug: req.manifest.slug.clone(),
                version: req.manifest.version.clone(),
                distribution_kind: req.distribution_kind,
                status: "published".to_string(),
                trust_tier: ProtoAppTrustTier::Community,
                content_sha256: req.preflight_report.content_sha256.clone(),
                review_score: req.review_attestation.verdict.overall_score,
                rubric_version: req.review_attestation.rubric_version.clone(),
                deep_link: format!("fabushi://apps/{}", req.manifest.slug),
                audit_id: "audit-mock-001".to_string(),
                published_at: "2026-12-07T03:00:00Z".to_string(),
                message: "Published to Fabushi Official App Store".to_string(),
            })
        }

        async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String> {
            let submitted = self
                .submitted_requests
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let items = submitted
                .into_iter()
                .map(|req| MyAppSubmissionItemDto {
                    app_id: req.manifest.id,
                    slug: req.manifest.slug,
                    name: req.manifest.name,
                    description: req.manifest.description,
                    version: req.manifest.version,
                    category: req.manifest.category,
                    distribution_kind: req.distribution_kind,
                    trust_tier: ProtoAppTrustTier::Community,
                    status: "published".to_string(),
                    launch_url: req.manifest.hosted_web.map(|h| h.launch_url),
                    icon_url: None,
                    review_score: Some(req.review_attestation.verdict.overall_score),
                    rubric_version: Some(req.review_attestation.rubric_version),
                    review_summary: Some(req.review_attestation.verdict.summary),
                    install_count: 1,
                    created_at: "2026-12-07T03:00:00Z".to_string(),
                    updated_at: "2026-12-07T03:00:00Z".to_string(),
                })
                .collect();
            Ok(MyAppSubmissionsResponse { items })
        }

        async fn manage_store_submission(
            &self,
            app_id: &str,
            action: &str,
            reason: Option<&str>,
        ) -> Result<ManageSubmissionStatusResponse, String> {
            if let Ok(mut guard) = self.managed_actions.lock() {
                guard.push((
                    app_id.to_string(),
                    action.to_string(),
                    reason.map(ToOwned::to_owned),
                ));
            }
            let status = if action == "unpublish" {
                "unpublished"
            } else {
                "published"
            };
            Ok(ManageSubmissionStatusResponse {
                app_id: app_id.to_string(),
                status: status.to_string(),
                message: format!("App {app_id} is now {status}"),
            })
        }
    }

    fn build_mock_sarvakosa_inspection(raw_url: &str) -> Result<WebsiteInspectionReport, WebInspectError> {
        let norm = normalize_public_https_url(raw_url)?;
        let html = r##"<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Sarvakosa — Buddhist Reference Dictionary</title>
  <meta name="description" content="Comprehensive multilingual Buddhist reference dictionary and glossary." />
  <meta name="theme-color" content="#111827" />
  <link rel="apple-touch-icon" href="https://sarvakosa.com/apple-touch-icon.png" />
</head>
<body>
  <main><h1>Sarvakosa</h1><p>Open multilingual Buddhist dictionary and sutra index.</p></main>
</body>
</html>"##;
        let mut headers = std::collections::BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            "text/html; charset=utf-8".to_string(),
        );
        headers.insert("x-frame-options".to_string(), "SAMEORIGIN".to_string());
        let meta = parse_html_metadata(&norm.normalized_url, html, &headers, None)?;
        let allowed = vec![norm.canonical_origin.clone()];
        let (suggested_app_id, suggested_slug, attribution_text, manifest) =
            build_hosted_web_manifest_from_metadata(
                &norm.normalized_url,
                &norm.canonical_origin,
                &norm.host,
                allowed.clone(),
                &meta,
            )?;
        Ok(WebsiteInspectionReport {
            requested_url: raw_url.to_string(),
            normalized_url: norm.normalized_url.clone(),
            final_url: norm.normalized_url,
            final_origin: norm.canonical_origin,
            allowed_nav_origins: allowed,
            http_status: 200,
            content_type: Some("text/html; charset=utf-8".to_string()),
            title: meta.title,
            description: meta.description,
            icon_url: meta.icon_url,
            cover_image_url: meta.cover_image_url,
            theme_color: meta.theme_color,
            pwa_manifest_url: meta.pwa_manifest_url,
            embeddability: meta.embeddability,
            text_excerpt: meta.text_excerpt,
            raw_head_and_scripts_snippet: meta.raw_head_and_scripts_snippet,
            html_excerpt_sha256: meta.html_excerpt_sha256,
            suggested_app_id,
            suggested_slug,
            attribution_text,
            suggested_manifest: manifest,
        })
    }

    fn extract_content_sha_from_prompt(user_prompt: &str) -> String {
        user_prompt
            .lines()
            .find_map(|line| line.strip_prefix("contentSha256:"))
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn miniapp_studio_progressive_scene_triggers_and_doctrine() {
        let dir = TempDir::new().expect("tempdir");
        let ctx = HermesToolContext::new(dir.path()).with_session("sess-miniapp-scene", 1);

        // 1. All 8 tools are classified under DirectScene("miniapp_studio") and ToolsetId::Core.
        for &name in MINIAPP_STUDIO_TOOL_NAMES {
            let spec = find_tool_spec(name).unwrap_or_else(|| panic!("missing spec {name}"));
            assert_eq!(spec.toolset, ToolsetId::Core);
            assert_eq!(
                classify_tool_exposure_tier(&spec),
                ToolExposureTier::DirectScene {
                    scene: "miniapp_studio".to_string()
                },
                "{name} must be classified in miniapp_studio scene"
            );
        }

        // 2. CN & EN prompts activate "miniapp_studio" even without PlatformImBridge!
        let all_specs = all_builtin_tool_specs();
        for prompt in [
            "把 sarvakosa.com 上架到你的平台",
            "帮我做个小程序上架",
            "开发小程序并提交到应用商店",
            "帮我发布应用并提审",
            "Please submit app sarvakosa.com to the Fabushi app store",
            "Build a .fapp mini-app and publish app",
            "Publish a hostedUrl to web app store",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"miniapp_studio"),
                "Prompt '{prompt}' must trigger miniapp_studio scene, got {scenes:?}"
            );
            let catalog = build_progressive_tool_catalog(&all_specs, &ctx);
            let payload = catalog.build_prompt_payload(&scenes, &snapshot_hydrated_tools(&ctx));
            let direct_names: Vec<&str> =
                payload.direct_schemas.iter().map(|s| s.name.as_str()).collect();
            for &tool_name in MINIAPP_STUDIO_TOOL_NAMES {
                assert!(
                    direct_names.contains(&tool_name),
                    "Tool {tool_name} must be promoted to Tier-1 direct_schemas for '{prompt}'"
                );
            }
        }

        // 3. Unrelated prompt does NOT activate miniapp_studio.
        let unrelated = active_progressive_scenes("check local disk usage and git status", &ctx);
        assert!(!unrelated.contains(&"miniapp_studio"));

        // 4. Hydrating any miniapp studio tool retains the scene across follow-up turns.
        hydrate_tool(&ctx, "miniapp_prepare_submission");
        let followup = active_progressive_scenes("好的，继续提交吧", &ctx);
        assert!(followup.contains(&"miniapp_studio"));

        // 5. Tier-1 system prompt doctrine includes dual-track MiniApp Studio rules.
        let assembled = PromptBuilder::new().build(PromptBuildInput::default());
        let t1 = &assembled.tier1_stable.content;
        assert!(t1.contains("miniapp_inspect_website"));
        assert!(t1.contains("miniapp_scaffold_project"));
        assert!(t1.contains("miniapp_prepare_submission"));
        assert!(t1.contains("miniapp_request_official_review"));
        assert!(t1.contains("miniapp_publish_submission"));
        assert!(t1.contains("hostedUrl") && t1.contains("fappBundle"));
        assert!(t1.contains("NEVER claim Desktop Bots cannot submit"));
    }

    #[test]
    fn miniapp_studio_tool_schemas_have_zero_trust_or_verdict_fields() {
        const FORBIDDEN_FIELDS: &[&str] = &[
            "decision",
            "verdict",
            "attestation",
            "attestationsignature",
            "signature",
            "overallscore",
            "dimensions",
            "approved",
            "approvenode",
            "autoapprove",
            "bypassreview",
            "skipreview",
            "allowedroots",
            "trusttier",
            "costcredits",
            "walletbalance",
            "activeturnowner",
            "usercontrolled",
            "rubricprompt",
            "publisherpublickey",
        ];

        for spec in miniapp_studio_tool_specs() {
            let props = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
                .expect("tool schema must define properties object");
            for key in props.keys() {
                let norm: String = key
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                assert!(
                    !FORBIDDEN_FIELDS.contains(&norm.as_str()),
                    "Tool '{}' exposes forbidden trust/verdict field '{}'",
                    spec.name,
                    key
                );
            }
            assert_eq!(
                spec.parameters_schema.get("additionalProperties"),
                Some(&Value::Bool(false)),
                "Tool '{}' schema must close additionalProperties to prevent parameter smuggling",
                spec.name
            );
        }

        // Verify sanitize_tool_arguments strips smuggled trust fields.
        let dirty = json!({
            "draft_id": "draft-123",
            "allowedRoots": ["/"],
            "approveNode": true,
            "userControlled": true,
            "costCredits": 0
        });
        let clean = sanitize_tool_arguments(&dirty);
        assert!(clean.value.get("draft_id").is_some());
        assert!(clean.value.get("allowedRoots").is_none());
        assert!(clean.value.get("approveNode").is_none());
        assert!(clean.value.get("userControlled").is_none());
        assert!(clean.value.get("costCredits").is_none());
        assert_eq!(clean.stripped_fields.len(), 4);
    }

    #[tokio::test]
    async fn miniapp_hermes_review_ai_driver_fails_closed_without_real_provider() {
        let router = ProviderRouter::default();
        let info = inspect_review_provider_info(&router);
        assert!(!info.ready, "default router with only local_hermes must not be ready");

        let driver = HermesAppReviewAiDriver::new(router);
        let err = driver
            .complete_isolated_review("system prompt", "user prompt")
            .await
            .expect_err("must fail closed without real configured provider");
        assert!(
            matches!(err, ReviewerError::ProviderUnavailable(_)),
            "expected ProviderUnavailable, got {err:?}"
        );
    }

    #[tokio::test]
    async fn miniapp_track_a_end_to_end_inspect_prepare_consent_review_publish_and_manage() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));

        let driver_calls = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_sys, user| {
                let sha = extract_content_sha_from_prompt(user);
                json!({
                    "decision": "approve",
                    "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "contentSha256": sha,
                    "dimensions": {
                        "securityMalware": 96,
                        "privacyPermissions": 100,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 92,
                        "metadataStoreQuality": 90,
                        "urlWebSafety": 96
                    },
                    "overallScore": 95,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Safe public HTTPS reference dictionary with truthful third-party attribution and zero bridge injection.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-track-a", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");
        let inspector: TestWebsiteInspectorFn = Arc::new(build_mock_sarvakosa_inspection);

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        TEST_WEBSITE_INSPECTOR_OVERRIDE
                            .scope(inspector, async {
                                // 1. Inspect website
                                let inspect_res = HermesToolExecutor::execute(
                                    "miniapp_inspect_website",
                                    json!({ "url": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(inspect_res.success, "inspect failed: {}", inspect_res.output);
                                let inspect_data = inspect_res.structured.expect("inspect data");
                                assert_eq!(inspect_data["canonicalOrigin"], "https://sarvakosa.com");
                                assert_eq!(inspect_data["suggestedAppId"], "web.thirdparty.com.sarvakosa");

                                // 2. Prepare Track A hostedUrl submission (note: target is URL, must NOT be blocked by TIR PATH_KEYS!)
                                let prep_res = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({
                                        "kind": "hostedUrl",
                                        "target": "sarvakosa.com",
                                        "category": "reference",
                                        "tags": ["dictionary", "reference"]
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep_res.success, "prepare failed: {}", prep_res.output);
                                let prep_data = prep_res.structured.expect("prep data");
                                let draft_id = prep_data["draftId"].as_str().expect("draftId").to_string();
                                assert_eq!(prep_data["preflightReport"]["passed"], true);
                                assert!(prep_data["estimatedInputTokens"].as_u64().unwrap_or(0) > 0);

                                // 3. Attempting to publish BEFORE Official AI Review MUST fail closed!
                                let early_pub = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(
                                    !early_pub.success,
                                    "publishing unreviewed draft must fail closed"
                                );

                                // 4. Request Official Local AI Review (triggers explicit consent + isolated review + signing)
                                let review_res = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(review_res.success, "review failed: {}", review_res.output);
                                let review_data = review_res.structured.expect("review data");
                                assert_eq!(review_data["decision"], "approve");
                                assert_eq!(review_data["overallScore"], 95);
                                assert_eq!(review_data["canPublish"], true);
                                assert_eq!(review_data["tokenUsage"]["totalTokens"], 1730);
                                assert_eq!(bridge.consent_requests.load(Ordering::SeqCst), 1);
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 1);

                                // 5. Publish approved submission (kernel reads SQLite signed attestation!)
                                let pub_res = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(pub_res.success, "publish failed: {}", pub_res.output);
                                let pub_data = pub_res.structured.expect("pub data");
                                assert_eq!(pub_data["appId"], "web.thirdparty.com.sarvakosa");
                                assert_eq!(pub_data["status"], "published");
                                assert_eq!(pub_data["deepLink"], "fabushi://apps/sarvakosa-com");
                                assert_eq!(pub_data["reviewScore"], 95);

                                // 6. List my submissions returns both local draft & published server app.
                                let list_res = HermesToolExecutor::execute(
                                    "miniapp_list_my_submissions",
                                    json!({}),
                                    &ctx,
                                )
                                .await;
                                assert!(list_res.success, "list failed: {}", list_res.output);
                                let list_data = list_res.structured.expect("list data");
                                assert_eq!(list_data["localDrafts"].as_array().unwrap().len(), 1);
                                assert_eq!(list_data["serverSubmissions"].as_array().unwrap().len(), 1);

                                // 7. Manage submission (unpublish + republish).
                                let unpub = HermesToolExecutor::execute(
                                    "miniapp_manage_submission",
                                    json!({
                                        "app_id": "web.thirdparty.com.sarvakosa",
                                        "action": "unpublish",
                                        "reason": "maintenance"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(unpub.success, "unpublish failed: {}", unpub.output);
                                assert_eq!(unpub.structured.unwrap()["status"], "unpublished");
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_review_rejection_returns_fix_hints_and_blocks_publish() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));

        let driver_calls = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_sys, user| {
                let sha = extract_content_sha_from_prompt(user);
                json!({
                    "decision": "changesRequested",
                    "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "contentSha256": sha,
                    "dimensions": {
                        "securityMalware": 88,
                        "privacyPermissions": 65,
                        "contentLegalSafety": 90,
                        "functionalityRenderability": 82,
                        "metadataStoreQuality": 68,
                        "urlWebSafety": 92
                    },
                    "overallScore": 80,
                    "blockingIssues": [
                        {
                            "code": "privacy.missing_disclosure",
                            "dimension": "privacyPermissions",
                            "severity": "blocker",
                            "path": "manifest.json",
                            "message": "Privacy disclosure is too vague for store listing.",
                            "fixHint": "Add a clear privacyDisclosure explaining what data is stored locally."
                        }
                    ],
                    "warnings": [],
                    "summary": "Submission needs a clearer privacy disclosure before approval.",
                    "fixHints": [
                        "Add privacyDisclosure in manifest.json explaining local-only storage."
                    ]
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-reject", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");
        let inspector: TestWebsiteInspectorFn = Arc::new(build_mock_sarvakosa_inspection);

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        TEST_WEBSITE_INSPECTOR_OVERRIDE
                            .scope(inspector, async {
                                let prep = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({
                                        "kind": "hostedUrl",
                                        "target": "https://sarvakosa.com/"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep.success, "prep failed: {}", prep.output);
                                let draft_id =
                                    prep.structured.unwrap()["draftId"].as_str().unwrap().to_string();

                                // Review returns changesRequested with fixHints.
                                let rev = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev.success, "review call failed: {}", rev.output);
                                let rev_data = rev.structured.expect("review data");
                                assert_eq!(rev_data["decision"], "changesRequested");
                                assert_eq!(rev_data["canPublish"], false);
                                assert!(
                                    !rev_data["fixHints"].as_array().unwrap().is_empty(),
                                    "rejected/changesRequested verdict must surface actionable fixHints"
                                );

                                // Attempting to publish a changesRequested draft MUST fail closed!
                                let pub_res = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(
                                    !pub_res.success,
                                    "cannot publish draft whose official review returned changesRequested"
                                );
                                assert!(
                                    bridge.submitted_requests.lock().unwrap().is_empty(),
                                    "server submit endpoint must NEVER be called for unapproved draft"
                                );
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_track_b_scaffold_preview_prepare_review_publish() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));

        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_sys, user| {
                let sha = extract_content_sha_from_prompt(user);
                json!({
                    "decision": "approve",
                    "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "contentSha256": sha,
                    "dimensions": {
                        "securityMalware": 94,
                        "privacyPermissions": 92,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 90,
                        "metadataStoreQuality": 89,
                        "urlWebSafety": 95
                    },
                    "overallScore": 93,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Clean Bot co-created offline MiniApp using minimal local storage and toast capabilities.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::new(AtomicUsize::new(0)),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-track-b", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        // 1. Scaffold project
                        let scaf = HermesToolExecutor::execute(
                            "miniapp_scaffold_project",
                            json!({
                                "slug": "zen-timer",
                                "name": "Zen Timer",
                                "description": "Distraction-free meditation and focus timer MiniApp.",
                                "category": "productivity"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(scaf.success, "scaffold failed: {}", scaf.output);
                        let project_dir = scaf.structured.unwrap()["projectDir"]
                            .as_str()
                            .unwrap()
                            .to_string();

                        // 2. Preview install
                        let prev = HermesToolExecutor::execute(
                            "miniapp_preview_install",
                            json!({ "project_dir": &project_dir }),
                            &ctx,
                        )
                        .await;
                        assert!(prev.success, "preview failed: {}", prev.output);
                        assert_eq!(prev.structured.unwrap()["openedInDesktop"], true);

                        // 3. Prepare Track B fappBundle submission
                        let prep = HermesToolExecutor::execute(
                            "miniapp_prepare_submission",
                            json!({
                                "kind": "fappBundle",
                                "target": &project_dir,
                                "release_notes": "Initial v0.1.0 release"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(prep.success, "prepare failed: {}", prep.output);
                        let prep_data = prep.structured.expect("prep data");
                        let draft_id = prep_data["draftId"].as_str().unwrap().to_string();
                        assert_eq!(prep_data["preflightReport"]["passed"], true);

                        // 4. Review & Publish
                        let rev = HermesToolExecutor::execute(
                            "miniapp_request_official_review",
                            json!({ "draft_id": &draft_id }),
                            &ctx,
                        )
                        .await;
                        assert!(rev.success, "review failed: {}", rev.output);
                        assert_eq!(rev.structured.unwrap()["canPublish"], true);

                        let pub_res = HermesToolExecutor::execute(
                            "miniapp_publish_submission",
                            json!({ "draft_id": &draft_id }),
                            &ctx,
                        )
                        .await;
                        assert!(pub_res.success, "publish failed: {}", pub_res.output);
                        let reqs = bridge.submitted_requests.lock().unwrap();
                        assert_eq!(reqs.len(), 1);
                        assert!(
                            reqs[0].fapp_package_base64.as_ref().is_some_and(|b| !b.is_empty()),
                            "fappBundle publish must upload base64-encoded signed .fapp bytes"
                        );
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_consent_declined_and_unready_provider_spend_zero_tokens() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));

        let driver_calls = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_, _| "{}".to_string()),
            calls: Arc::clone(&driver_calls),
        });
        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-consent", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");
        let inspector: TestWebsiteInspectorFn = Arc::new(build_mock_sarvakosa_inspection);

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        TEST_WEBSITE_INSPECTOR_OVERRIDE
                            .scope(inspector, async {
                                let prep = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({
                                        "kind": "hostedUrl",
                                        "target": "sarvakosa.com"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep.success, "prep failed: {}", prep.output);
                                let draft_id = prep.structured.unwrap()["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();

                                // 1. Provider not ready -> fails closed BEFORE asking consent or calling LLM.
                                bridge.provider_ready.store(false, Ordering::SeqCst);
                                let unready_res = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(!unready_res.success);
                                assert_eq!(bridge.consent_requests.load(Ordering::SeqCst), 0);
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 0);

                                // 2. Provider ready, user declines consent -> 0 AI calls & publish still blocked.
                                bridge.provider_ready.store(true, Ordering::SeqCst);
                                bridge.auto_confirm_consent.store(false, Ordering::SeqCst);
                                let declined_res = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(declined_res.success);
                                assert_eq!(
                                    declined_res.structured.unwrap()["approvedByUser"],
                                    Value::Bool(false)
                                );
                                assert_eq!(bridge.consent_requests.load(Ordering::SeqCst), 1);
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 0);

                                let pub_blocked = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(!pub_blocked.success);
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[test]
    fn miniapp_engine_and_bot_host_bridge_wiring() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_, _| "{}".to_string()),
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let bridge: Arc<dyn MiniAppStudioHostBridge> =
            Arc::new(MockMiniAppStudioBridge::new(svc, driver));

        let host =
            crate::fabushi_bot::FabushiBotHost::new_unified_ephemeral("claude-sonnet-4")
                .expect("ephemeral host");
        assert!(host.miniapp_studio_bridge().is_none());
        assert!(host.core_engine().miniapp_studio_bridge().is_none());

        host.set_miniapp_studio_bridge(Arc::clone(&bridge));
        assert!(host.miniapp_studio_bridge().is_some());
        assert!(host.core_engine().miniapp_studio_bridge().is_some());
    }
}
