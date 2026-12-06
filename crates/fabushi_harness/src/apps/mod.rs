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

pub mod installer;
mod installer_assets;
pub mod manifest;
mod manifest_validation;
pub mod mobile_ffi;
pub mod package;
mod package_verify;
pub mod runtime;
mod runtime_handlers;
mod runtime_types;
pub mod sync_store;
mod wasm_interp;
pub mod wasm_runtime;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_security;

pub use installer::{
    ActiveSlotPointer, AppSlot, CIRCUIT_BREAKER_THRESHOLD, CIRCUIT_BREAKER_WINDOW_MS,
    CrashDecision, FabushiAppInstaller, InstallOptions, InstallOutcome, InstalledAppRecord,
    InstalledAppStatus, InstallerError, PackageInspectionReport, VerifiedAsset, build_strict_csp,
    infer_mime_type,
};
pub use manifest::{
    AiToolContribution, AppAuthorSpec, AppCapabilitiesSpec, AppCompatSpec, AppContributions,
    AppEntrypointsSpec, AppLocalizedStrings, AppNetworkPolicy, AppPlatform, AppTrustTier,
    CANONICAL_APP_CAPABILITIES, ContextInspectorContribution, FABUSHI_APP_SCHEMA_V1,
    FABUSHI_APP_URI_SCHEME, FABUSHI_FAPP_MIME_TYPE, FABUSHI_HOST_API_VERSION,
    FABUSHI_HOST_PROTOCOL_V1, FabushiAppManifestV1, FappSignatureEnvelope, FloatingPipContribution,
    HIGH_RISK_CAPABILITIES, HookContribution, ManifestError, MessageCardContribution,
    NavRailContribution, NegotiatedCapabilities, PermissionDiffReport, SemVer, SkillContribution,
    SlashCommandContribution, TrustTierChange, WorkflowContribution, check_host_api_compatibility,
    compute_permission_diff, default_host_capabilities, is_valid_app_id, is_valid_app_slug,
    negotiate_capabilities, validate_manifest, validate_network_host,
    validate_safe_archive_rel_path,
};
pub use mobile_ffi::{FabushiMobileAppCore, MobileAssetPayload, MobileCoreError};
pub use package::{
    FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, MAX_FAPP_COMPRESSION_RATIO, MAX_FAPP_FILES,
    MAX_FAPP_SINGLE_FILE_BYTES, MAX_FAPP_UNCOMPRESSED_BYTES, PackageError, PackageSecurityFinding,
    PackageSecurityReport, SIGNATURE_PATH, VerifiedFappPackage, build_integrity_manifest,
    generate_ed25519_keypair, inspect_and_verify_fapp, is_host_allowed_by_policy, sha256_hex,
    sign_integrity_bytes, signing_key_from_hex, verify_bytes_sha256_ct, verifying_key_from_hex,
};
pub use runtime::{
    AppActivationSummary, HostBridgeDispatcher, HostBridgeError, HostBridgeRequest,
    HostBridgeResponse, HostCapabilitiesSnapshot, HostShellAction, RPC_ERR_APP_QUARANTINED,
    RPC_ERR_APPROVAL_REQUIRED, RPC_ERR_CAPABILITY_UNSUPPORTED, RPC_ERR_INTEGRITY_FAILED,
    RPC_ERR_INTERNAL_ERROR, RPC_ERR_INVALID_PARAMS, RPC_ERR_INVALID_REQUEST,
    RPC_ERR_METHOD_NOT_FOUND, RPC_ERR_NETWORK_BLOCKED, RPC_ERR_OFFLINE_UNAVAILABLE,
    RPC_ERR_PERMISSION_DENIED, RPC_ERR_QUOTA_EXCEEDED, RPC_ERR_TIMEOUT, parse_fabushi_app_uri,
};
pub use sync_store::{
    AppStorageStore, AppSyncDeltaBatch, AppSyncEntry, InstalledAppDesiredState,
    LOCAL_STORAGE_MAX_KEY_BYTES, LOCAL_STORAGE_MAX_KEYS, LOCAL_STORAGE_MAX_TOTAL_BYTES,
    LOCAL_STORAGE_MAX_VALUE_BYTES, SYNC_STORAGE_MAX_KEY_BYTES, SYNC_STORAGE_MAX_KEYS,
    SYNC_STORAGE_MAX_TOTAL_BYTES, SYNC_STORAGE_MAX_VALUE_BYTES, StorageNamespace, SyncMergeReport,
    SyncStoreError,
};
pub use wasm_runtime::{
    ALLOWED_WASM_IMPORT_MODULES, DEFAULT_WASM_DEFAULT_FUEL, DEFAULT_WASM_MAX_CALL_DEPTH,
    DEFAULT_WASM_MAX_EXPORTS, DEFAULT_WASM_MAX_FUNCTIONS, DEFAULT_WASM_MAX_MEMORY_PAGES,
    DEFAULT_WASM_MAX_MODULE_BYTES, DeterministicWasmInterpreter, ValidatedWasmModule, WasmError,
    WasmExecutionResult, WasmExport, WasmFuncType, WasmImport, WasmLogicRuntime,
    WasmSandboxBackend, WasmSandboxLimits, WasmVal, WasmValType, validate_wasm_module,
};
