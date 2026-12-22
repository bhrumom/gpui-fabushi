#![forbid(unsafe_code)]

//! Unified Installable Mini-App (`.fapp`) Kernel Subsystem (`fabushi_harness::apps`).
//!
//! Single Layer-1 implementation shared across Desktop (GPUI), Server, CLI, and
//! Native Mobile (SwiftUI iOS + Kotlin/Compose Android via UniFFI):
//! - [`manifest`]: `fabushi.app/v1` schema, strict reverse-DNS/SemVer/capability/SSRF validation,
//!   capability negotiation, and the upgrade Permission Diff Gate.
//! - [`package`]: Deterministic `.fapp` ZIP packager & hardened zip-slip/zip-bomb reader,
//!   constant-time SHA-256 `integrity.sha256` verification, Ed25519 signing/verification,
//!   and static security scanning (delegating `SKILL.md` to `skills::scan_skill_content`).
//! - [`installer`]: Transactional A/B slot installer (`~/.fabushi/apps/<app_id>/`), atomic swaps,
//!   instant rollback, crash Circuit Breaker quarantine, and verified `fabushi-app://` offline assets.
//! - [`sync_store`]: Local-First WAL SQLite `storage.local` + `storage.sync` (1:1 CloudStorage quotas,
//!   monotonic revisions, tombstones, LWW delta merge, and desired-state tracking).
//! - [`wasm_runtime`]: Zero-unsafe, zero-JIT WASM binary validator & fuel/memory-budgeted sandbox.
//! - [`runtime`]: Deny-by-default `fabushi.host.v1` JSON-RPC [`HostBridgeDispatcher`], attenuated
//!   `CapabilityToken`s, `ApproveOnce` high-risk ledger, SSRF-hardened `net.fetch`, isolated Vault,
//!   and WebMCP `FabushiToolCatalog` + `DurableWorkflow` activation.
//! - [`mobile_ffi`]: Thread-safe UniFFI-ready [`FabushiMobileAppCore`] for iOS & Android hosts.

pub mod archive_automations;
pub mod archive_ingest;
mod archive_metadata;
pub mod archive_normalize;
mod archive_script_scan;
mod archive_synth;
pub mod automation_lifecycle;
pub mod automation_miniapp_ui;
pub mod automation_packager;
pub mod category;
pub mod domain_verify;
mod domain_verify_parse;
pub mod entitlement_store;
pub mod game_template;
pub mod hosted_installer;
pub mod installer;
mod installer_assets;
pub mod interactive_spec;
pub mod local_catalog;
pub mod manifest;
mod manifest_validation;
pub mod mobile_ffi;
pub mod package;
mod package_cover;
mod package_verify;
pub mod preflight;
mod preflight_scan;
pub mod repo;
mod repo_diff;
pub mod repo_git;
pub mod repo_vault;
pub mod review_policy;
pub mod reviewer;
mod reviewer_diff;
mod reviewer_keys;
mod reviewer_parse;
mod reviewer_prompt;
pub mod runtime;
mod runtime_auth_payments;
mod runtime_handlers;
mod runtime_types;
mod runtime_udp;
mod runtime_udp_pool;
mod runtime_udp_stage;
pub mod source_guard;
pub mod source_policy;
pub mod submission;
mod submission_scaffold;
mod submission_store;
pub mod sync_store;
mod sync_store_quota;
pub mod wasm_headless;
pub mod wasm_host_imports;
mod wasm_interp;
pub mod wasm_runtime;
pub mod wasmi_backend;
pub mod web_inspect;
mod web_inspect_html;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_archive_ingest;
#[cfg(test)]
mod tests_auth_payments;
#[cfg(test)]
mod tests_automation_miniapp;
#[cfg(test)]
mod tests_automation_plugins;
#[cfg(test)]
mod tests_ecosystem;
#[cfg(test)]
mod tests_perf;
#[cfg(test)]
mod tests_repo;
#[cfg(test)]
mod tests_reviewer;
#[cfg(test)]
mod tests_security;
#[cfg(test)]
mod tests_udp_perf;
#[cfg(test)]
mod tests_wasm_headless;

