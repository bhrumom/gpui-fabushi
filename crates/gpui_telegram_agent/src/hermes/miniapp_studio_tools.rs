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
//! - `miniapp_publish_submission` (and `auto_publish` inside `miniapp_request_official_review`) reads
//!   ONLY the kernel-persisted signed attestation from `SubmissionService::get_approved_submission_payload`,
//!   re-verifying SHA-256 and Ed25519 signature.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use fabushi_harness::apps::{
    AppDistributionKind, AppReviewAiCompletion, AppReviewAiDriver, AppReviewBadgeSpec,
    AppSourceTrack, AppStoreListingSpec, AppTrustTier, ApprovedSubmissionPayload,
    DeveloperSigningKey, DeveloperSigningKeyStore, DomainVerificationMethod, FabushiAppManifestV1,
    FappVerificationPolicy, InteractiveAssetKind, InteractivePackageInput, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, MAX_FAPP_SINGLE_FILE_BYTES,
    MiniAppFileChangeKind as HarnessMiniAppFileChangeKind,
    MiniAppFileDiff as HarnessMiniAppFileDiff, MiniAppRevisionTree, MiniAppScaffoldRequest,
    MiniAppTemplateKind, MiniAppUpgradeDiffReport, OFFICIAL_REVIEW_RUBRIC_VERSION,
    PermissionDiffReport, PreflightAnalysis, REVIEW_CONSENT_TOOL_NAME, ReviewDecision,
    ReviewProgressEvent, ReviewTokenUsage, ReviewerError, SubmissionDraft, SubmissionError,
    SubmissionService, SubmissionStatus, WebInspectError, WebsiteDraftOverrides,
    WebsiteInspectionReport, build_interactive_fapp_package, canonicalize_verifiable_domain,
    compute_tree_diff, default_miniapp_studio_root, detect_interactive_spec_from_html,
    format_review_error_message_friendly, format_reviewer_error_friendly, inspect_website_url,
    is_excluded_package_entry, normalize_public_https_url,
    normalize_threejs_vendor_urls_for_fapp, pack_miniapp_project_for_store,
    run_official_ai_review_with_diff, run_preflight_fapp, run_preflight_hosted_url,
    scaffold_miniapp_project, sha256_hex, validate_manifest, validate_safe_archive_rel_path,
};
use fabushi_harness::apps::category::normalize_miniapp_category;
use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::security::approval::{
    ApprovalCheckResult, canonical_args_sha256, sanitize_tool_arguments,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind as ProtoAppDistributionKind, AppSourceTrack as ProtoAppSourceTrack,
    FabushiAppManifestV1 as ProtoFabushiAppManifestV1,
};
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest,
    MiniAppChannelUpdateResponse, MiniAppCommitRequest, MiniAppCommitResponse, MiniAppDiffResponse,
    MiniAppFileChangeKind as ProtoMiniAppFileChangeKind, MiniAppForkRequest, MiniAppForkResponse,
    MiniAppGitHubLinkRequest, MiniAppReleaseChannel, MiniAppRepoInfoDto, MiniAppRevertRequest,
    MiniAppRevisionsResponse, MiniAppTreeResponse,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    DomainChallengeDto, LocalAiReviewAttestationDto, ManageSubmissionStatusResponse,
    MyAppSubmissionsResponse, MyVerifiedDomainsResponse, PreflightReportDto, ReviewDecisionDto,
    ReviewDimensionScoresDto, ReviewTokenUsageDto, ReviewVerdictDto, SubmitStoreAppRequest,
    SubmitStoreAppResponse, UpgradeDiffSummaryDto, VerifyDomainChallengeResponse,
};
use gpui_telegram_proto::moderation_contracts::ContentVisibility;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::mcp::ToolRiskLevel;

use super::miniapp_repo_tools::{
    execute_miniapp_repo_tool, is_miniapp_repo_tool, miniapp_repo_tool_specs,
};
use super::providers::{
    ApiMode, ProviderChatMessage, ProviderError, ProviderRequest, ProviderRouter, SystemPromptTier,
};
use super::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};

/// All 19 progressive Bot MiniApp Studio, Interactive 3D/Game Packager, Domain Ownership
/// Verification, Official Store Publishing & Repo/Lifecycle tool names.
pub const MINIAPP_STUDIO_TOOL_NAMES: &[&str] = &[
    "miniapp_inspect_website",
    "miniapp_create_domain_challenge",
    "miniapp_verify_domain_challenge",
    "miniapp_list_verified_domains",
    "miniapp_scaffold_project",
    "miniapp_preview_install",
    "miniapp_package_interactive_asset",
    "miniapp_prepare_submission",
    "miniapp_request_official_review",
    "miniapp_publish_submission",
    "miniapp_list_my_submissions",
    "miniapp_manage_submission",
    "miniapp_repo_history",
    "miniapp_repo_diff",
    "miniapp_repo_checkpoint",
    "miniapp_bump_version",
    "miniapp_manage_channels",
    "miniapp_fork_app",
    "miniapp_github_sync",
];

/// Returns `true` if `name` is one of the 19 built-in MiniApp Studio, Store & Repo tools.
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
// Canonical Host Bridge Contract (locked 1:1 with `desktop-studio` & `server-repo`)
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

/// Originating chat and orchestration context attached to a human review-quota consent request
/// so Desktop renders an inline authorization card inside the active conversation rather than
/// popping up a modal dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewConsentContext {
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub session_id: String,
    pub auto_publish: bool,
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
    /// Must NOT auto-approve on LLM's behalf! Surfaces the explicit consent prompt and awaits
    /// user approval (which calls `SubmissionService::confirm_review_consent`), or returns `Ok(false)` if declined/timed out.
    async fn request_user_review_consent(
        &self,
        draft: &SubmissionDraft,
        provider: &ReviewQuotaProviderInfo,
    ) -> Result<bool, String>;
    /// Chat-routed variant of [`Self::request_user_review_consent`] carrying originating chat/bot/session
    /// metadata and whether passing review will automatically publish to the Official App Store.
    ///
    /// Default implementation delegates to [`Self::request_user_review_consent`] for mock/headless compatibility.
    fn request_user_review_consent_in_chat<'a>(
        &'a self,
        draft: &'a SubmissionDraft,
        provider: &'a ReviewQuotaProviderInfo,
        consent_ctx: &'a ReviewConsentContext,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        let _ = consent_ctx;
        self.request_user_review_consent(draft, provider)
    }
    /// Notify Desktop UI of live review progress / store refresh / draft status update.
    fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent);
    /// Chat-routed variant of [`Self::notify_review_progress`] so Desktop updates the inline
    /// authorization/progress card inside the originating conversation.
    fn notify_review_progress_in_chat(
        &self,
        chat_id: Option<i64>,
        draft_id: &str,
        event: &ReviewProgressEvent,
    ) {
        let _ = chat_id;
        self.notify_review_progress(draft_id, event);
    }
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

    // --- Cloud MiniApp Repo, Versioning, Channels, GitHub Sync & Fork ---

    /// Fetch cloud repository summary metadata for `app_id`.
    async fn get_repo_info(&self, app_id: &str) -> Result<MiniAppRepoInfoDto, String> {
        let _ = app_id;
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// List cloud revision history for `app_id`.
    async fn list_repo_revisions(&self, app_id: &str) -> Result<MiniAppRevisionsResponse, String> {
        let _ = app_id;
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Fetch cloud file tree & contents for `app_id` at `rev_id` (or `HEAD` when `None`).
    async fn get_repo_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppTreeResponse, String> {
        let _ = (app_id, rev_id);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Compute file diffs, permission diff, and suggested release notes between two cloud revisions.
    async fn get_repo_diff(
        &self,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<MiniAppDiffResponse, String> {
        let _ = (app_id, from_rev_id, to_rev_id);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Commit file upserts and deletes to `app_id`'s cloud repository.
    async fn commit_repo_changes(
        &self,
        app_id: &str,
        req: &MiniAppCommitRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Non-destructively revert `app_id`'s cloud repository to an earlier revision.
    async fn revert_repo_revision(
        &self,
        app_id: &str,
        req: &MiniAppRevertRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Bump SemVer & release notes on `app_id`'s cloud repository.
    async fn bump_repo_version(
        &self,
        app_id: &str,
        req: &MiniAppBumpVersionRequest,
    ) -> Result<MiniAppBumpVersionResponse, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Update `stable` or `beta` channel pointer to a verified published version (supports instant rollback).
    async fn update_app_channel(
        &self,
        app_id: &str,
        req: &MiniAppChannelUpdateRequest,
    ) -> Result<MiniAppChannelUpdateResponse, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Link/update GitHub `repositoryUrl` and `allowRemix` settings on `app_id`'s cloud repository.
    async fn update_repo_github_settings(
        &self,
        app_id: &str,
        req: &MiniAppGitHubLinkRequest,
    ) -> Result<MiniAppRepoInfoDto, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }
    /// Fork/remix an `allowRemix: true` Store app into a new user-owned MiniApp repository.
    async fn fork_store_app(
        &self,
        app_id: &str,
        req: &MiniAppForkRequest,
    ) -> Result<MiniAppForkResponse, String> {
        let _ = (app_id, req);
        Err("MiniApp repo operation not supported on this host".to_string())
    }

    // --- Cryptographic Domain Ownership Verification (Track A Public Store) ---

    /// Creates (or retrieves an active) domain ownership verification challenge for `host_or_url`.
    async fn create_domain_challenge(&self, host_or_url: &str) -> Result<DomainChallengeDto, String> {
        let _ = host_or_url;
        Err("Domain ownership verification not supported on this host".to_string())
    }
    /// Triggers live SSRF-hardened domain ownership verification for `challenge_id`.
    async fn verify_domain_challenge(
        &self,
        challenge_id: &str,
        method: Option<&str>,
    ) -> Result<VerifyDomainChallengeResponse, String> {
        let _ = (challenge_id, method);
        Err("Domain ownership verification not supported on this host".to_string())
    }
    /// Lists the authenticated user's active verified domains and re-verification deadlines.
    async fn list_my_verified_domains(&self) -> Result<MyVerifiedDomainsResponse, String> {
        Err("Domain ownership verification not supported on this host".to_string())
    }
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
// Tool Specs (19 Progressive MiniApp Studio Tools — ZERO Trust/Verdict Fields)
// ---------------------------------------------------------------------------

/// Returns all 19 built-in `HermesToolSpec` definitions for Fabushi MiniApp Studio, Domain
/// Ownership Verification, Official Store Publishing, and Cloud/Local Repo Lifecycle management.
///
/// Registered under `ToolsetId::Core` (so Desktop Bots are never blocked by server-only `PlatformIm`
/// restrictions) and exposed progressively via the `"miniapp_studio"` scene.
pub fn miniapp_studio_tool_specs() -> Vec<HermesToolSpec> {
    let mut specs = vec![
        HermesToolSpec::new(
            "miniapp_inspect_website",
            ToolsetId::Core,
            "Safely inspect a public HTTPS website URL (e.g. sarvakosa.com): normalizes URL, validates public HTTPS/SSRF rules, extracts title, description, canonical origin, icon, cover, embeddability, attribution, and suggested app_id/slug, and returns 2-path workflow guidance (Personal Web Shortcut for third-party sites vs Domain Ownership Verification + Human Review for Fabushi Public Store).",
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
            "miniapp_create_domain_challenge",
            ToolsetId::Core,
            "Create (or retrieve an active) cryptographic domain ownership verification challenge for a public HTTPS domain before submitting a hostedUrl website to the Fabushi Public App Store. Returns challenge_id, verification token, expiry, and placement instructions for .well-known/fabushi-site-verification.txt, DNS TXT _fabushi-verify.<host>, and HTML <head> <meta name=\"fabushi-site-verification\">.",
            json!({
                "type": "object",
                "properties": {
                    "host_or_url": {
                        "type": "string",
                        "description": "Public HTTPS domain or URL owned by the publisher (e.g. 'sarvakosa.com' or 'https://sarvakosa.com/')."
                    }
                },
                "required": ["host_or_url"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_verify_domain_challenge",
            ToolsetId::Core,
            "Run live SSRF-hardened cryptographic verification for an active domain ownership challenge after placing the token via .well-known file/JSON, DNS TXT (_fabushi-verify.<host>), or HTML <head> <meta>. Passing unlocks Track A public store submission for that domain.",
            json!({
                "type": "object",
                "properties": {
                    "challenge_id": {
                        "type": "string",
                        "description": "Challenge ID returned by miniapp_create_domain_challenge (e.g. 'chg_...')."
                    },
                    "method": {
                        "type": "string",
                        "enum": ["well_known_file", "well_known_json", "dns_txt", "html_meta"],
                        "description": "Optional verification method ('well_known_file', 'well_known_json', 'dns_txt', or 'html_meta'). Omit to let the server probe all supported proof methods automatically."
                    }
                },
                "required": ["challenge_id"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_list_verified_domains",
            ToolsetId::Core,
            "List the authenticated user's verified domains (with proof method, status, verified_at, and 90-day reverify_due_at) eligible for Track A Fabushi Public App Store publishing.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "miniapp_scaffold_project",
            ToolsetId::Core,
            "Scaffold a new Bot co-created .fapp MiniApp, Three.js 3D Scene, 3D/2D Game, or 2D Animation project inside ~/.fabushi/miniapp-studio/<slug>/ with manifest.json (including interactive & tour metadata), ui/web/index.html (auto-generates an offline Three.js r180 3D scene starter implementing window.__FABUSHI_TOUR__ when asset_kind is \"scene3d\" or \"game3d\", or an HTML5 Canvas game starter when category is \"game\"), ui/schema.json, SVG icon, and README.",
            json!({
                "type": "object",
                "properties": {
                    "slug": {
                        "type": "string",
                        "description": "Lowercase URL-safe slug (e.g. 'pomodoro-timer', 'world-slice', or 'snake-arena', matching ^[a-z0-9][a-z0-9-]{0,63}$)."
                    },
                    "name": {
                        "type": "string",
                        "description": "Human-readable MiniApp, 3D Scene, or Game display name (at least 2 visible characters)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Clear store description explaining what the MiniApp, 3D Scene, or Game does (>= 10 visible characters)."
                    },
                    "category": {
                        "type": "string",
                        "description": "Canonical App Store category: use \"game\" (游戏) for playable games/minigames, \"entertainment\" (娱乐) for 3D worlds/scenes/animations, \"education\" (教育) for visualizations, or \"tool\" / \"productivity\" / \"ai\" / \"reference\" / \"social\" / \"finance\" / \"commerce\" / \"lifestyle\" / \"developer\"."
                    },
                    "asset_kind": {
                        "type": "string",
                        "enum": ["scene3d", "game3d", "game2d", "animation2d", "ui_plugin", "web_game"],
                        "description": "Optional interactive asset kind: 'scene3d' or 'game3d' generates an offline Three.js r180 starter implementing window.__FABUSHI_TOUR__ guided camera tour + seamless interactive user takeover; 'game2d' generates an HTML5 Canvas game; 'animation2d' / 'ui_plugin' / 'web_game' records canonical interactive manifest metadata."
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
                        "description": "Optional fallback emoji icon (defaults to 🌍 for 3D scenes or 🎮 for games)."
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
            "miniapp_package_interactive_asset",
            ToolsetId::Core,
            "Package any Bot-created interactive 3D Scene, 3D/2D Game, 2D Animation, UI Plugin (from raw html_content or a local project_dir), or online Web Game (hosted_url) into a standard fabushi.app/v1 package with auto-detected interactive & camera tour metadata and offline Three.js r180 vendor URLs, optionally preview-install it immediately into Desktop + 刷一刷, and optionally submit/publish it to the Fabushi Plugin Market.",
            json!({
                "type": "object",
                "properties": {
                    "slug": {
                        "type": "string",
                        "description": "Optional lowercase URL-safe slug (e.g. 'crystal-island'). Auto-derived from name or target when omitted."
                    },
                    "name": {
                        "type": "string",
                        "description": "Human-readable plugin, 3D scene, or game title (required when packaging raw html_content)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Store & 刷一刷 description explaining what this interactive plugin/scene/game does."
                    },
                    "category": {
                        "type": "string",
                        "description": "Canonical category (e.g. 'entertainment' for 3D worlds/animations, 'game' for playable games, 'education' for visualizations, 'tool' for utilities)."
                    },
                    "asset_kind": {
                        "type": "string",
                        "enum": ["scene3d", "game3d", "game2d", "animation2d", "ui_plugin", "web_game"],
                        "description": "Optional explicit interactive asset kind override. Omit to auto-detect from HTML/JS."
                    },
                    "html_content": {
                        "type": "string",
                        "description": "Single-file HTML/CSS/JS/Three.js/Canvas bundle to package into a standard offline-ready .fapp plugin."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Path to an existing multi-file local project directory (e.g. ~/.fabushi/miniapp-studio/<slug>) to normalize and package as a standard interactive .fapp."
                    },
                    "hosted_url": {
                        "type": "string",
                        "description": "Public HTTPS URL of an online web game or web app (Track A hostedUrl) to prepare/submit for Plugin Market & 刷一刷."
                    },
                    "controls_hint": {
                        "type": "string",
                        "description": "Optional short interaction guide displayed in 刷一刷 (e.g. '拖动旋转视角 · 滚轮缩放 · 按 T 重播游览')."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional up to 8 discovery tags."
                    },
                    "icon_emoji": {
                        "type": "string",
                        "description": "Optional fallback emoji icon."
                    },
                    "preview_install": {
                        "type": "boolean",
                        "description": "When true (default), installs the packaged .fapp into local preview slot so it appears IMMEDIATELY in Desktop Apps and 刷一刷."
                    },
                    "publish": {
                        "type": "boolean",
                        "description": "When true, also prepares a Plugin Market submission draft and triggers the standard human-confirmed Official Review / publish workflow."
                    },
                    "visibility": {
                        "type": "string",
                        "enum": ["public", "private"],
                        "description": "Store visibility when publish=true (default: 'public'; 'private' publishes owner-only without AI review)."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_prepare_submission",
            ToolsetId::Core,
            "Prepare a dual-track Official Fabushi App Store submission draft (auto-detecting Track A 'hostedUrl' public HTTPS website OR Track B 'fappBundle' local project directory/.fapp archive from target), run Stage-1 deterministic Preflight & SAST (0 LLM tokens), check domain ownership verification status for hostedUrl targets, optionally bind visibility ('public' for server-side Official AI Review auto-publish vs 'private' for owner-only bypass), source_rev_id, channel, and upgrade diff context, and return draft_id, content_sha256, preflight_report, and estimated review tokens.",
            json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["hostedUrl", "fappBundle"],
                        "description": "Optional distribution track override ('hostedUrl' for a live public HTTPS website, or 'fappBundle' for a local .fapp project directory or archive). Omit to auto-detect from 'target'."
                    },
                    "target": {
                        "type": "string",
                        "description": "Public HTTPS URL/domain (e.g. 'sarvakosa.com') OR path/slug to a local MiniApp project directory or .fapp file."
                    },
                    "name": { "type": "string", "description": "Optional display name override." },
                    "description": { "type": "string", "description": "Optional store description override." },
                    "category": { "type": "string", "description": "Optional store category override (e.g. \"game\" (游戏), \"tool\" (工具), \"productivity\", \"ai\", \"entertainment\", \"education\", \"reference\", \"social\", \"finance\", \"commerce\", \"lifestyle\", \"developer\"; CN/EN aliases normalize automatically)." },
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
                    },
                    "source_rev_id": {
                        "type": "string",
                        "description": "Optional cloud repository revision ID associated with this submission."
                    },
                    "channel": {
                        "type": "string",
                        "enum": ["stable", "beta"],
                        "description": "Optional target release channel pointer ('stable' or 'beta', defaults to 'stable')."
                    },
                    "visibility": {
                        "type": "string",
                        "enum": ["public", "private"],
                        "description": "Audience visibility (default 'public'): 'public' is reviewed server-side by Fabushi's built-in domain-specialized Official AI Reviewer using official subscription models (local/BYOK/free models are never accepted) and auto-published upon approval; 'private' (仅自己可见) bypasses AI review completely and stays visible only to the owner."
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_request_official_review",
            ToolsetId::Core,
            "Display an inline chat authorization card (zero modal popups) asking the user to confirm submission, run isolated pre-submission verification and sign the Ed25519 attestation for a prepared draft_id (automatically using diff-aware upgrade analysis when upgrading an existing app_id), and—when auto_publish is enabled (default in chat)—submit to the Official Fabushi App Store. Public submissions (visibility='public') are reviewed authoritatively server-side by Fabushi's built-in domain-specialized Official AI Reviewer using official subscription designated models (local/BYOK/free models are never accepted) and automatically go live (自动上架, status='published') upon approval; private submissions (visibility='private') bypass AI review completely and stay visible only to the owner.",
            json!({
                "type": "object",
                "properties": {
                    "draft_id": {
                        "type": "string",
                        "description": "Submission draft ID returned by miniapp_prepare_submission."
                    },
                    "auto_publish": {
                        "type": "boolean",
                        "description": "When true, automatically submits to the Official Fabushi App Store immediately after explicit user click on the inline chat authorization card so Fabushi's server-side Official AI Reviewer can auto-publish public apps (or save private apps immediately without AI review). Defaults to true inside an active chat conversation and false in headless contexts."
                    },
                    "source_rev_id": {
                        "type": "string",
                        "description": "Optional cloud repository revision ID associated with this review."
                    },
                    "channel": {
                        "type": "string",
                        "enum": ["stable", "beta"],
                        "description": "Optional target release channel pointer ('stable' or 'beta')."
                    },
                    "visibility": {
                        "type": "string",
                        "enum": ["public", "private"],
                        "description": "Optional visibility override ('public' for server-side Official AI Review auto-publish; 'private' for owner-only publishing bypassing AI review)."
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
            "Submit an attested draft_id to the Official Fabushi App Store Server using ONLY the kernel-persisted signed payload from SQLite (idempotent if already submitted/published via auto_publish), optionally targeting a specific source_rev_id, release channel ('stable' or 'beta'), and visibility ('public' for server-side Official AI Review auto-publish using official subscription models, or 'private' for owner-only publishing bypassing AI review), and truthfully return app_id, status, visibility, published flag, deep_link, review_score, and next-step message.",
            json!({
                "type": "object",
                "properties": {
                    "draft_id": {
                        "type": "string",
                        "description": "Submission draft ID that passed pre-submission verification with decision 'approve'."
                    },
                    "source_rev_id": {
                        "type": "string",
                        "description": "Optional cloud repository revision ID to associate with this submission."
                    },
                    "channel": {
                        "type": "string",
                        "enum": ["stable", "beta"],
                        "description": "Optional target release channel pointer ('stable' or 'beta', defaults to 'stable')."
                    },
                    "visibility": {
                        "type": "string",
                        "enum": ["public", "private"],
                        "description": "Optional visibility override ('public' for server-side Official AI Review auto-publish; 'private' for owner-only publishing bypassing AI review)."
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
            "List the user's local MiniApp submission drafts and published/private Official Fabushi App Store submissions, optionally filtered by status.",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Optional status filter (e.g. draft, preflightFailed, readyForReview, reviewChangesRequested, reviewApproved, published, serverRejected, unpublished)."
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
    ];
    specs.extend(miniapp_repo_tool_specs());
    specs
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
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: ContentVisibility::Public,
    })
}

/// Converts a Stage-1-preflighted [`SubmissionDraft`] into a private (`visibility=private`)
/// [`SubmitStoreAppRequest`] without running any client AI review or spending AI quota.
///
/// Server-side `execute_store_submission` exempts `ContentVisibility::Private` submissions from
/// `review_attestation` verification while retaining manifest, SSRF, and `.fapp` archive safety checks.
pub fn private_draft_to_submit_request(
    draft: &SubmissionDraft,
    client_version: &str,
) -> Result<SubmitStoreAppRequest, String> {
    if !draft.preflight_report.passed {
        return Err(format!(
            "Draft '{}' failed Stage-1 preflight with {} blocker(s); fix preflight blockers before publishing privately.",
            draft.draft_id,
            draft.preflight_report.blockers.len().max(1)
        ));
    }

    let distribution_kind: ProtoAppDistributionKind = serde_json::from_value(
        serde_json::to_value(draft.distribution_kind)
            .map_err(|e| format!("failed serializing distribution_kind: {e}"))?,
    )
    .map_err(|e| format!("failed converting distribution_kind: {e}"))?;

    let source_track: ProtoAppSourceTrack = serde_json::from_value(
        serde_json::to_value(draft.source_track)
            .map_err(|e| format!("failed serializing source_track: {e}"))?,
    )
    .map_err(|e| format!("failed converting source_track: {e}"))?;

    let manifest: ProtoFabushiAppManifestV1 = serde_json::from_value(
        serde_json::to_value(&draft.manifest)
            .map_err(|e| format!("failed serializing manifest: {e}"))?,
    )
    .map_err(|e| format!("failed converting manifest to wire DTO: {e}"))?;

    let preflight_report: PreflightReportDto = serde_json::from_value(
        serde_json::to_value(&draft.preflight_report)
            .map_err(|e| format!("failed serializing preflight_report: {e}"))?,
    )
    .map_err(|e| format!("failed converting preflight_report to wire DTO: {e}"))?;

    let fapp_package_base64 = match draft.distribution_kind {
        AppDistributionKind::HostedUrl => None,
        AppDistributionKind::FappBundle => {
            let fapp_path = draft.fapp_path.as_ref().ok_or_else(|| {
                "fappBundle draft is missing its staged .fapp artifact path".to_string()
            })?;
            let bytes = read_bounded_fapp_bytes(fapp_path)?;
            let actual_sha = sha256_hex(&bytes);
            if !actual_sha.eq_ignore_ascii_case(&draft.content_sha256) {
                return Err(format!(
                    "staged .fapp artifact at '{}' changed after Stage-1 preflight (expected sha256={}, got {}); re-prepare before publishing privately",
                    fapp_path.display(),
                    draft.content_sha256,
                    actual_sha
                ));
            }
            Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
        }
    };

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
        reviewed_at: Utc::now().to_rfc3339(),
        client_version: client_version.to_string(),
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
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: ContentVisibility::Private,
    })
}

// ---------------------------------------------------------------------------
// Bounded Inspection / Release-Context Caches & Test-Only Scoped Overrides
// ---------------------------------------------------------------------------

const MAX_CACHED_INSPECTIONS: usize = 64;

#[derive(Debug, Clone, Default)]
struct DraftReleaseContext {
    source_rev_id: Option<String>,
    channel: Option<MiniAppReleaseChannel>,
    previous_version: Option<String>,
    upgrade_diff: Option<MiniAppUpgradeDiffReport>,
    visibility: ContentVisibility,
}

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

fn release_context_cache() -> &'static Mutex<HashMap<String, DraftReleaseContext>> {
    static CACHE: OnceLock<Mutex<HashMap<String, DraftReleaseContext>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_draft_release_context(draft_id: &str, ctx: DraftReleaseContext) {
    if let Ok(mut guard) = release_context_cache().lock() {
        if guard.len() >= MAX_CACHED_INSPECTIONS && !guard.contains_key(draft_id) {
            if let Some(first_key) = guard.keys().next().cloned() {
                guard.remove(&first_key);
            }
        }
        guard.insert(draft_id.to_string(), ctx);
    }
}

fn get_cached_draft_release_context(draft_id: &str) -> Option<DraftReleaseContext> {
    release_context_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(draft_id).cloned())
}

pub(super) fn tree_from_proto_response(
    resp: &MiniAppTreeResponse,
) -> Result<MiniAppRevisionTree, String> {
    let mut files = BTreeMap::new();
    for item in &resp.files {
        let bytes = if let Some(ref b64) = item.base64_content {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("Invalid base64 content for '{}': {e}", item.path))?
        } else if let Some(ref text) = item.text_content {
            text.as_bytes().to_vec()
        } else {
            Vec::new()
        };
        files.insert(item.path.clone(), bytes);
    }
    if !files.contains_key(MANIFEST_PATH) {
        if let Some(ref manifest_json) = resp.manifest_json {
            files.insert(MANIFEST_PATH.to_string(), manifest_json.as_bytes().to_vec());
        }
    }
    MiniAppRevisionTree::new(files).map_err(|e| e.to_string())
}

fn proto_diff_to_upgrade_report(
    resp: &MiniAppDiffResponse,
    from_version: Option<String>,
    to_version: &str,
) -> MiniAppUpgradeDiffReport {
    let mut files = Vec::with_capacity(resp.files.len());
    let mut added_files = Vec::new();
    let mut modified_files = Vec::new();
    let mut removed_files = Vec::new();

    for f in &resp.files {
        let kind = match f.kind {
            ProtoMiniAppFileChangeKind::Added => {
                added_files.push(f.path.clone());
                HarnessMiniAppFileChangeKind::Added
            }
            ProtoMiniAppFileChangeKind::Modified => {
                modified_files.push(f.path.clone());
                HarnessMiniAppFileChangeKind::Modified
            }
            ProtoMiniAppFileChangeKind::Removed => {
                removed_files.push(f.path.clone());
                HarnessMiniAppFileChangeKind::Removed
            }
        };
        files.push(HarnessMiniAppFileDiff {
            path: f.path.clone(),
            kind,
            old_sha256: f.old_sha256.clone(),
            new_sha256: f.new_sha256.clone(),
            is_binary: f.is_binary,
            unified_diff: f.unified_diff.clone(),
            lines_added: f.lines_added,
            lines_removed: f.lines_removed,
        });
    }

    let has_perm_changes = !resp.added_capabilities.is_empty()
        || !resp.removed_capabilities.is_empty()
        || !resp.added_hosts.is_empty()
        || resp.requires_permission_approval;
    let permission_diff = has_perm_changes.then(|| PermissionDiffReport {
        app_id: resp.app_id.clone(),
        from_version: from_version.unwrap_or_default(),
        to_version: to_version.to_string(),
        added_required: resp.added_capabilities.clone(),
        added_optional: Vec::new(),
        removed_capabilities: resp.removed_capabilities.clone(),
        added_hosts: resp.added_hosts.clone(),
        removed_hosts: Vec::new(),
        trust_tier_changed: None,
        requires_user_approval: resp.requires_permission_approval,
    });

    MiniAppUpgradeDiffReport {
        old_tree_sha256: resp.from_rev_id.clone().unwrap_or_default(),
        new_tree_sha256: resp.to_rev_id.clone(),
        files,
        added_files,
        modified_files,
        removed_files,
        total_lines_added: resp.total_added,
        total_lines_removed: resp.total_removed,
        permission_diff,
        suggested_release_notes: resp.suggested_release_notes.clone(),
    }
}

fn upgrade_report_to_summary_dto(
    report: &MiniAppUpgradeDiffReport,
    previous_version: Option<&str>,
) -> UpgradeDiffSummaryDto {
    let added_capabilities: Vec<String> = report
        .permission_diff
        .as_ref()
        .map(|p| {
            p.added_required
                .iter()
                .chain(p.added_optional.iter())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let added_hosts: Vec<String> = report
        .permission_diff
        .as_ref()
        .map(|p| p.added_hosts.clone())
        .unwrap_or_default();
    UpgradeDiffSummaryDto {
        previous_version: previous_version.unwrap_or_default().to_string(),
        changed_files: report.modified_files.clone(),
        added_files: report.added_files.clone(),
        removed_files: report.removed_files.clone(),
        added_capabilities,
        added_hosts,
        lines_added: report.total_lines_added,
        lines_removed: report.total_lines_removed,
    }
}

async fn resolve_upgrade_diff_for_draft(
    bridge: &dyn MiniAppStudioHostBridge,
    draft: &SubmissionDraft,
    fapp_bytes: Option<&[u8]>,
    source_rev_id: Option<&str>,
) -> Option<(MiniAppUpgradeDiffReport, Option<String>)> {
    if draft.distribution_kind != AppDistributionKind::FappBundle {
        return None;
    }
    let repo = bridge.get_repo_info(&draft.app_id).await.ok()?;
    let prev_ver_hint = repo
        .active_stable_version
        .clone()
        .or_else(|| repo.active_beta_version.clone());

    let candidate_tree = fapp_bytes.and_then(|b| MiniAppRevisionTree::from_fapp_bytes(b).ok());
    let candidate_sha = candidate_tree.as_ref().map(MiniAppRevisionTree::tree_sha256);

    let revs_resp = bridge.list_repo_revisions(&draft.app_id).await.ok();
    let baseline_rev_id = revs_resp
        .as_ref()
        .and_then(|resp| {
            resp.revisions
                .iter()
                .find(|r| {
                    r.release_version.is_some()
                        && source_rev_id != Some(r.rev_id.as_str())
                        && candidate_sha.as_deref() != Some(r.tree_sha256.as_str())
                })
                .map(|r| r.rev_id.clone())
                .or_else(|| {
                    source_rev_id.and_then(|sr| {
                        resp.revisions
                            .iter()
                            .find(|r| r.rev_id == sr)
                            .and_then(|r| r.parent_rev_id.clone())
                    })
                })
        })
        .or_else(|| {
            repo.head_rev_id
                .clone()
                .filter(|h| source_rev_id != Some(h.as_str()))
        });

    if let (Some(cand_tree), Some(base_rev)) = (candidate_tree.as_ref(), baseline_rev_id.as_deref())
    {
        if let Ok(old_tree_resp) = bridge.get_repo_tree(&draft.app_id, Some(base_rev)).await {
            if let Ok(old_tree) = tree_from_proto_response(&old_tree_resp) {
                let report = compute_tree_diff(&old_tree, cand_tree);
                if !report.files.is_empty() {
                    let prev_ver = old_tree
                        .manifest()
                        .ok()
                        .map(|m| m.version)
                        .or(prev_ver_hint);
                    return Some((report, prev_ver));
                }
            }
        }
    }

    if let Ok(diff_resp) = bridge
        .get_repo_diff(&draft.app_id, baseline_rev_id.as_deref(), source_rev_id)
        .await
    {
        if !diff_resp.files.is_empty() {
            let report = proto_diff_to_upgrade_report(
                &diff_resp,
                prev_ver_hint.clone(),
                &draft.manifest.version,
            );
            return Some((report, prev_ver_hint));
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
async fn run_diff_aware_official_review_for_draft(
    svc: &SubmissionService,
    session_id: &str,
    draft_id: &str,
    driver: &dyn AppReviewAiDriver,
    dev_key: &DeveloperSigningKey,
    client_version: &str,
    fapp_bytes: Option<&[u8]>,
    policy: &FappVerificationPolicy,
    live_inspection: Option<&WebsiteInspectionReport>,
    upgrade_diff: &MiniAppUpgradeDiffReport,
) -> Result<SubmissionDraft, String> {
    let mut draft = svc
        .store()
        .get(draft_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Submission draft '{draft_id}' not found"))?;

    if !draft.preflight_report.passed {
        return Err(format!(
            "Draft '{}' has failing Stage-1 preflight ({} blocker(s))",
            draft.draft_id,
            draft.preflight_report.blockers.len().max(1)
        ));
    }
    if !matches!(
        draft.status,
        SubmissionStatus::ReadyForReview | SubmissionStatus::ReviewChangesRequested
    ) {
        return Err(format!(
            "Draft '{}' is in status '{:?}' and cannot run diff-aware official review",
            draft.draft_id, draft.status
        ));
    }

    // Re-run FULL Stage-1 preflight & SAST to detect artifact tampering and enforce all blockers.
    let analysis: PreflightAnalysis = match draft.distribution_kind {
        AppDistributionKind::FappBundle => {
            let bytes = fapp_bytes.ok_or_else(|| {
                "fapp_bytes must be supplied when reviewing a fappBundle draft".to_string()
            })?;
            run_preflight_fapp(bytes, policy).map_err(|e| e.to_string())?
        }
        AppDistributionKind::HostedUrl => {
            run_preflight_hosted_url(&draft.manifest, live_inspection)
                .map_err(|e| e.to_string())?
        }
    };

    if !ct_eq_hex(&analysis.report.content_sha256, &draft.content_sha256) {
        return Err(format!(
            "Content SHA-256 mismatch for draft '{}': artifact changed after preparation",
            draft.draft_id
        ));
    }
    if !analysis.report.passed {
        draft.status = SubmissionStatus::PreflightFailed;
        draft.preflight_report = analysis.report;
        draft.updated_at_ms = Utc::now().timestamp_millis();
        let _ = svc.store().upsert(&draft);
        return Err(format!(
            "Draft '{}' failed Stage-1 preflight with {} blocker(s)",
            draft.draft_id,
            draft.preflight_report.blockers.len().max(1)
        ));
    }

    // Atomically consume explicit human single-use ApproveOnce consent bound to (draftId, contentSha256, rubricVersion).
    let consent_args = json!({
        "draftId": draft.draft_id,
        "contentSha256": draft.content_sha256,
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
    });
    match svc.approvals().check_and_consume(
        session_id,
        REVIEW_CONSENT_TOOL_NAME,
        &consent_args,
        None,
    ) {
        ApprovalCheckResult::ApprovedOnceConsumed { .. } => {}
        ApprovalCheckResult::RequiresApproval { args_sha256, .. } => {
            return Err(format!(
                "Explicit user ApproveOnce consent is required for draft '{}' (argsSha256={args_sha256})",
                draft.draft_id
            ));
        }
        _ => {
            return Err(format!(
                "Explicit user ApproveOnce consent is required for draft '{}' (argsSha256={})",
                draft.draft_id,
                canonical_args_sha256(&consent_args)
            ));
        }
    }

    draft.status = SubmissionStatus::AiReviewing;
    draft.last_error = None;
    draft.updated_at_ms = Utc::now().timestamp_millis();
    svc.store().upsert(&draft).map_err(|e| e.to_string())?;

    match run_official_ai_review_with_diff(
        driver,
        &draft.manifest,
        &analysis,
        upgrade_diff,
        dev_key.signing_key(),
        client_version,
    )
    .await
    {
        Ok(attestation) => {
            let approved = attestation.verdict.decision == ReviewDecision::Approve;
            draft.preflight_report = analysis.report;
            draft.status = if approved {
                let listing = draft
                    .manifest
                    .listing
                    .get_or_insert_with(AppStoreListingSpec::default);
                listing.review_badge = Some(AppReviewBadgeSpec {
                    rubric_version: attestation.rubric_version.clone(),
                    overall_score: attestation.verdict.overall_score,
                    reviewed_at: attestation.reviewed_at.clone(),
                    reviewer_model: attestation.model_id.clone(),
                });
                SubmissionStatus::ReviewApproved
            } else {
                SubmissionStatus::ReviewChangesRequested
            };
            draft.attestation = Some(attestation);
            draft.last_error = None;
            draft.updated_at_ms = Utc::now().timestamp_millis();
            svc.store().upsert(&draft).map_err(|e| e.to_string())?;
            Ok(draft)
        }
        Err(err) => {
            draft.status = SubmissionStatus::ReadyForReview;
            draft.last_error = Some(err.to_string());
            draft.updated_at_ms = Utc::now().timestamp_millis();
            let _ = svc.store().upsert(&draft);
            Err(err.to_string())
        }
    }
}

fn ct_eq_hex(a: &str, b: &str) -> bool {
    let al = a.trim().to_ascii_lowercase();
    let bl = b.trim().to_ascii_lowercase();
    if al.len() != bl.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in al.bytes().zip(bl.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
type TestWebsiteInspectorFn =
    Arc<dyn Fn(&str) -> Result<WebsiteInspectionReport, WebInspectError> + Send + Sync>;

#[cfg(test)]
tokio::task_local! {
    pub(super) static TEST_STUDIO_ROOT_OVERRIDE: PathBuf;
    pub(super) static TEST_KEYS_DIR_OVERRIDE: PathBuf;
    static TEST_WEBSITE_INSPECTOR_OVERRIDE: TestWebsiteInspectorFn;
}

async fn inspect_website_for_tool(url: &str) -> Result<WebsiteInspectionReport, WebInspectError> {
    #[cfg(test)]
    if let Ok(override_fn) = TEST_WEBSITE_INSPECTOR_OVERRIDE.try_with(Arc::clone) {
        return override_fn(url);
    }
    inspect_website_url(url).await
}

pub(super) fn resolve_studio_root() -> Result<PathBuf, String> {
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
// Central Dispatcher for All 18 MiniApp Studio & Repo Tools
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
        "miniapp_create_domain_challenge" => tool_create_domain_challenge(clean_args, ctx).await,
        "miniapp_verify_domain_challenge" => tool_verify_domain_challenge(clean_args, ctx).await,
        "miniapp_list_verified_domains" => tool_list_verified_domains(ctx).await,
        "miniapp_scaffold_project" => tool_scaffold_project(clean_args, ctx),
        "miniapp_preview_install" => tool_preview_install(clean_args, ctx).await,
        "miniapp_package_interactive_asset" => {
            tool_package_interactive_asset(clean_args, ctx).await
        }
        "miniapp_prepare_submission" => tool_prepare_submission(clean_args, ctx).await,
        "miniapp_request_official_review" => tool_request_official_review(clean_args, ctx).await,
        "miniapp_publish_submission" => tool_publish_submission(clean_args, ctx).await,
        "miniapp_list_my_submissions" => tool_list_my_submissions(clean_args, ctx).await,
        "miniapp_manage_submission" => tool_manage_submission(clean_args, ctx).await,
        _ if is_miniapp_repo_tool(name) => execute_miniapp_repo_tool(name, clean_args, ctx).await,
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
            let verifiable_host = canonicalize_verifiable_domain(&report.final_origin).ok();
            let workflow_paths = json!({
                "personalWebShortcut": {
                    "whenToUse": "Use when you do NOT own this third-party website and simply want quick personal access.",
                    "visibility": "private",
                    "requiresDomainVerification": false,
                    "requiresOfficialAiReview": false,
                    "guidance": "Save as a Personal Web Shortcut (个人网页快捷方式：仅自己可见、即时保存、免审核、不进入 Fabushi 公共商店)."
                },
                "publicStoreSubmission": {
                    "whenToUse": "Use ONLY when you own the domain and want to publish to the Fabushi Public App Store.",
                    "visibility": "public",
                    "requiresDomainVerification": true,
                    "requiresOfficialAiReview": true,
                    "autoPublishesOnApproval": true,
                    "steps": [
                        "1. Verify domain ownership: miniapp_create_domain_challenge(host_or_url) -> place .well-known/fabushi-site-verification.txt, DNS TXT _fabushi-verify.<host>, or HTML <head> <meta name=\"fabushi-site-verification\"> -> miniapp_verify_domain_challenge(challenge_id).",
                        "2. Prepare draft & run Stage-1 preflight: miniapp_prepare_submission(kind=\"hostedUrl\", target=url, visibility=\"public\").",
                        "3. Submit via miniapp_request_official_review(draft_id, auto_publish=true, visibility=\"public\"): Fabushi's server-side specialized Official AI Reviewer (official subscription designated models only; local/BYOK/free models are never accepted) reviews and automatically publishes upon approval (自动上架)."
                    ]
                }
            });
            let payload = json!({
                "requestedUrl": report.requested_url,
                "normalizedUrl": report.normalized_url,
                "finalUrl": report.final_url,
                "canonicalOrigin": report.final_origin,
                "verifiableDomain": verifiable_host,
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
                "publishWorkflowPaths": workflow_paths,
            });
            let summary = format!(
                "Inspected website '{}' ({}): origin={}, suggested app_id='{}', slug='{}', title='{}'. Standard 2-path workflow: (1) If the user does NOT own this website, advise saving it as a Personal Web Shortcut (个人网页快捷方式，仅自己可见、免审核、即时生效、不进入公共商店); (2) If the user OWNS this domain and wants to publish to the Fabushi Public Store, first verify domain ownership via miniapp_create_domain_challenge -> .well-known / DNS TXT / HTML <meta> -> miniapp_verify_domain_challenge, then call miniapp_prepare_submission(kind=\"hostedUrl\", visibility=\"public\") -> server-side Fabushi Official AI Review (official subscription models only) -> automatic live publishing (自动上架).",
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

async fn tool_create_domain_challenge(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(host_or_url) = get_non_empty_str(&args, "host_or_url") else {
        return HermesToolResult::err(
            "miniapp_create_domain_challenge",
            "Missing required parameter 'host_or_url'",
        );
    };
    let normalized_host = match canonicalize_verifiable_domain(host_or_url) {
        Ok(h) => h,
        Err(err) => {
            return HermesToolResult::err(
                "miniapp_create_domain_challenge",
                format!("Invalid domain or URL '{host_or_url}': {err}"),
            );
        }
    };
    let bridge = match require_bridge("miniapp_create_domain_challenge", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    match bridge.create_domain_challenge(&normalized_host).await {
        Ok(chg) => {
            let next_step = format!(
                "Place the token `{}` using ONE of the 3 proof methods — (1) HTTPS file at `{}` (text/plain, no redirects), (2) DNS TXT record at `{}` (or apex `{}`), or (3) HTML `<head>` tag `{}` — then call miniapp_verify_domain_challenge(challenge_id=\"{}\"). If you do NOT own `{}`, save it as a Personal Web Shortcut (个人网页快捷方式，仅自己可见) instead of publishing to the public store.",
                chg.token,
                chg.instructions.well_known_txt_url,
                chg.instructions.dns_txt_host,
                chg.instructions.dns_txt_apex_host,
                chg.instructions.html_meta_tag,
                chg.challenge_id,
                chg.normalized_host
            );
            let payload = json!({
                "challengeId": chg.challenge_id,
                "normalizedHost": chg.normalized_host,
                "token": chg.token,
                "status": chg.status,
                "method": chg.method,
                "expiresAt": chg.expires_at,
                "verifiedAt": chg.verified_at,
                "reverifyDueAt": chg.reverify_due_at,
                "instructions": chg.instructions,
                "nextStep": next_step,
            });
            let summary = format!(
                "Created domain ownership verification challenge '{}' for '{}' (status={}, expires_at={}). {}",
                chg.challenge_id, chg.normalized_host, chg.status, chg.expires_at, next_step
            );
            HermesToolResult::ok("miniapp_create_domain_challenge", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_create_domain_challenge", err),
    }
}

async fn tool_verify_domain_challenge(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(challenge_id) = get_non_empty_str(&args, "challenge_id") else {
        return HermesToolResult::err(
            "miniapp_verify_domain_challenge",
            "Missing required parameter 'challenge_id'",
        );
    };
    let canonical_method = match get_non_empty_str(&args, "method") {
        Some(raw) => match DomainVerificationMethod::parse(raw) {
            Some(m) => Some(m.as_str()),
            None => {
                return HermesToolResult::err(
                    "miniapp_verify_domain_challenge",
                    format!(
                        "Unsupported verification method '{raw}'. Expected one of: well_known_file, well_known_json, dns_txt, html_meta (or omit for automatic probing)."
                    ),
                );
            }
        },
        None => None,
    };

    let bridge = match require_bridge("miniapp_verify_domain_challenge", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    match bridge
        .verify_domain_challenge(challenge_id, canonical_method)
        .await
    {
        Ok(resp) => {
            let next_step = if resp.verified {
                format!(
                    "Domain ownership for '{}' is verified via '{}' (reverify_due_at={}). Next: call miniapp_prepare_submission(kind=\"hostedUrl\", target=\"https://{}/\", visibility=\"public\") -> server-side Fabushi Official AI Review (official subscription models only) -> automatic live publishing (自动上架).",
                    resp.normalized_host, resp.method, resp.reverify_due_at, resp.normalized_host
                )
            } else {
                format!(
                    "Verification probe for '{}' did not find the token yet ({}). Confirm the proof is publicly reachable over HTTPS port 443 (with no redirects for .well-known, or allow DNS TXT propagation), then retry miniapp_verify_domain_challenge(challenge_id=\"{}\").",
                    resp.normalized_host, resp.message, resp.challenge_id
                )
            };
            let payload = json!({
                "verified": resp.verified,
                "challengeId": resp.challenge_id,
                "normalizedHost": resp.normalized_host,
                "method": resp.method,
                "verifiedAt": resp.verified_at,
                "reverifyDueAt": resp.reverify_due_at,
                "resolvedIps": resp.resolved_ips,
                "probeTarget": resp.probe_target,
                "message": resp.message,
                "nextStep": next_step,
            });
            let summary = if resp.verified {
                format!(
                    "Verified domain ownership for '{}' (challenge_id={}, method={}, probe_target={}). {}",
                    resp.normalized_host, resp.challenge_id, resp.method, resp.probe_target, next_step
                )
            } else {
                format!(
                    "Domain verification not yet satisfied for '{}' (challenge_id={}, method={}): {}. {}",
                    resp.normalized_host, resp.challenge_id, resp.method, resp.message, next_step
                )
            };
            HermesToolResult::ok("miniapp_verify_domain_challenge", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_verify_domain_challenge", err),
    }
}

async fn tool_list_verified_domains(ctx: &HermesToolContext) -> HermesToolResult {
    let bridge = match require_bridge("miniapp_list_verified_domains", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    match bridge.list_my_verified_domains().await {
        Ok(resp) => {
            let count = resp.domains.len();
            let host_list = resp
                .domains
                .iter()
                .map(|d| format!("{} ({}, status={})", d.normalized_host, d.method, d.status))
                .collect::<Vec<_>>()
                .join(", ");
            let payload = json!({
                "count": count,
                "domains": resp.domains,
            });
            let summary = if count == 0 {
                "No verified domains found on this account yet. Call miniapp_create_domain_challenge(host_or_url) to verify domain ownership before submitting a public hostedUrl website, or save third-party websites you do not own as Personal Web Shortcuts (个人网页快捷方式，仅自己可见)."
                    .to_string()
            } else {
                format!("Found {count} verified domain(s): {host_list}.")
            };
            HermesToolResult::ok("miniapp_list_verified_domains", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_list_verified_domains", err),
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
    let Some(raw_category) = get_non_empty_str(&args, "category") else {
        return HermesToolResult::err(
            "miniapp_scaffold_project",
            "Missing required parameter 'category'",
        );
    };
    let category = normalize_miniapp_category(raw_category);

    let asset_kind = match get_non_empty_str(&args, "asset_kind") {
        Some(raw) => match InteractiveAssetKind::parse(raw) {
            Some(kind) => Some(kind),
            None => {
                return HermesToolResult::err(
                    "miniapp_scaffold_project",
                    format!(
                        "Unsupported asset_kind '{raw}'. Supported: scene3d, game3d, game2d, animation2d, ui_plugin, web_game"
                    ),
                );
            }
        },
        None => None,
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
    let icon_emoji = get_non_empty_str(&args, "icon_emoji")
        .map(ToOwned::to_owned)
        .or_else(|| {
            asset_kind.map(|k| match k {
                InteractiveAssetKind::Scene3d => "🌍".to_string(),
                InteractiveAssetKind::Game3d => "🎮".to_string(),
                InteractiveAssetKind::Game2d => "🕹️".to_string(),
                InteractiveAssetKind::Animation2d => "🎬".to_string(),
                InteractiveAssetKind::WebGame => "🌐".to_string(),
                InteractiveAssetKind::UiPlugin => "✨".to_string(),
            })
        });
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
        category,
        author_name,
        template,
        capabilities,
        allow_hosts,
        app_id: None,
        icon_emoji,
        creator_bot_user_id: ctx.bot_id.filter(|&id| id > 0),
    };

    match scaffold_miniapp_project(&studio_root, &req) {
        Ok(mut scaffolded) => {
            let web_index_file = scaffolded.project_dir.join("ui/web/index.html");
            if let Some(kind) = asset_kind {
                if matches!(
                    kind,
                    InteractiveAssetKind::Scene3d | InteractiveAssetKind::Game3d
                ) {
                    let starter_3d = render_3d_scene_starter_html(
                        &scaffolded.manifest.name,
                        &scaffolded.manifest.description,
                        kind == InteractiveAssetKind::Game3d,
                    );
                    if let Err(err) = fs::write(&web_index_file, &starter_3d) {
                        return HermesToolResult::err(
                            "miniapp_scaffold_project",
                            format!("Failed writing 3D starter template: {err}"),
                        );
                    }
                }
                let current_html = fs::read_to_string(&web_index_file).unwrap_or_default();
                let mut interactive = detect_interactive_spec_from_html(
                    &current_html,
                    Some(&scaffolded.manifest.category),
                );
                interactive.asset_kind = kind;
                scaffolded.manifest.interactive = Some(interactive);
                if let Ok(pretty) = serde_json::to_string_pretty(&scaffolded.manifest) {
                    let _ = fs::write(
                        scaffolded.project_dir.join(MANIFEST_PATH),
                        format!("{pretty}\n"),
                    );
                }
            }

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
            let web_index_path = web_index_file.to_string_lossy().to_string();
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
                "category": scaffolded.manifest.category,
                "assetKind": asset_kind.map(InteractiveAssetKind::as_str),
                "interactive": scaffolded.manifest.interactive,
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
                "Scaffolded MiniApp project '{}' ({}, category={}, asset_kind={}) at '{}'. Key files: {}, {}. Customize the HTML/JS/CSS and call miniapp_package_interactive_asset(project_dir) or miniapp_preview_install(project_dir) to preview live in Apps & 刷一刷.",
                scaffolded.manifest.name,
                scaffolded.manifest.id,
                scaffolded.manifest.category,
                asset_kind.map(InteractiveAssetKind::as_str).unwrap_or("auto"),
                project_dir_str,
                web_index_path,
                manifest_path
            );
            HermesToolResult::ok("miniapp_scaffold_project", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_scaffold_project", err.to_string()),
    }
}

fn escape_html_inline(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Renders a zero-CDN, offline-ready Three.js r180 interactive 3D starter implementing
/// `window.__FABUSHI_TOUR__` guided camera flythrough + seamless pointer/wheel interactive takeover.
fn render_3d_scene_starter_html(title: &str, description: &str, is_game: bool) -> String {
    let safe_title = escape_html_inline(title);
    let safe_desc = escape_html_inline(description);
    let hud_hint = if is_game {
        "拖动旋转视角 · 滚轮缩放 · 点击发光晶核得分 · 按 T 恢复自动游览"
    } else {
        "拖动旋转视角 · 滚轮缩放 · 按 T 恢复自动游览"
    };
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>{safe_title}</title>
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{ width: 100%; height: 100%; overflow: hidden; background: #070b16; color: #e2e8f0; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }}
  canvas {{ display: block; width: 100%; height: 100%; touch-action: none; }}
  #hud {{ position: fixed; top: 14px; left: 14px; padding: 8px 12px; border-radius: 10px; background: rgba(10,16,32,0.62); backdrop-filter: blur(8px); font-size: 12px; line-height: 1.45; pointer-events: none; max-width: 72%; }}
  #hud strong {{ display: block; font-size: 13px; color: #f8fafc; }}
  #hud span {{ color: #94a3b8; }}
</style>
<script type="importmap">
{{
  "imports": {{
    "three": "/vendor/three@0.180.0/three.module.js",
    "three/addons/": "/vendor/three@0.180.0/examples/jsm/"
  }}
}}
</script>
</head>
<body>
<div id="hud"><strong>{safe_title}</strong><span>{hud_hint}</span></div>
<canvas id="c" aria-label="{safe_desc}"></canvas>
<script type="module">
import * as THREE from 'three';

const canvas = document.getElementById('c');
const renderer = new THREE.WebGLRenderer({{ canvas, antialias: true, powerPreference: 'high-performance' }});
renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
renderer.setSize(window.innerWidth, window.innerHeight);
renderer.toneMapping = THREE.ACESFilmicToneMapping;
renderer.toneMappingExposure = 1.15;

const scene = new THREE.Scene();
scene.background = new THREE.Color(0x070b16);
scene.fog = new THREE.FogExp2(0x070b16, 0.032);

const camera = new THREE.PerspectiveCamera(48, window.innerWidth / window.innerHeight, 0.1, 200);
scene.add(new THREE.HemisphereLight(0x8ec5ff, 0x16203a, 1.15));
const sun = new THREE.DirectionalLight(0xfff1d6, 2.2);
sun.position.set(12, 18, 10);
scene.add(sun);

// Procedural floating island disc + crystalline centerpiece
const disc = new THREE.Mesh(
  new THREE.CylinderGeometry(6.5, 5.2, 1.1, 48),
  new THREE.MeshStandardMaterial({{ color: 0x1e293b, roughness: 0.72, metalness: 0.18 }})
);
disc.position.y = -0.6;
scene.add(disc);

const ring = new THREE.Mesh(
  new THREE.TorusGeometry(7.2, 0.12, 16, 96),
  new THREE.MeshStandardMaterial({{ color: 0x38bdf8, emissive: 0x0ea5e9, emissiveIntensity: 0.9, roughness: 0.25 }})
);
ring.rotation.x = Math.PI / 2;
scene.add(ring);

const crystal = new THREE.Mesh(
  new THREE.OctahedronGeometry(1.6, 0),
  new THREE.MeshStandardMaterial({{ color: 0x818cf8, emissive: 0x4f46e5, emissiveIntensity: 0.55, roughness: 0.18, metalness: 0.65 }})
);
crystal.position.y = 2.1;
scene.add(crystal);

const satMat = new THREE.MeshStandardMaterial({{ color: 0xf472b6, emissive: 0xdb2777, emissiveIntensity: 0.65, roughness: 0.25 }});
const satellites = [];
for (let i = 0; i < 8; i++) {{
  const m = new THREE.Mesh(new THREE.IcosahedronGeometry(0.38, 0), satMat);
  scene.add(m);
  satellites.push({{ mesh: m, phase: (i / 8) * Math.PI * 2, radius: 3.4 + (i % 3) * 0.95, y: 1.0 + (i % 4) * 0.45 }});
}}

const starsGeo = new THREE.BufferGeometry();
const starPos = new Float32Array(900);
for (let i = 0; i < 300; i++) {{
  const th = Math.random() * Math.PI * 2;
  const r = 18 + Math.random() * 42;
  starPos[i * 3] = Math.cos(th) * r;
  starPos[i * 3 + 1] = -6 + Math.random() * 28;
  starPos[i * 3 + 2] = Math.sin(th) * r;
}}
starsGeo.setAttribute('position', new THREE.BufferAttribute(starPos, 3));
scene.add(new THREE.Points(starsGeo, new THREE.PointsMaterial({{ color: 0xbae6fd, size: 0.22 }})));

const TOUR_DURATION = 30.0;
let tourPlaying = true;
let paused = false;
let tourTime = 0;
let yaw = 0.7;
let pitch = 0.42;
let dist = 13.5;
let dragging = false;
let lastX = 0;
let lastY = 0;

function emitTourState() {{
  window.dispatchEvent(new CustomEvent('fabushi:tour-state', {{
    detail: {{
      state: paused ? 'paused' : (tourPlaying ? 'playing' : 'interactive'),
      elapsed: Number(tourTime.toFixed(2)),
      duration: TOUR_DURATION
    }}
  }}));
}}

function syncCamera() {{
  const cp = Math.cos(pitch);
  camera.position.set(Math.sin(yaw) * cp * dist, Math.sin(pitch) * dist + 1.2, Math.cos(yaw) * cp * dist);
  camera.lookAt(0, 1.4, 0);
}}

function takeOver() {{
  if (tourPlaying) {{
    tourPlaying = false;
    emitTourState();
  }}
}}

window.__FABUSHI_TOUR__ = {{
  duration: TOUR_DURATION,
  start() {{ tourPlaying = true; paused = false; tourTime = 0; emitTourState(); }},
  pause() {{ tourPlaying = false; emitTourState(); }},
  resume() {{ tourPlaying = true; paused = false; emitTourState(); }},
  stop() {{ tourPlaying = false; emitTourState(); }},
  isPlaying() {{ return tourPlaying && !paused; }}
}};

canvas.addEventListener('pointerdown', (e) => {{
  takeOver();
  dragging = true;
  lastX = e.clientX;
  lastY = e.clientY;
}});
window.addEventListener('pointermove', (e) => {{
  if (!dragging) return;
  yaw -= (e.clientX - lastX) * 0.007;
  pitch = Math.max(-0.25, Math.min(1.3, pitch + (e.clientY - lastY) * 0.006));
  lastX = e.clientX;
  lastY = e.clientY;
}});
window.addEventListener('pointerup', () => {{ dragging = false; }});
canvas.addEventListener('wheel', (e) => {{
  takeOver();
  dist = Math.max(5.5, Math.min(28, dist + e.deltaY * 0.01));
}}, {{ passive: true }});
window.addEventListener('keydown', (e) => {{
  if (e.code === 'KeyT' || e.key === 't' || e.key === 'T') window.__FABUSHI_TOUR__.start();
}});
window.addEventListener('fabushi:scene-command', (ev) => {{
  const cmd = ev?.detail?.command;
  if (cmd === 'tour_start' || cmd === 'tour_restart' || cmd === 'restart') window.__FABUSHI_TOUR__.start();
  else if (cmd === 'tour_pause' || cmd === 'interact') window.__FABUSHI_TOUR__.pause();
  else if (cmd === 'tour_resume' || cmd === 'browse') window.__FABUSHI_TOUR__.resume();
  else if (cmd === 'pause' || cmd === 'suspend') {{ paused = true; emitTourState(); }}
  else if (cmd === 'resume' || cmd === 'resume_view') {{ paused = false; emitTourState(); }}
}});
window.addEventListener('resize', () => {{
  camera.aspect = window.innerWidth / window.innerHeight;
  camera.updateProjectionMatrix();
  renderer.setSize(window.innerWidth, window.innerHeight);
}});

let prev = performance.now();
function tick(now) {{
  requestAnimationFrame(tick);
  const dt = Math.min(0.05, (now - prev) / 1000);
  prev = now;
  if (paused) return;
  const t = now * 0.001;
  crystal.rotation.y += dt * 0.7;
  crystal.position.y = 2.1 + Math.sin(t * 1.6) * 0.25;
  ring.rotation.z += dt * 0.22;
  for (const s of satellites) {{
    const a = s.phase + t * 0.65;
    s.mesh.position.set(Math.cos(a) * s.radius, s.y + Math.sin(t * 2 + s.phase) * 0.25, Math.sin(a) * s.radius);
    s.mesh.rotation.x += dt;
    s.mesh.rotation.y += dt * 0.8;
  }}
  if (tourPlaying) {{
    tourTime = (tourTime + dt) % TOUR_DURATION;
    const u = (tourTime / TOUR_DURATION) * Math.PI * 2;
    yaw = u;
    pitch = 0.36 + Math.sin(u * 2) * 0.2;
    dist = 12.5 + Math.cos(u * 3) * 2.4;
  }}
  syncCamera();
  renderer.render(scene, camera);
}}

syncCamera();
renderer.render(scene, camera);
window.ready = Promise.resolve(true);
emitTourState();
requestAnimationFrame(tick);
</script>
</body>
</html>
"#
    )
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

fn sanitize_interactive_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("scene-{}", Utc::now().timestamp() % 100_000)
    } else {
        trimmed
    }
}

fn collect_studio_project_extra_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("failed reading directory '{}': {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed reading directory entry: {e}"))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed inspecting '{}': {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlinks are forbidden inside interactive plugin project '{}'",
                path.display()
            ));
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_excluded_package_entry)
        {
            continue;
        }
        if meta.is_dir() {
            collect_studio_project_extra_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if matches!(
                rel.as_str(),
                MANIFEST_PATH | "integrity.sha256" | "signature.ed25519"
            ) || path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("fapp"))
            {
                continue;
            }
            let clean = validate_safe_archive_rel_path(&rel)
                .map_err(|r| format!("unsafe project file path '{rel}': {r}"))?;
            if meta.len() as usize > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(format!(
                    "project file '{clean}' exceeds single-file limit ({MAX_FAPP_SINGLE_FILE_BYTES} bytes)"
                ));
            }
            let bytes = fs::read(&path)
                .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
            out.insert(clean, bytes);
        }
    }
    Ok(())
}

async fn tool_package_interactive_asset(
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let tool_name = "miniapp_package_interactive_asset";
    let html_arg = get_non_empty_str(&args, "html_content");
    let project_dir_arg = get_non_empty_str(&args, "project_dir");
    let hosted_url_arg = get_non_empty_str(&args, "hosted_url");

    if html_arg.is_none() && project_dir_arg.is_none() && hosted_url_arg.is_none() {
        return HermesToolResult::err(
            tool_name,
            "Provide one of 'html_content', 'project_dir', or 'hosted_url' to package an interactive plugin, 3D scene, or game.",
        );
    }

    let preview_install = args
        .get("preview_install")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let publish = args
        .get("publish")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let visibility_raw = get_non_empty_str(&args, "visibility").unwrap_or("public");
    let asset_kind_override = match get_non_empty_str(&args, "asset_kind") {
        Some(raw) => match InteractiveAssetKind::parse(raw) {
            Some(k) => Some(k),
            None => {
                return HermesToolResult::err(
                    tool_name,
                    format!(
                        "Unsupported asset_kind '{raw}'. Expected: scene3d, game3d, game2d, animation2d, ui_plugin, web_game."
                    ),
                );
            }
        },
        None => None,
    };

    // Track A: Online Web Game / HostedUrl web app
    if let Some(raw_url) = hosted_url_arg {
        let normalized_url = match normalize_public_https_url(raw_url) {
            Ok(n) => n.normalized_url,
            Err(err) => {
                return HermesToolResult::err(
                    tool_name,
                    format!("Invalid hosted_url '{raw_url}': {err}"),
                );
            }
        };
        let mut prep_args = json!({
            "kind": "hostedUrl",
            "target": normalized_url,
            "category": get_non_empty_str(&args, "category").unwrap_or("game"),
            "visibility": visibility_raw,
            "source_track": "thirdPartyUrl",
        });
        if let Some(obj) = prep_args.as_object_mut() {
            if let Some(n) = get_non_empty_str(&args, "name") {
                obj.insert("name".to_string(), json!(n));
            }
            if let Some(d) = get_non_empty_str(&args, "description") {
                obj.insert("description".to_string(), json!(d));
            }
            let tags = parse_string_array(args.get("tags"));
            if !tags.is_empty() {
                obj.insert("tags".to_string(), json!(tags));
            }
        }
        let prep_res = tool_prepare_submission(prep_args, ctx).await;
        if !prep_res.success {
            return HermesToolResult::err(
                tool_name,
                prep_res
                    .error
                    .unwrap_or_else(|| "Failed preparing hostedUrl interactive web game".into()),
            );
        }
        let draft_id = prep_res
            .structured
            .as_ref()
            .and_then(|v| v.get("draftId"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let publish_result = if publish {
            if let Some(ref did) = draft_id {
                let rev_res = tool_request_official_review(
                    json!({
                        "draft_id": did,
                        "auto_publish": true,
                        "visibility": visibility_raw,
                    }),
                    ctx,
                )
                .await;
                Some(json!({
                    "success": rev_res.success,
                    "summary": rev_res.output,
                    "error": rev_res.error,
                    "detail": rev_res.structured,
                }))
            } else {
                None
            }
        } else {
            None
        };
        let payload = json!({
            "distributionKind": "hostedUrl",
            "assetKind": asset_kind_override.unwrap_or(InteractiveAssetKind::WebGame).as_str(),
            "hostedUrl": normalized_url,
            "draft": prep_res.structured,
            "publishResult": publish_result,
        });
        let summary = format!(
            "Prepared online interactive web game/app '{}' (distributionKind=hostedUrl, draft_id={:?}, publish={}).",
            normalized_url, draft_id, publish
        );
        return HermesToolResult::ok(tool_name, summary, Some(payload));
    }

    // Track B: Local interactive HTML / project directory -> standard offline-ready .fapp
    let studio_root = match resolve_studio_root() {
        Ok(root) => root,
        Err(err) => return HermesToolResult::err(tool_name, err),
    };

    let mut existing_manifest: Option<FabushiAppManifestV1> = None;
    let mut extra_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let (project_dir, raw_html) = if let Some(raw_dir) = project_dir_arg {
        let verified_dir = match resolve_confined_studio_or_workspace_path(raw_dir, ctx) {
            Ok(p) => p,
            Err(err) => return HermesToolResult::err(tool_name, err),
        };
        if !verified_dir.is_dir() {
            return HermesToolResult::err(
                tool_name,
                format!("project_dir '{}' is not an existing directory", verified_dir.display()),
            );
        }
        if let Ok(m_raw) = fs::read_to_string(verified_dir.join(MANIFEST_PATH)) {
            existing_manifest = serde_json::from_str::<FabushiAppManifestV1>(&m_raw).ok();
        }
        let mut collected = BTreeMap::new();
        if let Err(err) = collect_studio_project_extra_files(&verified_dir, &verified_dir, &mut collected) {
            return HermesToolResult::err(tool_name, err);
        }
        let html = if let Some(override_html) = html_arg {
            collected.remove("ui/web/index.html");
            override_html.to_string()
        } else {
            let entry_key = if collected.contains_key("ui/web/index.html") {
                "ui/web/index.html".to_string()
            } else if collected.contains_key("index.html") {
                "index.html".to_string()
            } else {
                match collected.keys().find(|k| k.ends_with(".html") || k.ends_with(".htm")).cloned() {
                    Some(k) => k,
                    None => {
                        return HermesToolResult::err(
                            tool_name,
                            format!("No HTML entrypoint found in '{}'", verified_dir.display()),
                        );
                    }
                }
            };
            let entry_bytes = collected.remove(&entry_key).unwrap_or_default();
            match String::from_utf8(entry_bytes) {
                Ok(s) => s,
                Err(_) => {
                    return HermesToolResult::err(
                        tool_name,
                        format!("HTML entrypoint '{entry_key}' must be valid UTF-8"),
                    );
                }
            }
        };
        let has_ui_prefix = collected.keys().any(|k| k.starts_with("ui/web/"));
        for (rel, bytes) in collected {
            let target = if has_ui_prefix
                || rel.starts_with("ui/")
                || rel.starts_with("assets/")
                || rel.starts_with("skills/")
                || rel.starts_with("workflows/")
            {
                rel
            } else {
                format!("ui/web/{rel}")
            };
            if target != "ui/web/index.html" {
                extra_files.insert(target, bytes);
            }
        }
        (verified_dir, html)
    } else {
        let html = html_arg.unwrap_or_default().to_string();
        let slug_seed = get_non_empty_str(&args, "slug")
            .or_else(|| get_non_empty_str(&args, "name"))
            .unwrap_or("interactive-scene");
        let slug = sanitize_interactive_slug(slug_seed);
        let dir = studio_root.join(&slug);
        if let Err(err) = fs::create_dir_all(dir.join("ui/web")) {
            return HermesToolResult::err(
                tool_name,
                format!("Failed creating project dir '{}': {err}", dir.display()),
            );
        }
        (dir, html)
    };

    let slug = get_non_empty_str(&args, "slug")
        .map(sanitize_interactive_slug)
        .or_else(|| existing_manifest.as_ref().map(|m| m.slug.clone()))
        .or_else(|| {
            project_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(sanitize_interactive_slug)
        })
        .unwrap_or_else(|| sanitize_interactive_slug("interactive-scene"));

    let name = get_non_empty_str(&args, "name")
        .map(ToOwned::to_owned)
        .or_else(|| existing_manifest.as_ref().map(|m| m.name.clone()))
        .unwrap_or_else(|| slug.replace('-', " "));

    let normalized_html = normalize_threejs_vendor_urls_for_fapp(&raw_html);
    let cat_hint = get_non_empty_str(&args, "category")
        .or_else(|| existing_manifest.as_ref().map(|m| m.category.as_str()));
    let mut interactive = detect_interactive_spec_from_html(&normalized_html, cat_hint);
    if let Some(k) = asset_kind_override {
        interactive.asset_kind = k;
    }
    if let Some(hint) = get_non_empty_str(&args, "controls_hint") {
        interactive.controls_hint = Some(hint.to_string());
    }

    let category = get_non_empty_str(&args, "category")
        .map(normalize_miniapp_category)
        .or_else(|| existing_manifest.as_ref().map(|m| normalize_miniapp_category(&m.category)))
        .unwrap_or_else(|| {
            if interactive.asset_kind.is_game() {
                "game".to_string()
            } else if interactive.asset_kind.is_3d()
                || interactive.asset_kind == InteractiveAssetKind::Animation2d
            {
                "entertainment".to_string()
            } else {
                "productivity".to_string()
            }
        });

    let description = get_non_empty_str(&args, "description")
        .map(ToOwned::to_owned)
        .or_else(|| {
            existing_manifest
                .as_ref()
                .map(|m| m.description.clone())
                .filter(|d| !d.trim().is_empty())
        })
        .unwrap_or_else(|| {
            format!(
                "{name} — Bot co-created {} interactive plugin for Fabushi Plugin Market & 刷一刷.",
                interactive.asset_kind.display_label_zh()
            )
        });

    let app_id = existing_manifest
        .as_ref()
        .map(|m| m.id.clone())
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("community.fabushi-studio.{slug}"));

    let version = existing_manifest
        .as_ref()
        .map(|m| m.version.clone())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "1.0.0".to_string());

    let author_name = ctx
        .miniapp_studio_bridge
        .as_ref()
        .map(|b| format!("Fabushi Creator ({})", b.current_user_id()))
        .or_else(|| existing_manifest.as_ref().map(|m| m.author.name.clone()))
        .unwrap_or_else(|| "Fabushi Creator".to_string());

    let tags = {
        let parsed = parse_string_array(args.get("tags"));
        if !parsed.is_empty() {
            parsed
        } else {
            existing_manifest
                .as_ref()
                .and_then(|m| m.listing.as_ref())
                .map(|l| l.tags.clone())
                .unwrap_or_default()
        }
    };

    let icon_emoji = get_non_empty_str(&args, "icon_emoji")
        .map(ToOwned::to_owned)
        .or_else(|| existing_manifest.as_ref().and_then(|m| m.icon_emoji.clone()));

    let pkg_input = InteractivePackageInput {
        app_id,
        slug: slug.clone(),
        name: name.clone(),
        version,
        description,
        category,
        author_name,
        creator_bot_user_id: ctx.bot_id.filter(|&id| id > 0),
        icon_emoji,
        trust_tier: AppTrustTier::LocalDev,
        source_track: AppSourceTrack::BotCoCreated,
        tags,
        html_content: normalized_html.clone(),
        extra_files,
        asset_kind_override,
        interactive_override: Some(interactive),
        normalize_threejs_vendor: true,
        ..InteractivePackageInput::default()
    };

    let built = match build_interactive_fapp_package(&pkg_input) {
        Ok(b) => b,
        Err(err) => return HermesToolResult::err(tool_name, err),
    };

    // Persist normalized project files + .fapp artifact in studio project directory
    if let Err(err) = fs::create_dir_all(project_dir.join("ui/web")) {
        return HermesToolResult::err(
            tool_name,
            format!("Failed creating ui/web dir: {err}"),
        );
    }
    if let Err(err) = fs::write(project_dir.join("ui/web/index.html"), &normalized_html) {
        return HermesToolResult::err(
            tool_name,
            format!("Failed writing normalized ui/web/index.html: {err}"),
        );
    }
    if let Ok(pretty_manifest) = serde_json::to_string_pretty(&built.manifest) {
        if let Err(err) = fs::write(
            project_dir.join(MANIFEST_PATH),
            format!("{pretty_manifest}\n"),
        ) {
            return HermesToolResult::err(
                tool_name,
                format!("Failed writing manifest.json: {err}"),
            );
        }
    }
    let fapp_out_path = project_dir.join(format!("{slug}.fapp"));
    if let Err(err) = fs::write(&fapp_out_path, &built.fapp_bytes) {
        return HermesToolResult::err(
            tool_name,
            format!("Failed writing {}: {err}", fapp_out_path.display()),
        );
    }

    let project_dir_str = project_dir.to_string_lossy().to_string();
    let fapp_path_str = fapp_out_path.to_string_lossy().to_string();

    let mut preview_val: Option<Value> = None;
    let mut preview_error: Option<String> = None;
    if preview_install {
        if let Some(ref bridge) = ctx.miniapp_studio_bridge {
            match bridge.preview_install_fapp_project(&project_dir_str).await {
                Ok(outcome) => {
                    preview_val = serde_json::to_value(&outcome).ok();
                }
                Err(err) => {
                    preview_error = Some(err);
                }
            }
        }
    }

    let mut publish_val: Option<Value> = None;
    if publish {
        let prep_res = tool_prepare_submission(
            json!({
                "kind": "fappBundle",
                "target": project_dir_str,
                "visibility": visibility_raw,
                "source_track": "botCoCreated",
            }),
            ctx,
        )
        .await;
        if prep_res.success {
            let draft_id = prep_res
                .structured
                .as_ref()
                .and_then(|v| v.get("draftId"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let preflight_passed = prep_res
                .structured
                .as_ref()
                .and_then(|v| v.get("preflightPassed"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if preflight_passed {
                if let Some(did) = draft_id {
                    let rev_res = tool_request_official_review(
                        json!({
                            "draft_id": did,
                            "auto_publish": true,
                            "visibility": visibility_raw,
                        }),
                        ctx,
                    )
                    .await;
                    publish_val = Some(json!({
                        "success": rev_res.success,
                        "draftId": did,
                        "summary": rev_res.output,
                        "error": rev_res.error,
                        "detail": rev_res.structured,
                    }));
                }
            } else {
                publish_val = Some(json!({
                    "success": false,
                    "stage": "preflight",
                    "summary": prep_res.output,
                    "detail": prep_res.structured,
                }));
            }
        } else {
            publish_val = Some(json!({
                "success": false,
                "stage": "prepare_submission",
                "error": prep_res.error,
            }));
        }
    }

    let payload = json!({
        "appId": built.manifest.id,
        "slug": built.manifest.slug,
        "name": built.manifest.name,
        "version": built.manifest.version,
        "category": built.manifest.category,
        "distributionKind": "fappBundle",
        "projectDir": project_dir_str,
        "fappPath": fapp_path_str,
        "packageSha256": built.package_sha256,
        "sizeBytes": built.fapp_bytes.len(),
        "interactive": built.interactive,
        "previewInstalled": preview_val.is_some(),
        "preview": preview_val,
        "previewError": preview_error,
        "publishResult": publish_val,
    });
    let tour_note = built
        .interactive
        .tour
        .as_ref()
        .filter(|t| t.supported)
        .map(|t| format!("tour={}", t.mode.as_str()))
        .unwrap_or_else(|| "tour=none".to_string());
    let summary = format!(
        "Packaged interactive {} '{}' ({} v{}, {} bytes, {}, offline_ready={}) at '{}'. preview_installed={}, publish_requested={}.",
        built.interactive.asset_kind.display_label_zh(),
        built.manifest.name,
        built.manifest.id,
        built.manifest.version,
        built.fapp_bytes.len(),
        tour_note,
        built.interactive.offline_ready,
        fapp_path_str,
        preview_val.is_some(),
        publish
    );
    HermesToolResult::ok(tool_name, summary, Some(payload))
}

async fn tool_prepare_submission(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(target) = get_non_empty_str(&args, "target") else {
        return HermesToolResult::err(
            "miniapp_prepare_submission",
            "Missing required parameter 'target'",
        );
    };
    let kind = match get_non_empty_str(&args, "kind") {
        Some(raw_kind) => match parse_distribution_kind(raw_kind) {
            Some(parsed) => parsed,
            None => {
                return HermesToolResult::err(
                    "miniapp_prepare_submission",
                    format!(
                        "Unsupported submission kind '{raw_kind}'. Expected 'hostedUrl' or 'fappBundle'."
                    ),
                );
            }
        },
        None => infer_distribution_kind_from_target(target, ctx),
    };

    let source_rev_id_ov = get_non_empty_str(&args, "source_rev_id").map(ToOwned::to_owned);
    let channel_ov = match get_non_empty_str(&args, "channel") {
        Some(raw) => match MiniAppReleaseChannel::from_str(raw) {
            Ok(ch) => Some(ch),
            Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
        },
        None => None,
    };
    let visibility_ov = match get_non_empty_str(&args, "visibility") {
        Some(raw) => match ContentVisibility::parse(raw) {
            Some(vis) => vis,
            None => {
                return HermesToolResult::err(
                    "miniapp_prepare_submission",
                    format!(
                        "Unsupported visibility '{raw}'. Expected 'public' or 'private'."
                    ),
                );
            }
        },
        None => ContentVisibility::Public,
    };

    let bridge = match require_bridge("miniapp_prepare_submission", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    let svc = bridge.submission_service();
    let provider_info = bridge.review_provider_info();

    let name_ov = get_non_empty_str(&args, "name").map(ToOwned::to_owned);
    let desc_ov = get_non_empty_str(&args, "description").map(ToOwned::to_owned);
    let cat_ov = get_non_empty_str(&args, "category").map(normalize_miniapp_category);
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

    let (draft, prepared_fapp_bytes) = match kind {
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
                    (draft, None)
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
                let raw_bytes = match read_bounded_fapp_bytes(&verified_target) {
                    Ok(b) => b,
                    Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
                };
                let hint = verified_target.file_name().and_then(|n| n.to_str());
                let is_plain = fabushi_harness::apps::extract_standard_archive(&raw_bytes, hint)
                    .map(|ex| !ex.had_integrity_or_signature)
                    .unwrap_or(false);
                if is_plain {
                    let dev_key = match load_developer_signing_key(&bridge.current_user_id()) {
                        Ok(k) => k,
                        Err(err) => {
                            return HermesToolResult::err(
                                "miniapp_prepare_submission",
                                format!("Developer signing key unavailable: {err}"),
                            );
                        }
                    };
                    let store_policy =
                        FappVerificationPolicy::default().allow_self_signed_community(true);
                    let normalized = match fabushi_harness::apps::normalize_plugin_archive_for_store_publish(
                        &raw_bytes,
                        hint,
                        Some((dev_key.signing_key(), dev_key.key_id.as_str())),
                        &store_policy,
                    ) {
                        Ok(n) => n,
                        Err(err) => {
                            return HermesToolResult::err(
                                "miniapp_prepare_submission",
                                format!("Failed normalizing plugin archive: {err}"),
                            );
                        }
                    };
                    let staged = match write_staged_fapp_artifact(
                        &normalized.verified.manifest.slug,
                        &normalized.canonical_zip_bytes,
                    ) {
                        Ok(p) => p,
                        Err(err) => return HermesToolResult::err("miniapp_prepare_submission", err),
                    };
                    (
                        normalized.canonical_zip_bytes,
                        None,
                        Some(staged),
                        AppSourceTrack::SdkUploaded,
                    )
                } else {
                    (raw_bytes, None, Some(verified_target), AppSourceTrack::SdkUploaded)
                }
            } else {
                return HermesToolResult::err(
                    "miniapp_prepare_submission",
                    format!(
                        "Target path '{}' does not exist as a directory or plugin archive (.zip/.tar.gz/.fapp)",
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
                Ok(draft) => (draft, Some(fapp_bytes)),
                Err(err) => {
                    return HermesToolResult::err("miniapp_prepare_submission", err.to_string());
                }
            }
        }
    };

    let (upgrade_diff, previous_version) = match resolve_upgrade_diff_for_draft(
        bridge.as_ref(),
        &draft,
        prepared_fapp_bytes.as_deref(),
        source_rev_id_ov.as_deref(),
    )
    .await
    {
        Some((diff, prev)) => (Some(diff), prev),
        None => (None, None),
    };
    let upgrade_diff_summary = upgrade_diff
        .as_ref()
        .map(|d| upgrade_report_to_summary_dto(d, previous_version.as_deref()));

    if source_rev_id_ov.is_some()
        || channel_ov.is_some()
        || upgrade_diff.is_some()
        || visibility_ov.is_private()
    {
        cache_draft_release_context(
            &draft.draft_id,
            DraftReleaseContext {
                source_rev_id: source_rev_id_ov.clone(),
                channel: channel_ov,
                previous_version,
                upgrade_diff,
                visibility: visibility_ov,
            },
        );
    }

    bridge.notify_review_progress_in_chat(
        ctx.chat_id,
        &draft.draft_id,
        &ReviewProgressEvent::Stage1Completed {
            passed: draft.preflight_report.passed,
            blocker_count: draft.preflight_report.blockers.len(),
            warning_count: draft.preflight_report.warnings.len(),
        },
    );

    let hosted_domain_host = draft
        .manifest
        .hosted_web
        .as_ref()
        .and_then(|hw| canonicalize_verifiable_domain(&hw.canonical_origin).ok());
    let domain_ownership_verified: Option<bool> = match hosted_domain_host.as_deref() {
        Some(host) => match bridge.list_my_verified_domains().await {
            Ok(resp) => Some(resp.domains.iter().any(|d| {
                d.normalized_host.eq_ignore_ascii_case(host)
                    && (d.status.is_empty() || d.status.eq_ignore_ascii_case("active"))
            })),
            Err(_) => None,
        },
        None => None,
    };

    let next_step = if !draft.preflight_report.passed {
        let blocker_hints = draft
            .preflight_report
            .blockers
            .iter()
            .take(5)
            .map(|b| format!("[{}] {}", b.code, b.message))
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Stage-1 preflight found {} blocking issue(s): {}. Fix these automatically and call miniapp_prepare_submission again. Zero AI tokens were spent.",
            draft.preflight_report.blockers.len(),
            blocker_hints
        )
    } else if visibility_ov.is_private() {
        format!(
            "Stage-1 preflight passed for private publishing (visibility=\"private\", 仅自己可见，免审核，0 AI tokens). Call miniapp_publish_submission(draft_id=\"{}\", visibility=\"private\") directly (or miniapp_request_official_review with auto_publish=true, visibility=\"private\") to save privately without AI review or quota usage.",
            draft.draft_id
        )
    } else if draft.distribution_kind == AppDistributionKind::HostedUrl
        && domain_ownership_verified == Some(false)
    {
        let host_label = hosted_domain_host.as_deref().unwrap_or("this domain");
        format!(
            "Stage-1 preflight passed, but domain ownership for '{host_label}' is NOT yet verified on your account. Standard 2-path workflow: (1) If you do NOT own '{host_label}', save it as a Personal Web Shortcut (个人网页快捷方式：仅自己可见、免审核、即时生效、不进入公共商店); (2) If you OWN '{host_label}' and want to publish to the Fabushi Public Store, call miniapp_create_domain_challenge(host_or_url=\"{host_label}\") -> place .well-known / DNS TXT / HTML <meta> -> miniapp_verify_domain_challenge(challenge_id), and then call miniapp_request_official_review(draft_id=\"{}\", auto_publish=true, visibility=\"public\") for server-side Official AI Review (official subscription models only) and automatic live publishing (自动上架).",
            draft.draft_id
        )
    } else if draft.distribution_kind == AppDistributionKind::HostedUrl {
        format!(
            "Stage-1 preflight passed. Ensure domain ownership is verified before public store listing (or advise Personal Web Shortcut if the user does not own the third-party website). Call miniapp_request_official_review(draft_id=\"{}\", auto_publish=true, visibility=\"public\") to submit to the Fabushi Official App Store where Fabushi's server-side Official AI Reviewer (official subscription designated models only) reviews and auto-publishes upon approval (自动上架).",
            draft.draft_id
        )
    } else {
        format!(
            "Stage-1 preflight passed. Call miniapp_request_official_review(draft_id=\"{}\", auto_publish=true, visibility=\"public\") to submit to the Fabushi Official App Store where Fabushi's server-side Official AI Reviewer (official subscription designated models only) reviews and auto-publishes upon approval (自动上架), or pass visibility=\"private\" for owner-only publishing bypassing AI review.",
            draft.draft_id
        )
    };

    let payload = json!({
        "draftId": draft.draft_id,
        "appId": draft.app_id,
        "slug": draft.slug,
        "distributionKind": draft.distribution_kind,
        "sourceTrack": draft.source_track,
        "sourceRevId": source_rev_id_ov,
        "channel": channel_ov.map(MiniAppReleaseChannel::as_str),
        "visibility": visibility_ov.as_str(),
        "upgradeDiffAvailable": upgrade_diff_summary.is_some(),
        "upgradeDiffSummary": upgrade_diff_summary,
        "status": draft.status,
        "contentSha256": draft.content_sha256,
        "hostedDomain": hosted_domain_host,
        "domainOwnershipVerified": domain_ownership_verified,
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
    let source_rev_id_arg = get_non_empty_str(&args, "source_rev_id").map(ToOwned::to_owned);
    let channel_arg = match get_non_empty_str(&args, "channel") {
        Some(raw) => match MiniAppReleaseChannel::from_str(raw) {
            Ok(ch) => Some(ch),
            Err(err) => return HermesToolResult::err("miniapp_request_official_review", err),
        },
        None => None,
    };
    let visibility_arg = match get_non_empty_str(&args, "visibility") {
        Some(raw) => match ContentVisibility::parse(raw) {
            Some(vis) => Some(vis),
            None => {
                return HermesToolResult::err(
                    "miniapp_request_official_review",
                    format!(
                        "Unsupported visibility '{raw}'. Expected 'public' or 'private'."
                    ),
                );
            }
        },
        None => None,
    };
    let auto_publish = args
        .get("auto_publish")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| ctx.chat_id.is_some());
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
            return HermesToolResult::err(
                "miniapp_request_official_review",
                format_submission_error_friendly(&err),
            );
        }
    };

    if !draft.preflight_report.passed {
        let reason = format!(
            "Draft '{}' failed Stage-1 preflight with {} blocker(s); fix preflight blockers before publishing.",
            draft.draft_id,
            draft.preflight_report.blockers.len().max(1)
        );
        bridge.notify_review_progress_in_chat(
            ctx.chat_id,
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: reason.clone(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", reason);
    }

    let mut early_release_ctx =
        get_cached_draft_release_context(&draft.draft_id).unwrap_or_default();
    if let Some(ref rev_id) = source_rev_id_arg {
        early_release_ctx.source_rev_id = Some(rev_id.clone());
    }
    if let Some(ch) = channel_arg {
        early_release_ctx.channel = Some(ch);
    }
    if let Some(vis) = visibility_arg {
        early_release_ctx.visibility = vis;
    }

    // Private submissions (`visibility="private"`) bypass client & server AI moderation completely:
    // zero LLM provider requirement, zero user AI quota consent, zero AI tokens spent.
    if early_release_ctx.visibility.is_private() {
        cache_draft_release_context(&draft.draft_id, early_release_ctx.clone());
        let zero_usage = ReviewTokenUsage {
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
        };
        if !auto_publish {
            let payload = json!({
                "draftId": draft.draft_id,
                "appId": draft.app_id,
                "slug": draft.slug,
                "status": draft.status,
                "visibility": "private",
                "privateExempt": true,
                "reviewMode": "privateBypass",
                "sourceRevId": early_release_ctx.source_rev_id,
                "channel": early_release_ctx.channel.map(MiniAppReleaseChannel::as_str),
                "contentSha256": draft.content_sha256,
                "canPublish": true,
                "submitted": false,
                "autoPublished": false,
                "published": false,
                "tokenUsage": zero_usage,
            });
            let summary = format!(
                "Private draft '{}' (visibility=private, 仅自己可见，免审核，0 AI tokens) passed Stage-1 preflight. Call miniapp_publish_submission(draft_id=\"{}\", visibility=\"private\") to save privately without AI moderation.",
                draft.draft_id, draft.draft_id
            );
            return HermesToolResult::ok(
                "miniapp_request_official_review",
                summary,
                Some(payload),
            );
        }

        match publish_private_draft_internal(
            &draft.draft_id,
            ctx.chat_id,
            early_release_ctx.source_rev_id.as_deref(),
            early_release_ctx.channel,
            &bridge,
        )
        .await
        {
            Ok((resp, effective_source_rev_id, effective_channel)) => {
                let final_status = map_server_status_to_local(&resp.status);
                let is_live_published = is_live_published_status(&resp.status);
                let pub_val = build_publish_response_json(
                    &draft.draft_id,
                    &resp,
                    effective_source_rev_id.as_deref(),
                    effective_channel.as_deref(),
                    ContentVisibility::Private,
                );
                let payload = json!({
                    "draftId": draft.draft_id,
                    "appId": resp.app_id,
                    "slug": resp.slug,
                    "status": final_status,
                    "visibility": "private",
                    "privateExempt": is_live_published,
                    "reviewMode": "privateBypass",
                    "sourceRevId": effective_source_rev_id,
                    "channel": effective_channel,
                    "contentSha256": draft.content_sha256,
                    "canPublish": false,
                    "submitted": true,
                    "autoPublished": is_live_published,
                    "published": is_live_published,
                    "tokenUsage": zero_usage,
                    "publishResult": pub_val,
                });
                let summary = if is_live_published {
                    format!(
                        "私密发布成功（visibility=private，仅自己可见，已跳过 AI 审核，0 token 消耗）：draft='{}', '{}' (app_id={}, status={}, deep_link={})。无需重复调用 miniapp_publish_submission。",
                        draft.draft_id, resp.slug, resp.app_id, resp.status, resp.deep_link
                    )
                } else {
                    format!(
                        "已提交私密草稿 '{}'（visibility=private，0 token 消耗），服务端返回状态 status='{}'（published=false）。",
                        draft.draft_id, resp.status
                    )
                };
                return HermesToolResult::ok(
                    "miniapp_request_official_review",
                    summary,
                    Some(payload),
                );
            }
            Err(pub_err) => {
                return HermesToolResult::err("miniapp_request_official_review", pub_err.message);
            }
        }
    }

    let provider = bridge.review_provider_info();
    if !provider.ready {
        let raw_reason = provider.message.clone().unwrap_or_else(|| {
            "No usable local LLM provider/quota is configured for Official Local AI Review. Configure a real AI provider in Settings first."
                .to_string()
        });
        let friendly = format_review_error_message_friendly(&raw_reason);
        bridge.notify_review_progress_in_chat(
            ctx.chat_id,
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: friendly.clone(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", friendly);
    }

    let consent_session_id = review_consent_session_id(&draft.draft_id);
    if let Err(err) = svc.issue_review_consent_request(&consent_session_id, &draft.draft_id) {
        let friendly = format_submission_error_friendly(&err);
        bridge.notify_review_progress_in_chat(
            ctx.chat_id,
            &draft.draft_id,
            &ReviewProgressEvent::ReviewFailed {
                reason: friendly.clone(),
            },
        );
        return HermesToolResult::err("miniapp_request_official_review", friendly);
    }

    bridge.notify_review_progress_in_chat(
        ctx.chat_id,
        &draft.draft_id,
        &ReviewProgressEvent::AwaitingUserConsent {
            draft_id: draft.draft_id.clone(),
            content_sha256: draft.content_sha256.clone(),
            estimated_input_tokens: draft.preflight_report.estimated_input_tokens,
            estimated_output_tokens: draft.preflight_report.estimated_output_tokens,
        },
    );

    let consent_ctx = ReviewConsentContext {
        chat_id: ctx.chat_id,
        bot_id: ctx.bot_id,
        session_id: ctx.session_id.clone(),
        auto_publish,
    };
    match bridge
        .request_user_review_consent_in_chat(&draft, &provider, &consent_ctx)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            let reason = "User declined or timed out confirming local AI quota spend for Official Review. Zero AI tokens were spent.".to_string();
            bridge.notify_review_progress_in_chat(
                ctx.chat_id,
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: reason.clone(),
                },
            );
            let payload = json!({
                "draftId": draft.draft_id,
                "approvedByUser": false,
                "autoPublished": false,
                "published": false,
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
            let friendly = format_review_error_message_friendly(&err);
            bridge.notify_review_progress_in_chat(
                ctx.chat_id,
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: friendly.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", friendly);
        }
    }

    let driver = match bridge.build_review_ai_driver() {
        Ok(d) => d,
        Err(err) => {
            let friendly = format_review_error_message_friendly(&err);
            bridge.notify_review_progress_in_chat(
                ctx.chat_id,
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: friendly.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", friendly);
        }
    };

    let dev_key = match load_developer_signing_key(&bridge.current_user_id()) {
        Ok(k) => k,
        Err(err) => {
            let friendly = format_review_error_message_friendly(&format!(
                "Developer signing key unavailable: {err}"
            ));
            bridge.notify_review_progress_in_chat(
                ctx.chat_id,
                &draft.draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: friendly.clone(),
                },
            );
            return HermesToolResult::err("miniapp_request_official_review", friendly);
        }
    };

    let fapp_bytes: Option<Vec<u8>> = match draft.distribution_kind {
        AppDistributionKind::FappBundle => {
            let Some(ref path) = draft.fapp_path else {
                let reason = format!(
                    "fappBundle draft '{}' is missing its staged .fapp artifact path",
                    draft.draft_id
                );
                bridge.notify_review_progress_in_chat(
                    ctx.chat_id,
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
                    let friendly = format_review_error_message_friendly(&err);
                    bridge.notify_review_progress_in_chat(
                        ctx.chat_id,
                        &draft.draft_id,
                        &ReviewProgressEvent::ReviewFailed {
                            reason: friendly.clone(),
                        },
                    );
                    return HermesToolResult::err("miniapp_request_official_review", friendly);
                }
            }
        }
        AppDistributionKind::HostedUrl => None,
    };

    let live_inspection: Option<WebsiteInspectionReport> = match draft.distribution_kind {
        AppDistributionKind::HostedUrl => {
            match get_cached_website_inspection(&draft.draft_id)
                .or_else(|| draft.website_inspection.clone())
            {
                Some(cached) => Some(cached),
                None => match draft.manifest.hosted_web.as_ref() {
                    Some(hw) => inspect_website_for_tool(&hw.launch_url).await.ok(),
                    None => None,
                },
            }
        }
        AppDistributionKind::FappBundle => None,
    };

    let mut release_ctx = get_cached_draft_release_context(&draft.draft_id).unwrap_or_default();
    if source_rev_id_arg.is_some() {
        release_ctx.source_rev_id = source_rev_id_arg;
    }
    if channel_arg.is_some() {
        release_ctx.channel = channel_arg;
    }
    if let Some(vis) = visibility_arg {
        release_ctx.visibility = vis;
    }
    if release_ctx.upgrade_diff.is_none() {
        if let Some((diff, prev_ver)) = resolve_upgrade_diff_for_draft(
            bridge.as_ref(),
            &draft,
            fapp_bytes.as_deref(),
            release_ctx.source_rev_id.as_deref(),
        )
        .await
        {
            release_ctx.upgrade_diff = Some(diff);
            if release_ctx.previous_version.is_none() {
                release_ctx.previous_version = prev_ver;
            }
        }
    }
    if release_ctx.source_rev_id.is_some()
        || release_ctx.channel.is_some()
        || release_ctx.upgrade_diff.is_some()
        || release_ctx.visibility.is_private()
    {
        cache_draft_release_context(&draft.draft_id, release_ctx.clone());
    }

    bridge.notify_review_progress_in_chat(
        ctx.chat_id,
        &draft.draft_id,
        &ReviewProgressEvent::AiReviewStarted {
            rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
            content_sha256: draft.content_sha256.clone(),
        },
    );

    let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
    let progress_bridge = Arc::clone(&bridge);
    let progress_draft_id = draft.draft_id.clone();
    let progress_chat_id = ctx.chat_id;
    let (updated, review_mode) = if let Some(ref upgrade_diff) = release_ctx.upgrade_diff {
        match run_diff_aware_official_review_for_draft(
            &svc,
            &consent_session_id,
            &draft.draft_id,
            driver.as_ref(),
            &dev_key,
            &bridge.client_version(),
            fapp_bytes.as_deref(),
            &policy,
            live_inspection.as_ref(),
            upgrade_diff,
        )
        .await
        {
            Ok(d) => (d, "diffAwareUpgrade"),
            Err(reason) => {
                let friendly = format_review_error_message_friendly(&reason);
                bridge.notify_review_progress_in_chat(
                    ctx.chat_id,
                    &draft.draft_id,
                    &ReviewProgressEvent::ReviewFailed {
                        reason: friendly.clone(),
                    },
                );
                return HermesToolResult::err("miniapp_request_official_review", friendly);
            }
        }
    } else {
        match svc
            .run_official_review_for_draft_with_progress(
                &consent_session_id,
                &draft.draft_id,
                driver.as_ref(),
                dev_key.signing_key(),
                &bridge.client_version(),
                fapp_bytes.as_deref(),
                Some(&policy),
                live_inspection.as_ref(),
                move |ev| {
                    progress_bridge.notify_review_progress_in_chat(
                        progress_chat_id,
                        &progress_draft_id,
                        &ev,
                    );
                },
            )
            .await
        {
            Ok(d) => (d, "full"),
            Err(err) => {
                let friendly = format_submission_error_friendly(&err);
                bridge.notify_review_progress_in_chat(
                    ctx.chat_id,
                    &draft.draft_id,
                    &ReviewProgressEvent::ReviewFailed {
                        reason: friendly.clone(),
                    },
                );
                return HermesToolResult::err("miniapp_request_official_review", friendly);
            }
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
        bridge.notify_review_progress_in_chat(
            ctx.chat_id,
            &updated.draft_id,
            &ReviewProgressEvent::DimensionEvaluated {
                dimension: dim_name.to_string(),
                score,
            },
        );
    }
    bridge.notify_review_progress_in_chat(
        ctx.chat_id,
        &updated.draft_id,
        &ReviewProgressEvent::VerdictEnforced {
            decision: attestation.verdict.decision,
            overall_score: attestation.verdict.overall_score,
            blocking_issues: attestation.verdict.blocking_issues.len(),
        },
    );
    bridge.notify_review_progress_in_chat(
        ctx.chat_id,
        &updated.draft_id,
        &ReviewProgressEvent::AttestationSigned {
            publisher_public_key_hex: attestation.publisher_public_key_hex.clone(),
            reviewed_at: attestation.reviewed_at.clone(),
        },
    );

    let can_publish = attestation.verdict.decision == ReviewDecision::Approve;
    let mut final_status = updated.status;
    let mut submitted = false;
    let mut published = false;
    let mut auto_published = false;
    let mut effective_visibility = release_ctx.visibility;
    let mut publish_result_json: Option<Value> = None;
    let mut publish_error: Option<String> = None;
    let mut publish_retryable = can_publish;

    if can_publish && auto_publish {
        match publish_approved_draft_internal(
            &updated.draft_id,
            ctx.chat_id,
            release_ctx.source_rev_id.as_deref(),
            release_ctx.channel,
            Some(release_ctx.visibility),
            &bridge,
        )
        .await
        {
            Ok((resp, effective_source_rev_id, effective_channel, submitted_visibility)) => {
                final_status = map_server_status_to_local(&resp.status);
                let is_live_published = is_live_published_status(&resp.status);
                submitted = true;
                published = is_live_published;
                auto_published = is_live_published;
                effective_visibility = submitted_visibility;
                publish_result_json = Some(build_publish_response_json(
                    &updated.draft_id,
                    &resp,
                    effective_source_rev_id.as_deref(),
                    effective_channel.as_deref(),
                    submitted_visibility,
                ));
            }
            Err(pub_err) => {
                publish_retryable = pub_err.retryable;
                if !pub_err.retryable {
                    final_status = SubmissionStatus::ServerRejected;
                }
                publish_error = Some(pub_err.message);
            }
        }
    }

    let mut payload = json!({
        "draftId": updated.draft_id,
        "appId": updated.app_id,
        "slug": updated.slug,
        "status": final_status,
        "visibility": effective_visibility.as_str(),
        "reviewMode": review_mode,
        "sourceRevId": release_ctx.source_rev_id,
        "channel": release_ctx.channel.map(MiniAppReleaseChannel::as_str),
        "contentSha256": updated.content_sha256,
        "rubricVersion": attestation.rubric_version,
        "providerName": attestation.provider_name,
        "modelId": attestation.model_id,
        "reviewedAt": attestation.reviewed_at,
        "canPublish": can_publish && !submitted && publish_retryable,
        "submitted": submitted,
        "autoPublished": auto_published,
        "published": published,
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
    if let Some(ref pub_val) = publish_result_json {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("publishResult".to_string(), pub_val.clone());
        }
    }
    if let Some(ref pub_err) = publish_error {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("publishError".to_string(), Value::String(pub_err.clone()));
        }
    }

    let summary = if auto_published && effective_visibility.is_private() {
        let pub_val = publish_result_json.as_ref();
        let store_status = pub_val
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("published");
        let deep_link = pub_val
            .and_then(|v| v.get("deepLink"))
            .and_then(Value::as_str)
            .unwrap_or("");
        format!(
            "私密发布成功（visibility=private，仅自己可见，已免除服务端 AI 审核）：draft='{}', '{}' (app_id={}, status={}, deep_link={})。无需重复调用 miniapp_publish_submission。",
            updated.draft_id, updated.slug, updated.app_id, store_status, deep_link
        )
    } else if auto_published {
        let pub_val = publish_result_json.as_ref();
        let store_status = pub_val
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("published");
        let deep_link = pub_val
            .and_then(|v| v.get("deepLink"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let review_score = pub_val
            .and_then(|v| v.get("reviewScore"))
            .and_then(Value::as_u64)
            .unwrap_or(attestation.verdict.overall_score as u64);
        format!(
            "Server-side Fabushi Official AI Review ({review_mode}) APPROVED draft '{}' (score={}/100, visibility=public) and AUTOMATICALLY PUBLISHED '{}' (app_id={}, status={}, deep_link={}) to the Official Fabushi App Store（官方订阅模型 AI 审核通过 · 已自动上架）. Do NOT call miniapp_publish_submission again; summarize the live published result for the user.",
            updated.draft_id,
            review_score,
            updated.slug,
            updated.app_id,
            store_status,
            deep_link
        )
    } else if submitted {
        let pub_val = publish_result_json.as_ref();
        let store_status = pub_val
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let audit_id = pub_val
            .and_then(|v| v.get("auditId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        format!(
            "已提交至 Fabushi 应用商店，服务端返回状态 status='{}'（published=false，audit_id={}）：draft='{}', app_id='{}', slug='{}'。请如实向用户反馈服务端状态（切勿宣称已上架），可通过 miniapp_list_my_submissions 查看最新审核结果。",
            store_status, audit_id, updated.draft_id, updated.app_id, updated.slug
        )
    } else if let Some(ref pub_err) = publish_error {
        if publish_retryable {
            format!(
                "Pre-submission verification ({review_mode}) passed for draft '{}' (score={}/100), but store upload failed transiently: {}. The signed payload is preserved — retry with miniapp_publish_submission(draft_id=\"{}\") without re-running verification.",
                updated.draft_id,
                attestation.verdict.overall_score,
                pub_err,
                updated.draft_id
            )
        } else {
            format!(
                "Pre-submission verification ({review_mode}) passed for draft '{}' (score={}/100), but Fabushi Server Official AI Review or store validation rejected the upload: {}. Fix the reported issue (for public websites, verify domain ownership first or advise saving as a Personal Web Shortcut / private visibility) before submitting again.",
                updated.draft_id,
                attestation.verdict.overall_score,
                pub_err
            )
        }
    } else if can_publish {
        format!(
            "Pre-submission verification ({review_mode}) passed for draft '{}' (score={}/100, visibility={}). Call miniapp_publish_submission(draft_id=\"{}\", visibility=\"{}\") to submit to the Official Fabushi App Store (public submissions are reviewed server-side by Fabushi's Official AI Reviewer using official subscription models and auto-published upon approval; private submissions bypass AI review).",
            updated.draft_id,
            attestation.verdict.overall_score,
            effective_visibility.as_str(),
            updated.draft_id,
            effective_visibility.as_str()
        )
    } else {
        format!(
            "Pre-submission verification ({review_mode}) returned '{}' for draft '{}' (score={}/100, blocking_issues={}, fix_hints={}). Explain the issues in plain language, automatically fix what can be repaired in code/metadata, re-prepare, and re-submit.",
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
    let source_rev_id_arg = get_non_empty_str(&args, "source_rev_id").map(ToOwned::to_owned);
    let channel_arg = match get_non_empty_str(&args, "channel") {
        Some(raw) => match MiniAppReleaseChannel::from_str(raw) {
            Ok(ch) => Some(ch),
            Err(err) => return HermesToolResult::err("miniapp_publish_submission", err),
        },
        None => None,
    };
    let visibility_arg = match get_non_empty_str(&args, "visibility") {
        Some(raw) => match ContentVisibility::parse(raw) {
            Some(vis) => Some(vis),
            None => {
                return HermesToolResult::err(
                    "miniapp_publish_submission",
                    format!(
                        "Unsupported visibility '{raw}'. Expected 'public' or 'private'."
                    ),
                );
            }
        },
        None => None,
    };

    let bridge = match require_bridge("miniapp_publish_submission", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    let svc = bridge.submission_service();

    let cached_ctx = get_cached_draft_release_context(draft_id);
    let requested_visibility = visibility_arg
        .or_else(|| cached_ctx.as_ref().map(|c| c.visibility))
        .unwrap_or(ContentVisibility::Public);

    // Idempotency guard: if this draft was already submitted/published (e.g. via auto_publish or private bypass),
    // return its truthful persisted status cleanly without issuing a duplicate server upload.
    if let Ok(Some(existing)) = svc.store().get(draft_id) {
        let has_valid_basis = requested_visibility.is_private()
            || existing
                .attestation
                .as_ref()
                .is_some_and(|a| a.verdict.decision == ReviewDecision::Approve);
        if matches!(
            existing.status,
            SubmissionStatus::Published | SubmissionStatus::PendingAdminReview
        ) && has_valid_basis
        {
            let effective_source_rev_id = source_rev_id_arg
                .or_else(|| cached_ctx.as_ref().and_then(|c| c.source_rev_id.clone()));
            let effective_channel = channel_arg
                .or_else(|| cached_ctx.as_ref().and_then(|c| c.channel))
                .map(|ch| ch.as_str().to_string());
            let effective_visibility = requested_visibility;
            let is_live = existing.status == SubmissionStatus::Published;
            let status_str = if is_live {
                "published"
            } else {
                existing.status.as_str()
            };
            let deep_link = format!("fabushi://apps/{}", existing.slug);
            let review_score = existing
                .attestation
                .as_ref()
                .map(|a| a.verdict.overall_score)
                .unwrap_or(0);
            let rubric_version = existing
                .attestation
                .as_ref()
                .map(|a| a.rubric_version.clone())
                .unwrap_or_else(|| OFFICIAL_REVIEW_RUBRIC_VERSION.to_string());
            let message = if !is_live {
                format!(
                    "已提交至 Fabushi 应用商店，当前服务端记录状态为 {status_str}（published=false），可通过 miniapp_list_my_submissions 查询最新结果。"
                )
            } else if effective_visibility.is_private() {
                "已私密发布（仅自己可见，免审核）。".to_string()
            } else {
                "已通过 Fabushi 官方订阅模型 AI 审核并自动上架商店。".to_string()
            };
            let next_step = if !is_live {
                "请通过 miniapp_list_my_submissions 查看服务端最新审核状态。"
            } else if effective_visibility.is_private() {
                "应用已私密保存，仅当前账号可见。"
            } else {
                "App is live in the Official Fabushi App Store."
            };
            let payload = json!({
                "draftId": existing.draft_id,
                "appId": existing.app_id,
                "slug": existing.slug,
                "version": existing.manifest.version,
                "distributionKind": existing.distribution_kind,
                "sourceRevId": effective_source_rev_id,
                "channel": effective_channel,
                "visibility": effective_visibility.as_str(),
                "status": status_str,
                "trustTier": existing.manifest.trust_tier,
                "contentSha256": existing.content_sha256,
                "reviewScore": review_score,
                "rubricVersion": rubric_version,
                "deepLink": deep_link,
                "auditId": existing.server_submission_id,
                "submitted": true,
                "published": is_live,
                "alreadySubmitted": true,
                "alreadyPublished": is_live,
                "message": message,
                "nextStep": next_step,
            });
            let summary = if !is_live {
                format!(
                    "已提交至 Fabushi 应用商店：draft='{}' ('{}', app_id={}, version={}, channel={}, status='{}', published=false)。可通过 miniapp_list_my_submissions 查询最新状态。",
                    existing.draft_id,
                    existing.slug,
                    existing.app_id,
                    existing.manifest.version,
                    effective_channel.as_deref().unwrap_or("stable"),
                    status_str
                )
            } else if effective_visibility.is_private() {
                format!(
                    "Draft '{}' ('{}', app_id={}, version={}, visibility=private) is already saved privately (仅自己可见，免审核, status={}).",
                    existing.draft_id,
                    existing.slug,
                    existing.app_id,
                    existing.manifest.version,
                    status_str
                )
            } else {
                format!(
                    "Draft '{}' ('{}', app_id={}, version={}, channel={}) is already published to the Official Fabushi App Store (status={}, review_score={}/100, deep_link={}).",
                    existing.draft_id,
                    existing.slug,
                    existing.app_id,
                    existing.manifest.version,
                    effective_channel.as_deref().unwrap_or("stable"),
                    status_str,
                    review_score,
                    deep_link
                )
            };
            return HermesToolResult::ok("miniapp_publish_submission", summary, Some(payload));
        }
    }

    let publish_res = if requested_visibility.is_private() {
        publish_private_draft_internal(
            draft_id,
            ctx.chat_id,
            source_rev_id_arg.as_deref(),
            channel_arg,
            &bridge,
        )
        .await
        .map(|(resp, rev, ch)| (resp, rev, ch, ContentVisibility::Private))
    } else {
        publish_approved_draft_internal(
            draft_id,
            ctx.chat_id,
            source_rev_id_arg.as_deref(),
            channel_arg,
            visibility_arg,
            &bridge,
        )
        .await
    };

    match publish_res {
        Ok((resp, effective_source_rev_id, effective_channel, effective_visibility)) => {
            let payload = build_publish_response_json(
                draft_id,
                &resp,
                effective_source_rev_id.as_deref(),
                effective_channel.as_deref(),
                effective_visibility,
            );
            let summary = if is_live_published_status(&resp.status) {
                if effective_visibility.is_private() {
                    format!(
                        "私密发布成功（visibility=private，仅自己可见，已免除 AI 审核）：'{}' (app_id={}, version={}, status={}, deep_link={}). {}",
                        resp.slug,
                        resp.app_id,
                        resp.version,
                        resp.status,
                        resp.deep_link,
                        resp.message
                    )
                } else {
                    format!(
                        "Published '{}' (app_id={}, version={}, channel={}, visibility=public) to Official Fabushi App Store via server-side Official AI Review auto-publish（官方订阅模型 AI 审核通过 · 已自动上架）: status={}, review_score={}/100, deep_link={}. {}",
                        resp.slug,
                        resp.app_id,
                        resp.version,
                        effective_channel.as_deref().unwrap_or("stable"),
                        resp.status,
                        resp.review_score,
                        resp.deep_link,
                        resp.message
                    )
                }
            } else {
                format!(
                    "Submitted '{}' (app_id={}, version={}, channel={}, visibility={}) to Official Fabushi App Store with status={} (published=false, review_score={}/100, audit_id={}). {}",
                    resp.slug,
                    resp.app_id,
                    resp.version,
                    effective_channel.as_deref().unwrap_or("stable"),
                    effective_visibility.as_str(),
                    resp.status,
                    resp.review_score,
                    resp.audit_id,
                    resp.message
                )
            };
            HermesToolResult::ok("miniapp_publish_submission", summary, Some(payload))
        }
        Err(pub_err) => HermesToolResult::err("miniapp_publish_submission", pub_err.message),
    }
}

struct PublishDraftError {
    message: String,
    retryable: bool,
}

fn build_publish_response_json(
    draft_id: &str,
    resp: &SubmitStoreAppResponse,
    source_rev_id: Option<&str>,
    channel: Option<&str>,
    visibility: ContentVisibility,
) -> Value {
    let is_live_published = is_live_published_status(&resp.status);
    let next_step = if is_live_published && visibility.is_private() {
        "已私密发布（仅自己可见，免审核），仅当前账号可见与使用。"
    } else if is_live_published {
        "已通过 Fabushi 官方订阅模型 AI 审核并自动上架商店，可通过 deepLink 打开。"
    } else {
        "服务端当前返回非上架状态，请通过 miniapp_list_my_submissions 查看详情与修改建议。"
    };
    json!({
        "draftId": draft_id,
        "appId": resp.app_id,
        "slug": resp.slug,
        "version": resp.version,
        "distributionKind": resp.distribution_kind,
        "sourceRevId": source_rev_id,
        "channel": channel,
        "visibility": visibility.as_str(),
        "status": resp.status,
        "trustTier": resp.trust_tier,
        "contentSha256": resp.content_sha256,
        "reviewScore": resp.review_score,
        "rubricVersion": resp.rubric_version,
        "deepLink": resp.deep_link,
        "auditId": resp.audit_id,
        "publishedAt": resp.published_at,
        "submitted": true,
        "published": is_live_published,
        "alreadySubmitted": false,
        "alreadyPublished": false,
        "message": resp.message,
        "nextStep": next_step,
    })
}

fn format_submission_error_friendly(err: &SubmissionError) -> String {
    match err {
        SubmissionError::Reviewer(rev_err) => format_reviewer_error_friendly(rev_err),
        other => format_review_error_message_friendly(&other.to_string()),
    }
}

fn is_retryable_store_publish_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let non_retryable = [
        "duplicate_hosted_origin",
        "reserved_namespace",
        "preflight_blocked",
        "invalid_manifest",
        "invalid_review_attestation",
        "redirect_cloaking_blocked",
        "unverified_domain_ownership",
        "domain_ownership_unverified",
        "domain_verification_expired",
        "domain_owned_by_another_publisher",
        "third_party_policy_violation",
        "forbidden_trust_tier",
        "invalid_trust_tier",
        "400",
        "403",
        "409",
        "422",
    ];
    if non_retryable.iter().any(|needle| lower.contains(needle)) {
        return false;
    }
    let retryable = [
        "timeout",
        "timed out",
        "connection",
        "network",
        "dns",
        "reset",
        "temporarily",
        "unavailable",
        "unauthorized",
        "not signed in",
        "token",
        "401",
        "429",
        "500",
        "502",
        "503",
        "504",
    ];
    retryable.iter().any(|needle| lower.contains(needle))
}

/// Zero-AI-token upload helper for Private (`ContentVisibility::Private`) MiniApp submissions.
///
/// Validates Stage-1 preflight passed, reads any staged `.fapp` archive with SHA-256 verification,
/// and submits directly to the store server with `visibility=private` and `private_bypass`
/// metadata (no client AI review, no local LLM provider required, zero AI tokens spent).
async fn publish_private_draft_internal(
    draft_id: &str,
    chat_id: Option<i64>,
    source_rev_id_override: Option<&str>,
    channel_override: Option<MiniAppReleaseChannel>,
    bridge: &Arc<dyn MiniAppStudioHostBridge>,
) -> Result<(SubmitStoreAppResponse, Option<String>, Option<String>), PublishDraftError> {
    let svc = bridge.submission_service();
    let draft = svc
        .store()
        .get(draft_id)
        .map_err(|err| PublishDraftError {
            message: format_submission_error_friendly(&err),
            retryable: false,
        })?
        .ok_or_else(|| PublishDraftError {
            message: format!("Submission draft '{draft_id}' not found"),
            retryable: false,
        })?;

    let mut submit_req =
        private_draft_to_submit_request(&draft, &bridge.client_version()).map_err(|err| {
            PublishDraftError {
                message: format_review_error_message_friendly(&err),
                retryable: false,
            }
        })?;

    let cached_ctx = get_cached_draft_release_context(draft_id);
    let effective_source_rev_id = source_rev_id_override
        .map(ToOwned::to_owned)
        .or_else(|| cached_ctx.as_ref().and_then(|c| c.source_rev_id.clone()));
    let effective_channel = channel_override
        .or_else(|| cached_ctx.as_ref().and_then(|c| c.channel))
        .map(|ch| ch.as_str().to_string());
    let upgrade_diff_summary = cached_ctx.as_ref().and_then(|c| {
        c.upgrade_diff
            .as_ref()
            .map(|d| upgrade_report_to_summary_dto(d, c.previous_version.as_deref()))
    });

    submit_req.source_rev_id = effective_source_rev_id.clone();
    submit_req.channel = effective_channel.clone();
    submit_req.upgrade_diff_summary = upgrade_diff_summary;
    submit_req.visibility = ContentVisibility::Private;

    bridge.notify_review_progress_in_chat(
        chat_id,
        draft_id,
        &ReviewProgressEvent::PublishingStarted {
            draft_id: draft_id.to_string(),
        },
    );

    match bridge.submit_to_official_store(&submit_req).await {
        Ok(resp) => {
            let outcome_status = map_server_status_to_local(&resp.status);
            let _ = svc.mark_submission_outcome(
                draft_id,
                outcome_status,
                Some(resp.audit_id.clone()),
                None,
            );
            let deep_link = (!resp.deep_link.trim().is_empty()).then(|| resp.deep_link.clone());
            bridge.notify_review_progress_in_chat(
                chat_id,
                draft_id,
                &ReviewProgressEvent::Published {
                    app_id: resp.app_id.clone(),
                    slug: resp.slug.clone(),
                    status: resp.status.clone(),
                    deep_link,
                    review_score: None,
                },
            );
            Ok((resp, effective_source_rev_id, effective_channel))
        }
        Err(err) => {
            let retryable = is_retryable_store_publish_error(&err);
            let friendly = format_review_error_message_friendly(&format!(
                "Fabushi App Store rejected private submission: {err}"
            ));
            if !retryable {
                let _ = svc.mark_submission_outcome(
                    draft_id,
                    SubmissionStatus::ServerRejected,
                    None,
                    Some(friendly.clone()),
                );
            }
            bridge.notify_review_progress_in_chat(
                chat_id,
                draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: friendly.clone(),
                },
            );
            Err(PublishDraftError {
                message: friendly,
                retryable,
            })
        }
    }
}

/// Fail-closed upload helper shared by `miniapp_publish_submission` and
/// `miniapp_request_official_review(auto_publish=true)`.
///
/// Anti-spoofing invariant: reads ONLY the kernel-persisted & Ed25519-reverified approved payload
/// from `SubmissionService::get_approved_submission_payload`, emits `PublishingStarted` and
/// `Published` (carrying the truthful server `status`) or `ReviewFailed` progress events routed
/// to `chat_id`, preserves release context (`source_rev_id`, `channel`, `visibility`,
/// `upgrade_diff_summary`), and preserves `ReviewApproved` state on transient transport errors so
/// upload retry spends zero extra AI tokens.
async fn publish_approved_draft_internal(
    draft_id: &str,
    chat_id: Option<i64>,
    source_rev_id_override: Option<&str>,
    channel_override: Option<MiniAppReleaseChannel>,
    visibility_override: Option<ContentVisibility>,
    bridge: &Arc<dyn MiniAppStudioHostBridge>,
) -> Result<(SubmitStoreAppResponse, Option<String>, Option<String>, ContentVisibility), PublishDraftError>
{
    let svc = bridge.submission_service();

    let approved = svc
        .get_approved_submission_payload(draft_id)
        .map_err(|err| PublishDraftError {
            message: format_submission_error_friendly(&err),
            retryable: false,
        })?;

    let mut submit_req =
        approved_payload_to_submit_request(&approved).map_err(|err| PublishDraftError {
            message: format_review_error_message_friendly(&err),
            retryable: false,
        })?;

    let cached_ctx = get_cached_draft_release_context(draft_id);
    let effective_source_rev_id = source_rev_id_override
        .map(ToOwned::to_owned)
        .or_else(|| cached_ctx.as_ref().and_then(|c| c.source_rev_id.clone()));
    let effective_channel = channel_override
        .or_else(|| cached_ctx.as_ref().and_then(|c| c.channel))
        .map(|ch| ch.as_str().to_string());
    let effective_visibility = visibility_override
        .or_else(|| cached_ctx.as_ref().map(|c| c.visibility))
        .unwrap_or(ContentVisibility::Public);
    let upgrade_diff_summary = cached_ctx.as_ref().and_then(|c| {
        c.upgrade_diff
            .as_ref()
            .map(|d| upgrade_report_to_summary_dto(d, c.previous_version.as_deref()))
    });

    submit_req.source_rev_id = effective_source_rev_id.clone();
    submit_req.channel = effective_channel.clone();
    submit_req.upgrade_diff_summary = upgrade_diff_summary;
    submit_req.visibility = effective_visibility;

    bridge.notify_review_progress_in_chat(
        chat_id,
        draft_id,
        &ReviewProgressEvent::PublishingStarted {
            draft_id: draft_id.to_string(),
        },
    );

    match bridge.submit_to_official_store(&submit_req).await {
        Ok(resp) => {
            let outcome_status = map_server_status_to_local(&resp.status);
            let _ = svc.mark_submission_outcome(
                draft_id,
                outcome_status,
                Some(resp.audit_id.clone()),
                None,
            );
            let deep_link = (!resp.deep_link.trim().is_empty()).then(|| resp.deep_link.clone());
            bridge.notify_review_progress_in_chat(
                chat_id,
                draft_id,
                &ReviewProgressEvent::Published {
                    app_id: resp.app_id.clone(),
                    slug: resp.slug.clone(),
                    status: resp.status.clone(),
                    deep_link,
                    review_score: Some(resp.review_score),
                },
            );
            Ok((
                resp,
                effective_source_rev_id,
                effective_channel,
                effective_visibility,
            ))
        }
        Err(err) => {
            let retryable = is_retryable_store_publish_error(&err);
            let lower = err.to_ascii_lowercase();
            let friendly = if lower.contains("domain_ownership_unverified")
                || lower.contains("unverified_domain_ownership")
                || lower.contains("domain_verification_expired")
                || lower.contains("domain_owned_by_another_publisher")
            {
                format!(
                    "Official Fabushi App Store rejected submission ({err}). Standard 2-path guidance: (1) If you do NOT own this third-party website, save it as a Personal Web Shortcut (个人网页快捷方式：仅自己可见、即时生效、不进入公共商店); (2) If you OWN this domain, verify ownership first with miniapp_create_domain_challenge -> .well-known / DNS TXT / HTML <meta> -> miniapp_verify_domain_challenge, then resubmit."
                )
            } else {
                format_review_error_message_friendly(&format!(
                    "Official Fabushi App Store rejected submission: {err}"
                ))
            };
            let next_status = if retryable {
                SubmissionStatus::ReviewApproved
            } else {
                SubmissionStatus::ServerRejected
            };
            let _ = svc.mark_submission_outcome(
                draft_id,
                next_status,
                None,
                Some(friendly.clone()),
            );
            bridge.notify_review_progress_in_chat(
                chat_id,
                draft_id,
                &ReviewProgressEvent::ReviewFailed {
                    reason: friendly.clone(),
                },
            );
            Err(PublishDraftError {
                message: friendly,
                retryable,
            })
        }
    }
}

/// Auto-infers Track A (`hostedUrl`) vs Track B (`fappBundle`) when `kind` is omitted in
/// `miniapp_prepare_submission`, mirroring the CLI's target detection rules.
fn infer_distribution_kind_from_target(
    target: &str,
    ctx: &HermesToolContext,
) -> AppDistributionKind {
    let trimmed = target.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("://")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
    {
        return AppDistributionKind::HostedUrl;
    }

    let looks_like_local_path = trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('~')
        || fabushi_harness::apps::is_supported_plugin_archive_filename(&lower)
        || trimmed.contains('\\');
    if looks_like_local_path {
        return AppDistributionKind::FappBundle;
    }

    if let Ok(resolved) = resolve_confined_studio_or_workspace_path(trimmed, ctx) {
        if resolved.exists() {
            return AppDistributionKind::FappBundle;
        }
    }

    AppDistributionKind::HostedUrl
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

pub(super) fn require_bridge(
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

pub(super) fn get_non_empty_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn parse_string_array(val: Option<&Value>) -> Vec<String> {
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

fn is_live_published_status(status: &str) -> bool {
    normalize_status_key(status) == "published"
}

fn map_server_status_to_local(status: &str) -> SubmissionStatus {
    match normalize_status_key(status).as_str() {
        "published" => SubmissionStatus::Published,
        "pendingadminreview" | "pendinghumanreview" | "inreview" => {
            SubmissionStatus::PendingAdminReview
        }
        "changesrequested" | "reviewchangesrequested" => SubmissionStatus::ReviewChangesRequested,
        "unpublished" | "quarantined" | "suspended" => SubmissionStatus::Unpublished,
        "rejected" | "serverrejected" | "revoked" => SubmissionStatus::ServerRejected,
        "pendingdomainverification" | "draft" => SubmissionStatus::Draft,
        _ => SubmissionStatus::PendingAdminReview,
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
pub(super) fn resolve_confined_studio_or_workspace_path(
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

pub(super) fn read_bounded_fapp_bytes(path: &Path) -> Result<Vec<u8>, String> {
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
    let staged_path = staged_dir.join(format!("{slug_part}-{}.zip", &digest[..12]));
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
        manifest.category = normalize_miniapp_category(&c);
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
        consent_contexts: Arc<Mutex<Vec<ReviewConsentContext>>>,
        progress_events: Arc<Mutex<Vec<(String, ReviewProgressEvent)>>>,
        chat_progress_events: Arc<Mutex<Vec<(Option<i64>, String, ReviewProgressEvent)>>>,
        submitted_requests: Arc<Mutex<Vec<SubmitStoreAppRequest>>>,
        submit_status_override: Arc<Mutex<Option<String>>>,
        fail_submit_once: Arc<Mutex<Option<String>>>,
        managed_actions: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
        domain_verification_enabled: AtomicBool,
        domain_challenges: Arc<Mutex<HashMap<String, DomainChallengeDto>>>,
        verified_domains: Arc<Mutex<Vec<gpui_telegram_proto::miniapp_submission_contracts::VerifiedDomainDto>>>,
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
                consent_contexts: Arc::new(Mutex::new(Vec::new())),
                progress_events: Arc::new(Mutex::new(Vec::new())),
                chat_progress_events: Arc::new(Mutex::new(Vec::new())),
                submitted_requests: Arc::new(Mutex::new(Vec::new())),
                submit_status_override: Arc::new(Mutex::new(None)),
                fail_submit_once: Arc::new(Mutex::new(None)),
                managed_actions: Arc::new(Mutex::new(Vec::new())),
                domain_verification_enabled: AtomicBool::new(false),
                domain_challenges: Arc::new(Mutex::new(HashMap::new())),
                verified_domains: Arc::new(Mutex::new(Vec::new())),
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

        fn request_user_review_consent_in_chat<'a>(
            &'a self,
            draft: &'a SubmissionDraft,
            provider: &'a ReviewQuotaProviderInfo,
            consent_ctx: &'a ReviewConsentContext,
        ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
            if let Ok(mut guard) = self.consent_contexts.lock() {
                guard.push(consent_ctx.clone());
            }
            self.request_user_review_consent(draft, provider)
        }

        fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent) {
            if let Ok(mut guard) = self.progress_events.lock() {
                guard.push((draft_id.to_string(), event.clone()));
            }
        }

        fn notify_review_progress_in_chat(
            &self,
            chat_id: Option<i64>,
            draft_id: &str,
            event: &ReviewProgressEvent,
        ) {
            if let Ok(mut guard) = self.chat_progress_events.lock() {
                guard.push((chat_id, draft_id.to_string(), event.clone()));
            }
            self.notify_review_progress(draft_id, event);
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
            if let Some(err_msg) = self.fail_submit_once.lock().ok().and_then(|mut g| g.take()) {
                return Err(err_msg);
            }
            if let Ok(mut guard) = self.submitted_requests.lock() {
                guard.push(req.clone());
            }
            let status = self
                .submit_status_override
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "published".to_string());
            let message = if !is_live_published_status(&status) {
                format!("Submitted with server status '{status}'")
            } else if req.visibility.is_private() {
                "Saved privately (owner-only, bypassed AI moderation)".to_string()
            } else {
                "Approved by Fabushi Official AI Reviewer and auto-published to App Store"
                    .to_string()
            };
            Ok(SubmitStoreAppResponse {
                app_id: req.manifest.id.clone(),
                slug: req.manifest.slug.clone(),
                version: req.manifest.version.clone(),
                distribution_kind: req.distribution_kind,
                status,
                trust_tier: ProtoAppTrustTier::Community,
                content_sha256: req.preflight_report.content_sha256.clone(),
                review_score: req.review_attestation.verdict.overall_score,
                rubric_version: req.review_attestation.rubric_version.clone(),
                deep_link: format!("fabushi://apps/{}", req.manifest.slug),
                audit_id: "audit-mock-001".to_string(),
                published_at: "2026-12-07T03:00:00Z".to_string(),
                message,
            })
        }

        async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String> {
            let submitted = self
                .submitted_requests
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let status = self
                .submit_status_override
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "published".to_string());
            let items = submitted
                .into_iter()
                .map(|req| {
                    let version = req.manifest.version;
                    let repository_url = req
                        .manifest
                        .listing
                        .as_ref()
                        .and_then(|l| l.repository_url.clone());
                    let allow_remix = req
                        .manifest
                        .listing
                        .as_ref()
                        .is_some_and(|l| l.allow_remix);
                    let is_beta = req.channel.as_deref() == Some("beta");
                    MyAppSubmissionItemDto {
                        app_id: req.manifest.id,
                        slug: req.manifest.slug,
                        name: req.manifest.name,
                        description: req.manifest.description,
                        version: version.clone(),
                        category: req.manifest.category,
                        distribution_kind: req.distribution_kind,
                        trust_tier: ProtoAppTrustTier::Community,
                        status: status.clone(),
                        launch_url: req.manifest.hosted_web.map(|h| h.launch_url),
                        icon_url: None,
                        review_score: Some(req.review_attestation.verdict.overall_score),
                        rubric_version: Some(req.review_attestation.rubric_version),
                        review_summary: Some(req.review_attestation.verdict.summary),
                        install_count: 1,
                        created_at: "2026-12-07T03:00:00Z".to_string(),
                        updated_at: "2026-12-07T03:00:00Z".to_string(),
                        active_stable_version: (!is_beta).then(|| version.clone()),
                        active_beta_version: is_beta.then(|| version.clone()),
                        head_rev_id: req.source_rev_id,
                        repository_url,
                        allow_remix,
                        versions: vec![version],
                        visibility: req.visibility,
                        ..MyAppSubmissionItemDto::default()
                    }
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

        async fn create_domain_challenge(
            &self,
            host_or_url: &str,
        ) -> Result<DomainChallengeDto, String> {
            if !self.domain_verification_enabled.load(Ordering::SeqCst) {
                return Err("Domain ownership verification not supported on this host".to_string());
            }
            let host = canonicalize_verifiable_domain(host_or_url).map_err(|e| e.to_string())?;
            let challenge_id = format!("chg_mock_{}", host.replace('.', "_"));
            let token = format!("fabushi-site-verification=v1.{challenge_id}.mockmac");
            let dto = DomainChallengeDto {
                challenge_id: challenge_id.clone(),
                normalized_host: host.clone(),
                token: token.clone(),
                status: "pending".to_string(),
                method: None,
                expires_at: "2026-12-12T07:00:00Z".to_string(),
                verified_at: None,
                reverify_due_at: None,
                instructions: gpui_telegram_proto::miniapp_submission_contracts::DomainChallengeProofInstructionsDto {
                    well_known_txt_url: format!(
                        "https://{host}/.well-known/fabushi-site-verification.txt"
                    ),
                    well_known_json_url: format!(
                        "https://{host}/.well-known/fabushi-site-verification.json"
                    ),
                    dns_txt_host: format!("_fabushi-verify.{host}"),
                    dns_txt_apex_host: host,
                    html_meta_tag: format!(
                        "<meta name=\"fabushi-site-verification\" content=\"{token}\">"
                    ),
                },
            };
            if let Ok(mut guard) = self.domain_challenges.lock() {
                guard.insert(challenge_id, dto.clone());
            }
            Ok(dto)
        }

        async fn verify_domain_challenge(
            &self,
            challenge_id: &str,
            method: Option<&str>,
        ) -> Result<VerifyDomainChallengeResponse, String> {
            if !self.domain_verification_enabled.load(Ordering::SeqCst) {
                return Err("Domain ownership verification not supported on this host".to_string());
            }
            let chg = self
                .domain_challenges
                .lock()
                .ok()
                .and_then(|g| g.get(challenge_id).cloned())
                .ok_or_else(|| format!("Challenge '{challenge_id}' not found"))?;
            let effective_method = method.unwrap_or("well_known_file").to_string();
            let verified_entry =
                gpui_telegram_proto::miniapp_submission_contracts::VerifiedDomainDto {
                    normalized_host: chg.normalized_host.clone(),
                    owner_user_id: 42,
                    challenge_id: chg.challenge_id.clone(),
                    method: effective_method.clone(),
                    status: "active".to_string(),
                    verified_at: "2026-12-09T07:10:00Z".to_string(),
                    reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                };
            if let Ok(mut guard) = self.verified_domains.lock() {
                guard.retain(|d| d.normalized_host != verified_entry.normalized_host);
                guard.push(verified_entry);
            }
            Ok(VerifyDomainChallengeResponse {
                verified: true,
                challenge_id: chg.challenge_id,
                normalized_host: chg.normalized_host,
                method: effective_method,
                verified_at: "2026-12-09T07:10:00Z".to_string(),
                reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                resolved_ips: vec!["93.184.216.34".to_string()],
                probe_target: chg.instructions.well_known_txt_url,
                message: "Domain ownership verified".to_string(),
            })
        }

        async fn list_my_verified_domains(&self) -> Result<MyVerifiedDomainsResponse, String> {
            if !self.domain_verification_enabled.load(Ordering::SeqCst) {
                return Err("Domain ownership verification not supported on this host".to_string());
            }
            let domains = self
                .verified_domains
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            Ok(MyVerifiedDomainsResponse { domains })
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
            "帮我发布网站 sarvakosa.com",
            "把网站上架并提交审核",
            "查看我已发布的小程序列表和官方审核状态",
            "Please submit app sarvakosa.com to the Fabushi app store",
            "Please publish website sarvakosa.com",
            "Build a .fapp mini-app and publish app",
            "Publish a hostedUrl to web app store",
            "Run official review and submit miniapp",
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

        // 5. Tier-1 system prompt doctrine includes chat-native dual-track MiniApp Studio rules (zero modals).
        let assembled = PromptBuilder::new().build(PromptBuildInput::default());
        let t1 = &assembled.tier1_stable.content;
        assert!(t1.contains("miniapp_inspect_website"));
        assert!(t1.contains("miniapp_scaffold_project"));
        assert!(t1.contains("miniapp_prepare_submission"));
        assert!(t1.contains("miniapp_request_official_review"));
        assert!(t1.contains("miniapp_publish_submission"));
        assert!(t1.contains("hostedUrl") && t1.contains("fappBundle"));
        assert!(t1.contains("NEVER claim Desktop Bots cannot submit"));
        assert!(t1.contains("inline chat authorization card"));
        assert!(t1.contains("auto_publish=true"));
        assert!(
            !t1.contains("Desktop consent modal"),
            "Tier-1 doctrine must not reference legacy Desktop consent modal"
        );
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

    #[tokio::test]
    async fn miniapp_chat_auto_publish_infers_kind_routes_chat_id_and_is_idempotent() {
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
                        "privacyPermissions": 98,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 91,
                        "metadataStoreQuality": 90,
                        "urlWebSafety": 96
                    },
                    "overallScore": 94,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Safe public HTTPS reference dictionary ready for instant chat publish.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-chat-auto", 1)
            .with_chat_and_bot(Some(888), Some(777_000))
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
                                // 1. Omit `kind` -> auto-infers `hostedUrl` from bare domain.
                                let prep = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep.success, "prepare failed: {}", prep.output);
                                let prep_data = prep.structured.expect("prep data");
                                assert_eq!(prep_data["distributionKind"], "hostedUrl");
                                let draft_id = prep_data["draftId"].as_str().unwrap().to_string();

                                // 2. Omit `auto_publish` in active chat -> defaults to true,
                                // routes chat_id=888, runs review, and auto-publishes in 1 step.
                                let rev = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev.success, "review failed: {}", rev.output);
                                let rev_data = rev.structured.expect("review data");
                                assert_eq!(rev_data["autoPublished"], true);
                                assert_eq!(rev_data["published"], true);
                                assert_eq!(
                                    rev_data["publishResult"]["appId"],
                                    "web.thirdparty.com.sarvakosa"
                                );
                                assert_eq!(
                                    rev_data["publishResult"]["deepLink"],
                                    "fabushi://apps/sarvakosa-com"
                                );
                                assert_eq!(bridge.submitted_requests.lock().unwrap().len(), 1);
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 1);

                                let consent_ctxs = bridge.consent_contexts.lock().unwrap();
                                assert_eq!(consent_ctxs.len(), 1);
                                assert_eq!(
                                    consent_ctxs[0],
                                    ReviewConsentContext {
                                        chat_id: Some(888),
                                        bot_id: Some(777_000),
                                        session_id: "sess-chat-auto".to_string(),
                                        auto_publish: true,
                                    }
                                );

                                let chat_events = bridge.chat_progress_events.lock().unwrap();
                                assert!(
                                    chat_events.iter().all(|(cid, _, _)| *cid == Some(888)),
                                    "all progress events must route to originating chat_id"
                                );
                                assert!(chat_events.iter().any(|(_, _, ev)| matches!(
                                    ev,
                                    ReviewProgressEvent::PublishingStarted { .. }
                                )));
                                assert!(chat_events.iter().any(|(_, _, ev)| matches!(
                                    ev,
                                    ReviewProgressEvent::Published {
                                        review_score: Some(94),
                                        ..
                                    }
                                )));

                                // 3. Redundant miniapp_publish_submission is idempotent (0 extra uploads).
                                let dup_pub = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(dup_pub.success, "idempotent publish failed: {}", dup_pub.output);
                                let dup_data = dup_pub.structured.expect("dup pub data");
                                assert_eq!(dup_data["alreadyPublished"], true);
                                assert_eq!(dup_data["deepLink"], "fabushi://apps/sarvakosa-com");
                                assert_eq!(bridge.submitted_requests.lock().unwrap().len(), 1);
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_auto_publish_infers_fapp_slug_and_fails_closed_on_decline_or_reject() {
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
                        "securityMalware": 85,
                        "privacyPermissions": 60,
                        "contentLegalSafety": 90,
                        "functionalityRenderability": 80,
                        "metadataStoreQuality": 70,
                        "urlWebSafety": 90
                    },
                    "overallScore": 79,
                    "blockingIssues": [
                        {
                            "code": "privacy.disclosure_missing",
                            "dimension": "privacyPermissions",
                            "severity": "blocker",
                            "path": "manifest.json",
                            "message": "Missing privacy disclosure.",
                            "fixHint": "Add privacyDisclosure to manifest.json."
                        }
                    ],
                    "warnings": [],
                    "summary": "Privacy disclosure must be completed before auto-publishing.",
                    "fixHints": ["Add privacyDisclosure to manifest.json."]
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-fapp-failclosed", 1)
            .with_chat_and_bot(Some(901), Some(777_000))
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        let scaf = HermesToolExecutor::execute(
                            "miniapp_scaffold_project",
                            json!({
                                "slug": "chat-timer",
                                "name": "Chat Timer",
                                "description": "Simple local meditation timer built inside chat.",
                                "category": "productivity"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(scaf.success, "scaffold failed: {}", scaf.output);

                        // Omit `kind` and pass bare studio slug -> auto-infers `fappBundle`.
                        let prep = HermesToolExecutor::execute(
                            "miniapp_prepare_submission",
                            json!({ "target": "chat-timer" }),
                            &ctx,
                        )
                        .await;
                        assert!(prep.success, "prepare failed: {}", prep.output);
                        let prep_data = prep.structured.expect("prep data");
                        assert_eq!(prep_data["distributionKind"], "fappBundle");
                        let draft_id = prep_data["draftId"].as_str().unwrap().to_string();

                        // 1. User declines consent -> auto_publish=true MUST NOT call AI or publish.
                        bridge.auto_confirm_consent.store(false, Ordering::SeqCst);
                        let declined = HermesToolExecutor::execute(
                            "miniapp_request_official_review",
                            json!({ "draft_id": &draft_id, "auto_publish": true }),
                            &ctx,
                        )
                        .await;
                        assert!(declined.success);
                        let declined_data = declined.structured.expect("declined data");
                        assert_eq!(declined_data["approvedByUser"], false);
                        assert_eq!(declined_data["published"], false);
                        assert_eq!(driver_calls.load(Ordering::SeqCst), 0);
                        assert!(bridge.submitted_requests.lock().unwrap().is_empty());

                        // 2. User consents, reviewer returns changesRequested -> MUST NOT publish.
                        bridge.auto_confirm_consent.store(true, Ordering::SeqCst);
                        let rejected = HermesToolExecutor::execute(
                            "miniapp_request_official_review",
                            json!({ "draft_id": &draft_id, "auto_publish": true }),
                            &ctx,
                        )
                        .await;
                        assert!(rejected.success, "review failed: {}", rejected.output);
                        let rej_data = rejected.structured.expect("rejected data");
                        assert_eq!(rej_data["decision"], "changesRequested");
                        assert_eq!(rej_data["autoPublished"], false);
                        assert_eq!(rej_data["published"], false);
                        assert_eq!(rej_data["canPublish"], false);
                        assert!(bridge.submitted_requests.lock().unwrap().is_empty());
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_auto_publish_transient_upload_error_allows_zero_token_retry() {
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
                        "securityMalware": 95,
                        "privacyPermissions": 96,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 90,
                        "metadataStoreQuality": 90,
                        "urlWebSafety": 95
                    },
                    "overallScore": 94,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Approved dictionary site for transient retry verification.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        *bridge.fail_submit_once.lock().unwrap() =
            Some("HTTP 503 service temporarily unavailable".to_string());
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-retry", 1)
            .with_chat_and_bot(Some(902), Some(777_000))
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
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                let draft_id = prep.structured.unwrap()["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();

                                let rev = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id, "auto_publish": true }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev.success, "review call should succeed: {}", rev.output);
                                let rev_data = rev.structured.expect("rev data");
                                assert_eq!(rev_data["decision"], "approve");
                                assert_eq!(rev_data["published"], false);
                                assert_eq!(rev_data["canPublish"], true);
                                assert!(rev_data["publishError"].as_str().is_some());
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 1);

                                // Retry publish directly with 0 extra AI review calls.
                                let retry = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(retry.success, "retry publish failed: {}", retry.output);
                                assert_eq!(retry.structured.unwrap()["status"], "published");
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 1);
                                assert_eq!(bridge.submitted_requests.lock().unwrap().len(), 1);
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_request_official_review_forwards_repair_retry_progress_to_chat() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));

        let driver_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_fn = Arc::clone(&driver_calls);
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(move |_sys, user| {
                if calls_for_fn.load(Ordering::SeqCst) == 1 {
                    return "malformed non-json reviewer response".to_string();
                }
                let sha = user
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("Required contentSha256:")
                            .or_else(|| line.strip_prefix("contentSha256:"))
                    })
                    .map(str::trim)
                    .unwrap_or_default();
                json!({
                    "decision": "approve",
                    "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "contentSha256": sha,
                    "dimensions": {
                        "securityMalware": 94,
                        "privacyPermissions": 96,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 90,
                        "metadataStoreQuality": 91,
                        "urlWebSafety": 95
                    },
                    "overallScore": 94,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Repaired valid JSON verdict approving public dictionary website.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-repair-progress", 1)
            .with_chat_and_bot(Some(903), Some(777_000))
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
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep.success, "prep failed: {}", prep.output);
                                let draft_id = prep.structured.unwrap()["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();

                                let rev = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev.success, "review with repair failed: {}", rev.output);
                                let rev_data = rev.structured.expect("rev data");
                                assert_eq!(rev_data["published"], true);
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 2);

                                let chat_events = bridge.chat_progress_events.lock().unwrap();
                                assert!(
                                    chat_events.iter().any(|(cid, did, ev)| {
                                        *cid == Some(903)
                                            && did == &draft_id
                                            && matches!(
                                                ev,
                                                ReviewProgressEvent::RepairRetryStarted {
                                                    attempt: 1,
                                                    ..
                                                }
                                            )
                                    }),
                                    "RepairRetryStarted event must be forwarded to originating chat_id"
                                );
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn test_game_miniapp_category_normalization_and_scene_activation() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let ctx = HermesToolContext::new(tmp.path());
        let studio_root = tmp.path().join("studio");

        for prompt in [
            "帮我做一个贪吃蛇游戏",
            "开发一个小游戏给我玩",
            "Build an HTML5 arcade puzzle minigame",
            "Make a game for Fabushi",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"miniapp_studio"),
                "game prompt `{prompt}` must activate miniapp_studio scene, got {scenes:?}"
            );
        }

        let spec = find_tool_spec("miniapp_scaffold_project").expect("scaffold spec");
        let cat_desc = spec.parameters_schema["properties"]["category"]["description"]
            .as_str()
            .expect("category description");
        assert!(cat_desc.contains("\"game\""));

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root.clone(), async {
                let res = HermesToolExecutor::execute(
                    "miniapp_scaffold_project",
                    json!({
                        "slug": "snake-arena",
                        "name": "Snake Arena",
                        "description": "Classic responsive HTML5 Canvas snake arcade game.",
                        "category": "小游戏"
                    }),
                    &ctx,
                )
                .await;
                assert!(res.success, "scaffold failed: {}", res.output);
                let data = res.structured.expect("structured payload");
                assert_eq!(data["category"], "game");
                assert_eq!(data["manifest"]["category"], "game");
                let web_index = data["webIndexPath"].as_str().expect("webIndexPath");
                let html = fs::read_to_string(web_index).expect("read scaffolded html");
                assert!(
                    html.contains("<canvas"),
                    "game category scaffold must use HTML5 Canvas game starter template"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_domain_challenge_verify_and_list_tools_roundtrip() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));
        let driver = Arc::new(MockReviewAiDriver {
            verdict_fn: Arc::new(|_, _| "{}".to_string()),
            calls: Arc::new(AtomicUsize::new(0)),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-domain-verify", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        // 0. When host does not implement domain verification, tools fail closed honestly.
        let unsupported = HermesToolExecutor::execute(
            "miniapp_list_verified_domains",
            json!({}),
            &ctx,
        )
        .await;
        assert!(!unsupported.success);
        assert!(unsupported.output.contains("not supported"));

        // Enable domain verification on mock bridge.
        bridge
            .domain_verification_enabled
            .store(true, Ordering::SeqCst);

        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");
        let inspector: TestWebsiteInspectorFn = Arc::new(build_mock_sarvakosa_inspection);

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        TEST_WEBSITE_INSPECTOR_OVERRIDE
                            .scope(inspector, async {
                                // 1. Inspect website surfaces 2-path standard workflow guidance.
                                let inspect = HermesToolExecutor::execute(
                                    "miniapp_inspect_website",
                                    json!({ "url": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(inspect.success, "inspect failed: {}", inspect.output);
                                assert!(inspect.output.contains("Personal Web Shortcut"));
                                assert!(inspect.output.contains("miniapp_create_domain_challenge"));
                                let inspect_data = inspect.structured.expect("inspect data");
                                assert_eq!(inspect_data["verifiableDomain"], "sarvakosa.com");
                                assert_eq!(
                                    inspect_data["publishWorkflowPaths"]["personalWebShortcut"]
                                        ["requiresDomainVerification"],
                                    false
                                );
                                assert_eq!(
                                    inspect_data["publishWorkflowPaths"]["publicStoreSubmission"]
                                        ["requiresDomainVerification"],
                                    true
                                );

                                // 2. Prepare submission before domain verification reports domainOwnershipVerified=false.
                                let prep_before = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep_before.success, "prep failed: {}", prep_before.output);
                                let prep_before_data = prep_before.structured.expect("prep data");
                                assert_eq!(prep_before_data["domainOwnershipVerified"], false);
                                assert!(
                                    prep_before.output.contains("miniapp_create_domain_challenge")
                                );
                                assert!(prep_before.output.contains("Personal Web Shortcut"));

                                // 3. Create domain challenge rejects bare IP literals and succeeds for public domain.
                                let bad_ip = HermesToolExecutor::execute(
                                    "miniapp_create_domain_challenge",
                                    json!({ "host_or_url": "https://1.1.1.1/" }),
                                    &ctx,
                                )
                                .await;
                                assert!(!bad_ip.success);

                                let chg = HermesToolExecutor::execute(
                                    "miniapp_create_domain_challenge",
                                    json!({ "host_or_url": "https://sarvakosa.com/" }),
                                    &ctx,
                                )
                                .await;
                                assert!(chg.success, "challenge failed: {}", chg.output);
                                let chg_data = chg.structured.expect("challenge data");
                                let challenge_id = chg_data["challengeId"]
                                    .as_str()
                                    .expect("challengeId")
                                    .to_string();
                                assert_eq!(chg_data["normalizedHost"], "sarvakosa.com");
                                assert!(chg_data["instructions"]["wellKnownTxtUrl"]
                                    .as_str()
                                    .unwrap()
                                    .contains("/.well-known/fabushi-site-verification.txt"));
                                assert!(chg_data["instructions"]["dnsTxtHost"]
                                    .as_str()
                                    .unwrap()
                                    .starts_with("_fabushi-verify."));

                                // 4. Verify rejects unsupported method upfront, succeeds with valid/omitted method.
                                let bad_method = HermesToolExecutor::execute(
                                    "miniapp_verify_domain_challenge",
                                    json!({
                                        "challenge_id": &challenge_id,
                                        "method": "bogus_method"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(!bad_method.success);

                                let verify = HermesToolExecutor::execute(
                                    "miniapp_verify_domain_challenge",
                                    json!({
                                        "challenge_id": &challenge_id,
                                        "method": "well_known_file"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(verify.success, "verify failed: {}", verify.output);
                                let verify_data = verify.structured.expect("verify data");
                                assert_eq!(verify_data["verified"], true);
                                assert_eq!(verify_data["normalizedHost"], "sarvakosa.com");
                                assert_eq!(verify_data["method"], "well_known_file");

                                // 5. List verified domains now includes sarvakosa.com, and prepare reports verified=true.
                                let domains = HermesToolExecutor::execute(
                                    "miniapp_list_verified_domains",
                                    json!({}),
                                    &ctx,
                                )
                                .await;
                                assert!(domains.success, "list domains failed: {}", domains.output);
                                let domains_data = domains.structured.expect("domains data");
                                assert_eq!(domains_data["count"], 1);
                                assert_eq!(
                                    domains_data["domains"][0]["normalizedHost"],
                                    "sarvakosa.com"
                                );

                                let prep_after = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep_after.success);
                                assert_eq!(
                                    prep_after.structured.unwrap()["domainOwnershipVerified"],
                                    true
                                );
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_official_ai_auto_publish_private_visibility_and_honest_status_reporting() {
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
                        "privacyPermissions": 98,
                        "contentLegalSafety": 95,
                        "functionalityRenderability": 92,
                        "metadataStoreQuality": 90,
                        "urlWebSafety": 96
                    },
                    "overallScore": 95,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Safe verified website ready for Official AI auto-publish.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-official-ai-mod", 1)
            .with_chat_and_bot(Some(910), Some(777_000))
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
                                // A. Public submission auto-publishes via server-side Official AI Review (zero human-review wording).
                                let prep = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com", "visibility": "public" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep.success, "prep failed: {}", prep.output);
                                assert!(!prep.output.contains("人工审核"));
                                let prep_data = prep.structured.unwrap();
                                assert_eq!(prep_data["visibility"], "public");
                                let draft_id =
                                    prep_data["draftId"].as_str().unwrap().to_string();

                                let rev = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id, "auto_publish": true }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev.success, "review failed: {}", rev.output);
                                assert!(rev.output.contains("AUTOMATICALLY PUBLISHED"));
                                assert!(rev.output.contains("已自动上架"));
                                assert!(!rev.output.contains("人工审核"));
                                let rev_data = rev.structured.expect("rev data");
                                assert_eq!(rev_data["submitted"], true);
                                assert_eq!(rev_data["published"], true);
                                assert_eq!(rev_data["autoPublished"], true);
                                assert_eq!(rev_data["visibility"], "public");
                                assert_eq!(rev_data["publishResult"]["status"], "published");
                                assert_eq!(rev_data["publishResult"]["visibility"], "public");
                                assert_eq!(driver_calls.load(Ordering::SeqCst), 1);
                                assert_eq!(
                                    bridge.submitted_requests.lock().unwrap()[0].visibility,
                                    ContentVisibility::Public
                                );

                                // B1. Private submission via miniapp_request_official_review(auto_publish=true)
                                //     bypasses client AI review completely (0 LLM calls, private_bypass attestation).
                                let prep_priv = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com", "visibility": "private" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep_priv.success, "private prep failed: {}", prep_priv.output);
                                let prep_priv_data = prep_priv.structured.unwrap();
                                assert_eq!(prep_priv_data["visibility"], "private");
                                let draft_id_priv =
                                    prep_priv_data["draftId"].as_str().unwrap().to_string();

                                let rev_priv = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id_priv, "auto_publish": true }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev_priv.success, "private publish failed: {}", rev_priv.output);
                                assert!(rev_priv.output.contains("私密发布成功"));
                                assert!(rev_priv.output.contains("仅自己可见"));
                                assert!(!rev_priv.output.contains("人工审核"));
                                let rev_priv_data = rev_priv.structured.expect("rev priv data");
                                assert_eq!(rev_priv_data["published"], true);
                                assert_eq!(rev_priv_data["privateExempt"], true);
                                assert_eq!(rev_priv_data["visibility"], "private");
                                assert_eq!(rev_priv_data["reviewMode"], "privateBypass");
                                assert_eq!(rev_priv_data["tokenUsage"]["totalTokens"], 0);
                                assert_eq!(
                                    driver_calls.load(Ordering::SeqCst),
                                    1,
                                    "Private publish via review tool must spend 0 LLM calls"
                                );
                                {
                                    let reqs = bridge.submitted_requests.lock().unwrap();
                                    assert_eq!(reqs[1].visibility, ContentVisibility::Private);
                                    assert_eq!(
                                        reqs[1].review_attestation.provider_name,
                                        "private_bypass"
                                    );
                                    assert_eq!(reqs[1].review_attestation.token_usage.total_tokens, 0);
                                }

                                // Idempotent call preserves private visibility without duplicate upload.
                                let dup_priv = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id_priv }),
                                    &ctx,
                                )
                                .await;
                                assert!(dup_priv.success);
                                assert_eq!(dup_priv.structured.unwrap()["visibility"], "private");
                                assert_eq!(bridge.submitted_requests.lock().unwrap().len(), 2);

                                // B2. Direct private publish (`prepare` -> `miniapp_publish_submission` without review)
                                //     also succeeds cleanly with 0 LLM calls.
                                let prep_priv_direct = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com", "visibility": "private" }),
                                    &ctx,
                                )
                                .await;
                                assert!(prep_priv_direct.success);
                                let draft_id_priv_direct = prep_priv_direct.structured.unwrap()
                                    ["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();
                                let pub_priv_direct = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({
                                        "draft_id": &draft_id_priv_direct,
                                        "visibility": "private"
                                    }),
                                    &ctx,
                                )
                                .await;
                                assert!(
                                    pub_priv_direct.success,
                                    "direct private publish failed: {}",
                                    pub_priv_direct.output
                                );
                                assert!(pub_priv_direct.output.contains("私密发布成功"));
                                assert_eq!(
                                    driver_calls.load(Ordering::SeqCst),
                                    1,
                                    "Direct private publish must spend 0 LLM calls"
                                );
                                assert_eq!(bridge.submitted_requests.lock().unwrap().len(), 3);
                                assert_eq!(
                                    bridge.submitted_requests.lock().unwrap()[2].visibility,
                                    ContentVisibility::Private
                                );

                                // C. Non-published server status is still reported honestly (published=false, zero human-review copy).
                                *bridge.submit_status_override.lock().unwrap() =
                                    Some("changes_requested".to_string());
                                let prep2 = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                let draft_id_2 = prep2.structured.unwrap()["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();
                                let rev2 = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id_2, "auto_publish": false }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev2.success);
                                assert_eq!(rev2.structured.unwrap()["canPublish"], true);

                                let pub2 = HermesToolExecutor::execute(
                                    "miniapp_publish_submission",
                                    json!({ "draft_id": &draft_id_2 }),
                                    &ctx,
                                )
                                .await;
                                assert!(pub2.success);
                                assert!(!pub2.output.starts_with("Published "));
                                assert!(!pub2.output.contains("人工审核"));
                                let pub2_data = pub2.structured.expect("pub2 data");
                                assert_eq!(pub2_data["status"], "changes_requested");
                                assert_eq!(pub2_data["published"], false);

                                // D. Server 403 domain_ownership_unverified is non-retryable and guides 2-path workflow.
                                *bridge.submit_status_override.lock().unwrap() = None;
                                *bridge.fail_submit_once.lock().unwrap() = Some(
                                    "HTTP 403 domain_ownership_unverified: verify domain ownership first"
                                        .to_string(),
                                );
                                let prep3 = HermesToolExecutor::execute(
                                    "miniapp_prepare_submission",
                                    json!({ "target": "sarvakosa.com" }),
                                    &ctx,
                                )
                                .await;
                                let draft_id_3 = prep3.structured.unwrap()["draftId"]
                                    .as_str()
                                    .unwrap()
                                    .to_string();
                                let rev3 = HermesToolExecutor::execute(
                                    "miniapp_request_official_review",
                                    json!({ "draft_id": &draft_id_3, "auto_publish": true }),
                                    &ctx,
                                )
                                .await;
                                assert!(rev3.success);
                                let rev3_data = rev3.structured.expect("rev3 data");
                                assert_eq!(rev3_data["published"], false);
                                assert_eq!(rev3_data["canPublish"], false);
                                let err_text = rev3_data["publishError"].as_str().unwrap_or("");
                                assert!(err_text.contains("Personal Web Shortcut"));
                                assert!(err_text.contains("miniapp_create_domain_challenge"));
                            })
                            .await;
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_scaffold_3d_scene_and_package_interactive_asset_e2e() {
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
                        "securityMalware": 98,
                        "privacyPermissions": 100,
                        "contentLegalSafety": 98,
                        "functionalityRenderability": 95,
                        "metadataStoreQuality": 92,
                        "urlWebSafety": 100
                    },
                    "overallScore": 97,
                    "blockingIssues": [],
                    "warnings": [],
                    "summary": "Safe offline Three.js 3D scene.",
                    "fixHints": []
                })
                .to_string()
            }),
            calls: Arc::clone(&driver_calls),
        });

        let bridge = Arc::new(MockMiniAppStudioBridge::new(Arc::clone(&svc), driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-3d-pack", 1)
            .with_miniapp_studio_bridge(bridge.clone());

        let studio_root = tmp.path().join("miniapp-studio");
        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root.clone(), async {
                // 1. Scaffold a 3D scene project with asset_kind="scene3d"
                let scaf = HermesToolExecutor::execute(
                    "miniapp_scaffold_project",
                    json!({
                        "slug": "crystal-isle",
                        "name": "Crystal Isle 3D",
                        "description": "Floating crystalline 3D world with guided camera tour.",
                        "category": "entertainment",
                        "asset_kind": "scene3d"
                    }),
                    &ctx,
                )
                .await;
                assert!(scaf.success, "scaffold failed: {}", scaf.output);
                let scaf_data = scaf.structured.expect("scaf structured");
                assert_eq!(scaf_data["assetKind"], "scene3d");
                assert_eq!(scaf_data["interactive"]["assetKind"], "scene3d");
                assert_eq!(scaf_data["interactive"]["tour"]["supported"], true);
                let html_path = scaf_data["webIndexPath"].as_str().expect("webIndexPath");
                let html_disk = fs::read_to_string(html_path).expect("read scaffolded html");
                assert!(html_disk.contains("/vendor/three@0.180.0/three.module.js"));
                assert!(html_disk.contains("window.__FABUSHI_TOUR__"));
                assert!(!html_disk.contains("cdn.jsdelivr.net"));

                // 2. Package raw HTML with CDN Three.js -> offline .fapp + local preview
                let cdn_html = r#"<!DOCTYPE html><html><head>
<script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js"}}</script>
</head><body><canvas id="c"></canvas><script type="module">
import * as THREE from 'three';
window.director = { startTour() {}, mode: 'tour' };
</script></body></html>"#;
                let packed = HermesToolExecutor::execute(
                    "miniapp_package_interactive_asset",
                    json!({
                        "slug": "world-slice-mini",
                        "name": "World Slice Mini",
                        "description": "Interactive Three.js miniature world slice with guided camera flight.",
                        "asset_kind": "scene3d",
                        "html_content": cdn_html,
                        "preview_install": true,
                        "publish": false
                    }),
                    &ctx,
                )
                .await;
                assert!(packed.success, "package failed: {}", packed.output);
                let pack_data = packed.structured.expect("pack structured");
                assert_eq!(pack_data["slug"], "world-slice-mini");
                assert_eq!(pack_data["interactive"]["assetKind"], "scene3d");
                assert_eq!(pack_data["interactive"]["offlineReady"], true);
                assert_eq!(pack_data["interactive"]["tour"]["supported"], true);
                assert_eq!(pack_data["previewInstalled"], true);
                let fapp_path = pack_data["fappPath"].as_str().expect("fappPath");
                assert!(Path::new(fapp_path).is_file());
                let saved_html = fs::read_to_string(
                    Path::new(pack_data["projectDir"].as_str().unwrap()).join("ui/web/index.html"),
                )
                .expect("read saved html");
                assert!(!saved_html.contains("cdn.jsdelivr.net"));
                assert!(saved_html.contains("/vendor/three@0.180.0/three.module.js"));
            })
            .await;
    }
}