pub use archive_automations::{
    AUTOMATIONS_MANIFEST_PATH, FABUSHI_AUTOMATIONS_SCHEMA_V1, PluginAutomationAsset,
    PluginAutomationRuntime, PluginAutomationSpec, PluginScriptAsset, PluginScriptSafetyIssue,
    check_platform_compatibility_for_automations, discover_plugin_automations,
    discover_plugin_scripts, infer_script_interpreter, is_bundled_script_path,
    manifest_claims_mobile_platforms, package_requires_desktop_execution, parse_pep723_metadata,
    scan_automation_spec_safety, scan_script_content_safety,
};
pub use archive_ingest::{
    ExtractedPluginArchive, FABUSHI_LEGACY_FAPP_MIME_TYPE, FABUSHI_PLUGIN_ARCHIVE_EXTENSIONS,
    PluginArchiveFormat, PluginHookSpec, PluginMcpServerSpec, PluginPackageKind, PluginSkillAsset,
    detect_archive_format, extract_standard_archive, is_supported_plugin_archive_filename,
};
pub use archive_normalize::{
    NormalizedPluginPackage, PluginArchivePreviewReport, PluginSkillSummary,
    ingest_and_normalize_plugin_archive, normalize_plugin_archive_for_local_install,
    normalize_plugin_archive_for_store_publish,
};
pub use automation_lifecycle::{
    HostBridgeWorkflowWasmBackend, PluginAutomationSyncOptions, PluginAutomationSyncReport,
    build_durable_workflow_for_plugin_automation, install_standard_archive_and_sync_automations,
    load_verified_installed_plugin_automations, plugin_scoped_workflow_id,
    remove_plugin_automations, set_plugin_automations_enabled, sync_installed_plugin_automations,
};
pub use automation_miniapp_ui::synthesize_automation_miniapp_html;
pub use automation_packager::{
    AutomationPluginPackageRequest, PackageWorkflowPluginOptions, PackagedAutomationPlugin,
    package_automation_plugin, package_workflow_record_as_plugin,
    package_workflow_record_as_plugin_with_options,
};
pub use category::{
    CANONICAL_MINIAPP_CATEGORIES, DEFAULT_MINIAPP_CATEGORY, is_game_miniapp_category,
    miniapp_category_display_label, miniapp_category_matches_filter, normalize_miniapp_category,
};
pub use domain_verify::{
    DOMAIN_VERIFY_CHALLENGE_TTL_MS, DOMAIN_VERIFY_DNS_SUBDOMAIN_PREFIX, DOMAIN_VERIFY_HMAC_DOMAIN,
    DOMAIN_VERIFY_HMAC_KEY_ENV, DOMAIN_VERIFY_HTML_META_NAME, DOMAIN_VERIFY_KEY_REL_PATH,
    DOMAIN_VERIFY_MAX_DOH_JSON_BYTES, DOMAIN_VERIFY_MAX_HTML_META_BYTES,
    DOMAIN_VERIFY_MAX_HTML_SAME_HOST_REDIRECTS, DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES,
    DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES, DOMAIN_VERIFY_PROBE_TIMEOUT_SECS,
    DOMAIN_VERIFY_REVERIFY_INTERVAL_MS, DOMAIN_VERIFY_TOKEN_PREFIX,
    DOMAIN_VERIFY_WELL_KNOWN_JSON_PATH, DOMAIN_VERIFY_WELL_KNOWN_TXT_PATH,
    DomainChallengeMaterial, DomainProofInstructions, DomainVerificationHmacKey,
    DomainVerificationMethod, DomainVerificationProof, DomainVerifyError, WellKnownJsonMatch,
    build_proof_instructions, canonicalize_verifiable_domain, issue_domain_challenge,
    match_dns_txt_records, match_html_meta_head, match_well_known_json, match_well_known_txt,
    normalize_dns_txt_value, parse_doh_txt_answer_json, verify_challenge_token_binding,
    verify_domain_ownership_live, verify_domain_ownership_with_dns_lookup,
};
pub use entitlement_store::{
    EntitlementError, FabushiEntitlementStore, StoredEntitlementLease,
};
pub use game_template::{render_game_starter_html, render_game_starter_ui_schema};
pub use hosted_installer::{
    FabushiHostedAppInstaller, HostedInstalledAppRecord, HostedInstallerError,
};
pub use installer::{
    ActiveSlotPointer, AppSlot, CIRCUIT_BREAKER_THRESHOLD, CIRCUIT_BREAKER_WINDOW_MS,
    CrashDecision, FabushiAppInstaller, InstallOptions, InstallOutcome, InstalledAppRecord,
    InstalledAppStatus, InstallerError, PackageInspectionReport, VerifiedAsset, build_strict_csp,
    build_strict_csp_with_extra_connect_origins, infer_mime_type, normalize_csp_connect_origin,
    verified_asset_arc_to_bytes,
};
pub use interactive_spec::{
    BuiltInteractiveFapp, CANONICAL_THREE_VENDOR_PREFIX, CameraTourMode, CameraTourSpec,
    InteractiveAssetKind, InteractivePackageInput, InteractivePluginSpec, InteractiveRenderEngine,
    InteractiveSigningConfig, build_interactive_fapp_package, detect_interactive_spec_from_html,
    manifest_has_ui, manifest_is_swipe_feed_eligible, normalize_threejs_vendor_urls_for_fapp,
    validate_interactive_spec,
};
pub use local_catalog::{
    extract_single_zip_entry_bounded, extract_single_zip_entry_from_file_bounded,
};
pub use manifest::{
    AiToolContribution, AiToolExecutionMode, AppAuthorSpec, AppCapabilitiesSpec, AppCompatSpec,
    AppContributions, AppDistributionKind, AppEntrypointsSpec, AppForkSourceSpec,
    AppLocalizedStrings, AppMonetizationSpec, AppNetworkPolicy, AppPlatform, AppPricingModel,
    AppReviewBadgeSpec, AppSourcePolicySpec, AppSourceTrack, AppSourceVisibility,
    AppStoreListingSpec, AppTrustTier, CANONICAL_APP_CAPABILITIES, ContextInspectorContribution,
    EffectiveAppSourcePolicy, FABUSHI_APP_SCHEMA_V1, FABUSHI_APP_URI_SCHEME, FABUSHI_FAPP_MIME_TYPE,
    FABUSHI_HOST_API_VERSION, FABUSHI_HOST_PROTOCOL_V1, FabushiAppManifestV1,
    FappSignatureEnvelope, FloatingPipContribution, HIGH_RISK_CAPABILITIES, HookContribution,
    HostedWebAppSpec, HostedWebBridgeMode, HostedWebEmbeddability, HostedWebOwnershipMode,
    ManifestError, MessageCardContribution, NavRailContribution, NegotiatedCapabilities,
    PermissionDiffReport, SemVer, SkillContribution, SlashCommandContribution, TrustTierChange,
    WorkflowContribution, check_host_api_compatibility, compute_permission_diff,
    default_host_capabilities, is_permissive_spdx_license, is_proprietary_license,
    is_valid_app_id, is_valid_app_slug, negotiate_capabilities,
    requires_entitlement_for_download, requires_entitlement_for_launch,
    resolve_effective_source_policy, validate_manifest, validate_network_host,
    validate_safe_archive_rel_path, validate_source_policy_and_monetization,
};
pub use source_guard::{
    AppSourceAccessDenial, InstalledAppSourceGuard, SOURCE_PROTECTED_ERROR_CODE,
};
pub use mobile_ffi::{FabushiMobileAppCore, MobileAssetPayload, MobileCoreError};
pub use package::{
    FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, MAX_FAPP_COMPRESSION_RATIO, MAX_FAPP_FILES,
    MAX_FAPP_SINGLE_FILE_BYTES, MAX_FAPP_UNCOMPRESSED_BYTES, MAX_FAST_COVER_BYTES,
    MAX_FAST_COVER_META_BYTES, PackageError, PackageSecurityFinding, PackageSecurityReport,
    PreHashedFappBytes, SIGNATURE_PATH, VerifiedFappPackage, build_integrity_manifest,
    extract_fapp_cover_fast, extract_verified_fapp_cover_fast, generate_ed25519_keypair,
    inspect_and_verify_fapp, inspect_and_verify_fapp_prehashed, is_excluded_package_entry,
    is_host_allowed_by_policy, sha256_hex, sign_integrity_bytes, signing_key_from_hex,
    unpack_trusted_cached_fapp, unpack_trusted_cached_fapp_preverified, verify_bytes_sha256_ct,
    verifying_key_from_hex,
};
pub use preflight::{
    MAX_FAPP_REVIEW_EXCERPT_BYTES, MAX_HOSTED_REVIEW_EXCERPT_BYTES, PreflightAnalysis,
    PreflightError, PreflightFinding, PreflightFindingSeverity, PreflightReport,
    ReviewSourceExcerpt, compute_hosted_url_content_sha256, compute_preflight_report_hash,
    run_preflight_fapp, run_preflight_hosted_url,
};
pub use repo::{
    MiniAppFileChangeKind, MiniAppFileDiff, MiniAppFileEntry, MiniAppRevisionTree,
    MiniAppUpgradeDiffReport, RepoError, SemVerBumpKind, bump_semver, compute_tree_diff,
    draft_release_notes, is_likely_binary,
};
pub use repo_git::{
    GitCheckpointEntry, MINIAPP_DEFAULT_GITIGNORE, configure_and_push_github_remote,
    create_git_checkpoint, generate_github_publish_workflow, init_miniapp_git_repo,
    list_git_checkpoints, revert_git_to_checkpoint, tag_git_release, unpack_tree_to_workspace,
    validate_github_https_repo_url,
};
pub use repo_vault::{
    DEVELOPER_KEY_VAULT_SCHEMA_VERSION, DeveloperSigningKeyVaultRecord,
    USER_VAULT_DEVELOPER_KEY_CATEGORY, USER_VAULT_DEVELOPER_KEY_NAME,
    export_developer_key_for_vault, import_developer_key_from_vault,
    validate_developer_key_vault_record,
};
pub use review_policy::{
    APP_STATUS_CHANGES_REQUESTED, APP_STATUS_DRAFT, APP_STATUS_PENDING_ADMIN_REVIEW,
    APP_STATUS_PENDING_DOMAIN_VERIFICATION, APP_STATUS_PUBLISHED, APP_STATUS_QUARANTINED,
    APP_STATUS_REJECTED, APP_STATUS_REVOKED, APP_STATUS_SUSPENDED, APP_STATUS_UNPUBLISHED,
    ModeratorDecisionAction, ReviewReasonCode, SubmissionGateError, SubmissionGateInput,
    SubmissionGateOutcome, can_transition_app_status, evaluate_submission_gate,
    format_publisher_label, is_valid_canonical_app_status, sanitize_publisher_username,
};
pub use reviewer::{
    AppReviewAiCompletion, AppReviewAiDriver, DeveloperSigningKey, DeveloperSigningKeyStore,
    LocalAiReviewAttestation, OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS,
    OFFICIAL_REVIEW_MIN_CONTENT_SCORE, OFFICIAL_REVIEW_MIN_OVERALL_SCORE,
    OFFICIAL_REVIEW_MIN_PRIVACY_SCORE, OFFICIAL_REVIEW_MIN_SECURITY_SCORE,
    OFFICIAL_REVIEW_RUBRIC_VERSION, OFFICIAL_REVIEW_SYSTEM_PROMPT, ReviewDecision,
    ReviewDimensionScores, ReviewIssue, ReviewProgressEvent, ReviewTokenUsage, ReviewVerdict,
    ReviewerError, build_diff_aware_review_user_prompt, build_fenced_review_prompt,
    canonical_attestation_signing_payload, format_review_error_message_friendly,
    format_reviewer_error_friendly, key_id_for_verifying_key, official_rubric_prompt_sha256,
    parse_and_enforce_verdict, run_official_ai_review_with_diff, run_official_local_ai_review,
    run_official_local_ai_review_with_progress, sign_review_attestation, verify_review_attestation,
};
pub use runtime::{
    AppActivationSummary, CANONICAL_AUTH_SCOPES, HIGH_RISK_AUTH_SCOPES, HostAuthPaymentDelegate,
    HostBridgeDispatcher, HostBridgeError, HostBridgeRequest, HostBridgeResponse,
    HostCapabilitiesSnapshot, HostDelegateError, HostShellAction, RPC_ERR_APP_QUARANTINED,
    RPC_ERR_APPROVAL_REQUIRED, RPC_ERR_AUTH_CANCELLED, RPC_ERR_CAPABILITY_UNSUPPORTED,
    RPC_ERR_COMPLIANCE_BLOCKED, RPC_ERR_INTEGRITY_FAILED, RPC_ERR_INTERNAL_ERROR,
    RPC_ERR_INVALID_PARAMS, RPC_ERR_INVALID_REQUEST, RPC_ERR_METHOD_NOT_FOUND,
    RPC_ERR_NETWORK_BLOCKED, RPC_ERR_OFFLINE_UNAVAILABLE, RPC_ERR_PAYMENT_CANCELLED,
    RPC_ERR_PAYMENT_FAILED, RPC_ERR_PERMISSION_DENIED, RPC_ERR_QUOTA_EXCEEDED,
    RPC_ERR_SCOPE_DENIED, RPC_ERR_TIMEOUT, canonical_payment_approval_params,
    canonical_scope_approval_params, parse_fabushi_app_uri,
};
pub use runtime_udp_stage::StagedUdpPayloadInfo;
pub use submission::{
    ApprovedSubmissionPayload, MiniAppScaffoldRequest, MiniAppTemplateKind,
    REVIEW_CONSENT_TOOL_NAME, ReviewConsentChallenge, ScaffoldedMiniAppProject, SubmissionDraft,
    SubmissionDraftStore, SubmissionError, SubmissionService, SubmissionStatus,
    WebsiteDraftOverrides, default_miniapp_studio_root, pack_miniapp_project_for_preview,
    pack_miniapp_project_for_store, scaffold_miniapp_project,
};
pub use sync_store::{
    AppStorageStore, AppSyncDeltaBatch, AppSyncEntry, InstalledAppDesiredState,
    LOCAL_STORAGE_MAX_KEY_BYTES, LOCAL_STORAGE_MAX_KEYS, LOCAL_STORAGE_MAX_TOTAL_BYTES,
    LOCAL_STORAGE_MAX_VALUE_BYTES, SYNC_STORAGE_MAX_KEY_BYTES, SYNC_STORAGE_MAX_KEYS,
    SYNC_STORAGE_MAX_TOTAL_BYTES, SYNC_STORAGE_MAX_VALUE_BYTES, StorageNamespace, SyncMergeReport,
    SyncStoreError,
};
pub use wasm_headless::{
    HeadlessWasmEmittedEvent, HeadlessWasmExecutionResult, HeadlessWasmFallbackReason,
    HeadlessWasmOp, HeadlessWasmOutcome, HeadlessWasmToolRequest,
};
pub use wasm_host_imports::{
    ALLOWED_HEADLESS_HOST_IMPORTS, HOST_CALL_BASE_FUEL, HOST_ERR_BUFFER_TOO_SMALL,
    HOST_ERR_INVALID_ARGS, HOST_ERR_IO_OR_INTERNAL, HOST_ERR_LIMIT_EXCEEDED, HOST_ERR_NOT_FOUND,
    HOST_ERR_PERMISSION_DENIED, HOST_ERR_QUOTA_EXCEEDED, HOST_OK, HeadlessImportRejection,
    HostFileHandleTable, MAX_HOST_EMITTED_EVENTS, MAX_HOST_EVENT_KIND_BYTES,
    MAX_HOST_EVENT_PAYLOAD_BYTES, MAX_HOST_FILE_READ_CHUNK_BYTES, MAX_HOST_FILE_TOTAL_READ_BYTES,
    WasmHostState, link_fabushi_host_imports, verify_headless_imports,
};
pub use wasm_runtime::{
    ALLOWED_WASM_IMPORT_MODULES, DEFAULT_HEADLESS_WASM_FUEL, DEFAULT_HEADLESS_WASM_MAX_CALL_DEPTH,
    DEFAULT_HEADLESS_WASM_MAX_MEMORY_PAGES, DEFAULT_WASM_DEFAULT_FUEL, DEFAULT_WASM_MAX_CALL_DEPTH,
    DEFAULT_WASM_MAX_EXPORTS, DEFAULT_WASM_MAX_FUNCTIONS, DEFAULT_WASM_MAX_MEMORY_PAGES,
    DEFAULT_WASM_MAX_MODULE_BYTES, DEFAULT_WASMI_MODULE_CACHE_CAP, DeterministicWasmInterpreter,
    MAX_WASM_RESULT_BYTES, ValidatedWasmModule, WasmError, WasmExecutionResult, WasmExport,
    WasmFuncType, WasmImport, WasmLogicRuntime, WasmSandboxBackend, WasmSandboxLimits, WasmVal,
    WasmValType, WasmiModuleCache, WasmiSandboxBackend, validate_wasm_module,
};
pub use web_inspect::{
    NormalizedWebsiteUrl, ParsedHtmlMetadata, WEB_INSPECT_MAX_HTML_BYTES,
    WEB_INSPECT_MAX_MANIFEST_BYTES, WEB_INSPECT_MAX_REDIRECTS, WEB_INSPECT_MAX_TEXT_EXCERPT_BYTES,
    WEB_INSPECT_TIMEOUT_SECS, WebInspectError, WebsiteInspectionReport, WebsiteRenderArchitecture,
    WebsiteRenderSignals, analyze_website_render_signals, build_hosted_web_manifest_from_metadata,
    contains_bidi_or_invisible_control, derive_third_party_app_id, inspect_website_url,
    is_apex_www_counterpart, normalize_public_https_url, parse_html_metadata,
};
