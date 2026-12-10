//! Native Mobile (SwiftUI iOS + Kotlin/Compose Android) UniFFI-ready boundary (`FabushiMobileAppCore`).
//!
//! Exposes a thread-safe, zero-JIT, JSON/bytes FFI surface aligned 1:1 with
//! `sdk/mobile/uniffi/fabushi_app_core.udl` for:
//! - Inspecting, verifying, installing (with Permission Diff Gate), rolling back, and uninstalling `.fapp` packages.
//! - Serving constant-time SHA-256 verified offline `fabushi-app://` assets (`MobileAssetPayload`)
//!   for `WKURLSchemeHandler` (iOS) and `WebViewAssetLoader` (Android).
//! - Dispatching `fabushi.host.v1` JSON-RPC bridge requests synchronously across FFI threads.
//! - Projecting verified L1 `ui/schema.json` declarative UI trees for native SwiftUI / Compose rendering.
//! - Exporting and LWW-merging `storage.sync` deltas and reporting runtime crashes to the Circuit Breaker.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::RwLock;
use serde_json::{Value, json};
use thiserror::Error;

use super::installer::{FabushiAppInstaller, InstallOptions, InstallerError};
use super::manifest::{AppPlatform, FABUSHI_HOST_API_VERSION};
use super::package::{FappVerificationPolicy, verifying_key_from_hex};
use super::runtime::{HostBridgeDispatcher, HostBridgeRequest};
use super::sync_store::{AppStorageStore, AppSyncDeltaBatch};

#[path = "mobile_ffi_authoring.rs"]
mod authoring;

/// Errors exposed cleanly across the UniFFI boundary to Swift / Kotlin hosts.
#[derive(Debug, Error)]
pub enum MobileCoreError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("permission diff approval required: {diff_json}")]
    PermissionDiffRequired { diff_json: String },
    #[error("app not found: {0}")]
    AppNotFound(String),
    #[error("app quarantined: {0}")]
    AppQuarantined(String),
    #[error("integrity verification failed: {0}")]
    IntegrityFailed(String),
    #[error("storage error: {0}")]
    StorageError(String),
    #[error("runtime error: {0}")]
    RuntimeError(String),
}

impl From<InstallerError> for MobileCoreError {
    fn from(err: InstallerError) -> Self {
        match err {
            InstallerError::PermissionDiffApprovalRequired { diff } => {
                let diff_json = serde_json::to_string(&diff).unwrap_or_else(|_| "{}".to_string());
                Self::PermissionDiffRequired { diff_json }
            }
            InstallerError::AppNotFound { app_id } => Self::AppNotFound(app_id),
            InstallerError::AppQuarantined { app_id, reason, .. } => {
                Self::AppQuarantined(format!("{app_id}: {reason}"))
            }
            InstallerError::AssetIntegrityFailed {
                app_id,
                rel_path,
                reason,
            } => Self::IntegrityFailed(format!("{app_id}/{rel_path}: {reason}")),
            InstallerError::Package(p) => Self::IntegrityFailed(p.to_string()),
            other => Self::RuntimeError(other.to_string()),
        }
    }
}

/// Verified offline asset payload returned to iOS `WKURLSchemeHandler` and Android `WebViewAssetLoader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileAssetPayload {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub csp_header: String,
    pub sha256: String,
}

/// Thread-safe UniFFI-ready mobile `.fapp` kernel facade.
pub struct FabushiMobileAppCore {
    platform: AppPlatform,
    installer: Arc<FabushiAppInstaller>,
    storage: Arc<AppStorageStore>,
    bridge: Arc<HostBridgeDispatcher>,
    preview_installer: Arc<FabushiAppInstaller>,
    preview_storage: Arc<AppStorageStore>,
    preview_bridge: Arc<HostBridgeDispatcher>,
    policy: RwLock<FappVerificationPolicy>,
}

impl FabushiMobileAppCore {
    /// Initializes the mobile `.fapp` kernel rooted inside the app sandbox container `data_dir`.
    ///
    /// `platform` must be one of `"ios"`, `"android"`, `"desktop"`, `"web"`, `"extension"`.
    pub fn new(data_dir: String, platform: String) -> Result<Self, MobileCoreError> {
        let parsed_platform = AppPlatform::parse(&platform).ok_or_else(|| {
            MobileCoreError::InvalidArgument(format!("unsupported platform `{platform}`"))
        })?;
        if data_dir.trim().is_empty() {
            return Err(MobileCoreError::InvalidArgument(
                "data_dir cannot be empty".to_string(),
            ));
        }
        let root = PathBuf::from(&data_dir);
        let installer = Arc::new(FabushiAppInstaller::open(root.join("apps"))?);
        let storage = Arc::new(
            AppStorageStore::open(
                root.join("app_storage.db"),
                format!("mobile-{}", parsed_platform.as_str()),
            )
            .map_err(|e| MobileCoreError::StorageError(e.to_string()))?,
        );
        let bridge = Arc::new(HostBridgeDispatcher::new(
            Arc::clone(&installer),
            Arc::clone(&storage),
            parsed_platform,
        ));
        let preview_installer = Arc::new(FabushiAppInstaller::open(root.join("preview_apps"))?);
        let preview_storage = Arc::new(
            AppStorageStore::open(
                root.join("preview_storage.db"),
                format!("mobile-preview-{}", parsed_platform.as_str()),
            )
            .map_err(|e| MobileCoreError::StorageError(e.to_string()))?,
        );
        let preview_bridge = Arc::new(HostBridgeDispatcher::new(
            Arc::clone(&preview_installer),
            Arc::clone(&preview_storage),
            parsed_platform,
        ));
        Ok(Self {
            platform: parsed_platform,
            installer,
            storage,
            bridge,
            preview_installer,
            preview_storage,
            preview_bridge,
            policy: RwLock::new(FappVerificationPolicy::default()),
        })
    }

    fn resolve_namespace<'a>(&self, app_id: &'a str) -> (bool, &'a str) {
        if let Some(raw_id) = app_id.strip_prefix(authoring::PREVIEW_APP_ID_PREFIX) {
            if self.preview_installer.get_installed(raw_id).is_some()
                || self.installer.get_installed(app_id).is_none()
            {
                return (true, raw_id);
            }
        }
        (false, app_id)
    }

    fn installer_for(&self, is_preview: bool) -> &Arc<FabushiAppInstaller> {
        if is_preview { &self.preview_installer } else { &self.installer }
    }

    fn storage_for(&self, is_preview: bool) -> &Arc<AppStorageStore> {
        if is_preview { &self.preview_storage } else { &self.storage }
    }

    fn bridge_for(&self, is_preview: bool) -> &Arc<HostBridgeDispatcher> {
        if is_preview { &self.preview_bridge } else { &self.bridge }
    }

    /// Pins a trusted Ed25519 publisher public key (64-char hex) for signature verification.
    pub fn add_trusted_public_key(
        &self,
        key_id: String,
        public_key_hex: String,
    ) -> Result<(), MobileCoreError> {
        let vk = verifying_key_from_hex(&public_key_hex)
            .map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;
        self.policy.write().trusted_public_keys.insert(key_id, vk);
        Ok(())
    }

    /// Configures whether unsigned `localDev` packages are accepted (default `false` — fail-closed).
    pub fn set_allow_local_dev(&self, allow: bool) {
        self.policy.write().allow_unsigned_local_dev = allow;
    }

    /// Toggles host offline mode reflected in `host.getCapabilities` and `net.fetch`.
    pub fn set_offline_mode(&self, offline: bool) {
        self.bridge.set_offline_mode(offline);
        self.preview_bridge.set_offline_mode(offline);
    }

    /// Verifies a `.fapp` archive in memory and returns JSON [`PackageInspectionReport`].
    pub fn inspect_package(&self, fapp_bytes: Vec<u8>) -> Result<String, MobileCoreError> {
        let policy = self.policy.read().clone();
        let report = self.installer.inspect_package(&fapp_bytes, &policy)?;
        serde_json::to_string(&report).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Transactionally installs or upgrades a `.fapp` archive into the inactive A/B slot.
    ///
    /// Fails with [`MobileCoreError::PermissionDiffRequired`] when an upgrade adds capabilities,
    /// network hosts, or downgrades trust tier and `approved_diff` is `false`.
    pub fn install_package(
        &self,
        fapp_bytes: Vec<u8>,
        approved_diff: bool,
    ) -> Result<String, MobileCoreError> {
        let policy = self.policy.read().clone();
        let options = InstallOptions {
            approved_permission_diff: approved_diff,
            granted_capabilities: None,
            platform: self.platform,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail: false,
        };
        let outcome = self.installer.install_from_bytes(&fapp_bytes, &policy, &options)?;
        serde_json::to_string(&outcome).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Atomically rolls back `app_id` to its previous verified A/B slot and returns JSON record.
    pub fn rollback_app(&self, app_id: String) -> Result<String, MobileCoreError> {
        let record = self.installer.rollback(&app_id)?;
        serde_json::to_string(&record).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Uninstalls `app_id`, removing A/B slots and optionally purging its SQLite storage & `data/`.
    pub fn uninstall_app(&self, app_id: String, purge_data: bool) -> Result<bool, MobileCoreError> {
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        if purge_data {
            self.storage_for(is_preview)
                .purge_app_data(resolved_id)
                .map_err(|e| MobileCoreError::StorageError(e.to_string()))?;
        }
        Ok(self.installer_for(is_preview).uninstall(resolved_id, purge_data)?)
    }

    /// Lists all installed `.fapp` records as a JSON array.
    pub fn list_installed_apps(&self) -> Result<String, MobileCoreError> {
        let apps = self.installer.list_installed();
        serde_json::to_string(&apps).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Resolves and SHA-256 verifies an offline asset for `WKURLSchemeHandler` / `WebViewAssetLoader`.
    pub fn resolve_asset(
        &self,
        app_id: String,
        rel_path: String,
    ) -> Result<MobileAssetPayload, MobileCoreError> {
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let verified = self
            .installer_for(is_preview)
            .resolve_verified_asset(resolved_id, &rel_path)?;
        Ok(MobileAssetPayload {
            bytes: verified.bytes,
            mime_type: verified.mime_type,
            csp_header: verified.csp_header,
            sha256: verified.sha256,
        })
    }

    /// Dispatches a `fabushi.host.v1` JSON-RPC request from WebView JS and returns JSON response.
    pub fn dispatch_bridge_rpc(
        &self,
        app_id: String,
        request_json: String,
    ) -> Result<String, MobileCoreError> {
        let mut req: HostBridgeRequest = serde_json::from_str(&request_json)
            .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid RPC JSON: {e}")))?;
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        // Bind `app_id` authoritatively from the native host container (never trust WebView spoof).
        req.app_id = resolved_id.to_string();

        let bridge = Arc::clone(self.bridge_for(is_preview));
        let resp = block_on_ffi(async move { bridge.dispatch(&req).await })?;
        serde_json::to_string(&resp).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Grants a single-use value-bound approval for `payments.requestPayment` or
    /// `payments.requestSubscription` right when the user confirms the native mobile payment sheet.
    ///
    /// Returns the canonical SHA-256 approval hash bound strictly to `(pay_token, preferred_rail)`.
    pub fn approve_once_payment(
        &self,
        app_id: String,
        method: String,
        pay_token: String,
        preferred_rail: Option<String>,
    ) -> Result<String, MobileCoreError> {
        let trimmed_id = app_id.trim();
        let (is_preview, resolved_id) = self.resolve_namespace(trimmed_id);
        if !super::manifest::is_valid_app_id(resolved_id) {
            return Err(MobileCoreError::InvalidArgument(format!(
                "invalid app_id `{trimmed_id}`"
            )));
        }
        let method = method.trim();
        if !matches!(
            method,
            "payments.requestPayment" | "payments.requestSubscription"
        ) {
            return Err(MobileCoreError::InvalidArgument(format!(
                "method `{method}` must be `payments.requestPayment` or `payments.requestSubscription`"
            )));
        }
        let pay_token = pay_token.trim();
        if pay_token.is_empty()
            || pay_token.len() > 4096
            || pay_token.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(MobileCoreError::InvalidArgument(
                "pay_token must be a non-empty token without whitespace or control characters"
                    .to_string(),
            ));
        }
        let rail_clean = match preferred_rail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(rail) => {
                if rail.len() > 32
                    || !rail
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(MobileCoreError::InvalidArgument(format!(
                        "invalid preferred_rail `{rail}`"
                    )));
                }
                Some(rail.to_ascii_lowercase())
            }
            None => None,
        };
        Ok(self.bridge_for(is_preview).approve_once_payment(
            resolved_id,
            method,
            pay_token,
            rail_clean.as_deref(),
        ))
    }

    /// Grants a single-use value-bound approval for a high-risk `fabushi.host.v1` JSON-RPC call
    /// (such as `auth.requestScope`, `chat.sendData`, `ui.openExternal`, or `workflow.trigger`).
    ///
    /// Returns the canonical SHA-256 approval hash for the sanitized/canonicalized parameters.
    pub fn approve_once_rpc(
        &self,
        app_id: String,
        method: String,
        params_json: String,
    ) -> Result<String, MobileCoreError> {
        let trimmed_id = app_id.trim();
        let (is_preview, resolved_id) = self.resolve_namespace(trimmed_id);
        if !super::manifest::is_valid_app_id(resolved_id) {
            return Err(MobileCoreError::InvalidArgument(format!(
                "invalid app_id `{trimmed_id}`"
            )));
        }
        let method = method.trim();
        if method.is_empty()
            || method.len() > 128
            || method.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(MobileCoreError::InvalidArgument(format!(
                "invalid RPC method `{method}`"
            )));
        }
        let params: Value = serde_json::from_str(&params_json)
            .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid params JSON: {e}")))?;
        Ok(self.bridge_for(is_preview).approve_once_rpc(resolved_id, method, &params))
    }

    #[cfg(test)]
    pub(super) fn bridge_for_test(&self) -> &Arc<HostBridgeDispatcher> {
        &self.bridge
    }

    /// Loads and returns the verified L1 `MiniAppUiSchema` JSON (`ui/schema.json`) for native SwiftUI/Compose.
    pub fn get_declarative_ui(&self, app_id: String) -> Result<String, MobileCoreError> {
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let installer = self.installer_for(is_preview);
        let rec = installer
            .get_installed(resolved_id)
            .ok_or_else(|| MobileCoreError::AppNotFound(app_id.clone()))?;
        let schema_path = rec.manifest.entry.ui_schema.as_deref().unwrap_or("ui/schema.json");
        let asset = installer.resolve_verified_asset(resolved_id, schema_path)?;
        let val: Value = serde_json::from_slice(&asset.bytes)
            .map_err(|e| MobileCoreError::IntegrityFailed(format!("invalid ui/schema.json: {e}")))?;
        let exposed_app_id = if is_preview { &app_id } else { &rec.app_id };
        serde_json::to_string(&json!({
            "appId": exposed_app_id,
            "version": rec.version,
            "sha256": asset.sha256,
            "schema": val,
        }))
        .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Exports incremental `storage.sync` LWW deltas for `app_id` since `since_rev` as JSON.
    pub fn export_sync_deltas(
        &self,
        app_id: String,
        since_rev: u64,
    ) -> Result<String, MobileCoreError> {
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let batch = self
            .storage_for(is_preview)
            .export_sync_deltas(resolved_id, since_rev)
            .map_err(|e| MobileCoreError::StorageError(e.to_string()))?;
        serde_json::to_string(&batch).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// LWW-merges an incoming `AppSyncDeltaBatch` JSON from the server/other devices and returns report JSON.
    pub fn merge_sync_deltas(
        &self,
        app_id: String,
        batch_json: String,
    ) -> Result<String, MobileCoreError> {
        let batch: AppSyncDeltaBatch = serde_json::from_str(&batch_json)
            .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid sync batch JSON: {e}")))?;
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let report = self
            .storage_for(is_preview)
            .merge_sync_deltas(resolved_id, &batch)
            .map_err(|e| MobileCoreError::StorageError(e.to_string()))?;
        serde_json::to_string(&report).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Records a runtime crash for `app_id` against the Circuit Breaker and returns [`CrashDecision`] JSON.
    pub fn record_app_crash(
        &self,
        app_id: String,
        reason: String,
    ) -> Result<String, MobileCoreError> {
        let now_ms = Utc::now().timestamp_millis();
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let decision = self
            .installer_for(is_preview)
            .record_crash(resolved_id, &reason, now_ms)?;
        serde_json::to_string(&decision).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Invokes a `.fapp` AI tool headlessly inside zero-JIT `wasmi` (App Store 3.3.2 compliant)
    /// with optional verified streaming host file handles scoped to the app's sandbox container.
    pub fn invoke_headless_tool(
        &self,
        app_id: String,
        tool_name: String,
        args_json: String,
        file_paths: Vec<String>,
    ) -> Result<String, MobileCoreError> {
        use super::wasm_headless::{HeadlessWasmOp, HeadlessWasmOutcome, HeadlessWasmToolRequest};
        use crate::miniapp::file_attachment::{
            WebMcpFileResolutionPolicy, resolve_webmcp_file_arguments_staged,
        };
        use crate::miniapp::file_lease::DEFAULT_HEADLESS_MAX_FILE_BYTES;

        let trimmed_tool = tool_name.trim();
        if trimmed_tool.is_empty() {
            return Err(MobileCoreError::InvalidArgument(
                "tool_name cannot be empty".to_string(),
            ));
        }
        let mut args_val: Value = if args_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&args_json)
                .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid args JSON: {e}")))?
        };
        if !args_val.is_object() {
            return Err(MobileCoreError::InvalidArgument(
                "args_json must be a JSON object".to_string(),
            ));
        }
        strip_untrusted_mobile_file_args(&mut args_val);
        let mut staged_files = Vec::new();
        if !file_paths.is_empty() {
            if let Some(obj) = args_val.as_object_mut() {
                obj.insert(
                    "files".to_string(),
                    Value::Array(file_paths.into_iter().map(Value::String).collect()),
                );
            }
            let sandbox_root = self
                .installer
                .apps_root()
                .parent()
                .unwrap_or_else(|| self.installer.apps_root());
            let canon_root = crate::workspace::normalize_git_path(
                std::fs::canonicalize(sandbox_root).unwrap_or_else(|_| sandbox_root.to_path_buf()),
            );
            let mut policy = WebMcpFileResolutionPolicy::for_workspace(&canon_root);
            policy.max_file_bytes = DEFAULT_HEADLESS_MAX_FILE_BYTES;
            policy.denied_paths = [
                "apps", "preview_apps", "app_storage.db", "app_storage.db-wal",
                "app_storage.db-shm", "preview_storage.db", "preview_storage.db-wal",
                "preview_storage.db-shm", "app_storage.sqlite3", "app_storage.sqlite3-wal",
                "app_storage.sqlite3-shm",
            ]
            .into_iter()
            .map(|rel| canon_root.join(rel))
            .chain([
                self.installer.apps_root().to_path_buf(),
                self.preview_installer.apps_root().to_path_buf(),
            ])
            .collect();
            let staged = resolve_webmcp_file_arguments_staged(&args_val, &policy)
                .map_err(MobileCoreError::InvalidArgument)?;
            args_val = staged.sanitized_args;
            staged_files = staged.staged_files;
        }

        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let outcome = self.bridge_for(is_preview).invoke_headless_request(HeadlessWasmToolRequest {
            app_id: resolved_id.to_string(),
            op: HeadlessWasmOp::AiTool,
            tool_name: trimmed_tool.to_string(),
            args: args_val,
            staged_files,
            limits: None,
        });
        let payload = match outcome {
            HeadlessWasmOutcome::Executed(exec) => json!({
                "status": "executed",
                "ok": true,
                "requiresUi": false,
                "result": exec.result,
                "stateMutated": exec.state_mutated,
                "mutatedKeys": exec.mutated_keys,
                "emittedEvents": exec.emitted_events,
                "fuelConsumed": exec.fuel_consumed,
                "bytesReadFromFiles": exec.bytes_read_from_files,
                "stateSummary": exec.state_summary,
            }),
            HeadlessWasmOutcome::FallbackToWebMcp { reason, detail } => json!({
                "status": "fallback_to_webmcp",
                "ok": false,
                "requiresUi": true,
                "fallbackReason": reason,
                "error": detail,
            }),
            HeadlessWasmOutcome::ToolError(msg) => json!({
                "status": "tool_error",
                "ok": false,
                "requiresUi": false,
                "error": msg,
            }),
            HeadlessWasmOutcome::SandboxFault(msg) => {
                return Err(MobileCoreError::RuntimeError(msg));
            }
        };
        serde_json::to_string(&payload).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Lists tools exported by an installed `.fapp`'s headless `logic/plugin.wasm`.
    pub fn list_headless_tools(&self, app_id: String) -> Result<String, MobileCoreError> {
        let (is_preview, resolved_id) = self.resolve_namespace(&app_id);
        let outcome = self.bridge_for(is_preview).list_headless_tools(resolved_id);
        serde_json::to_string(&outcome).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Installs a `localDev` draft `.fapp` into an isolated preview namespace (`preview.<app_id>`)
    /// without overwriting production installs or storage.
    pub fn install_preview_package(&self, fapp_bytes: Vec<u8>) -> Result<String, MobileCoreError> {
        let policy = self.policy.read().clone();
        authoring::install_preview_package_impl(
            &self.preview_installer,
            &policy,
            self.platform,
            fapp_bytes,
        )
    }

    /// Deterministically packs and optionally Ed25519-signs a `.fapp` archive from a JSON file map
    /// `{ path: { text?: string, base64?: string } }` with zero `git` binary dependency.
    pub fn build_and_sign_fapp_from_tree(
        &self,
        files_json: String,
        signing_key_hex: Option<String>,
        for_store: bool,
    ) -> Result<Vec<u8>, MobileCoreError> {
        authoring::build_and_sign_fapp_from_tree_impl(files_json, signing_key_hex, for_store)
    }

    /// Computes an offline [`super::repo::MiniAppUpgradeDiffReport`] JSON between two file trees.
    pub fn compute_tree_diff_json(
        &self,
        old_files_json: String,
        new_files_json: String,
    ) -> Result<String, MobileCoreError> {
        authoring::compute_tree_diff_json_impl(old_files_json, new_files_json)
    }

    /// Bumps SemVer (`patch` | `minor` | `major`) on `manifest_json` and updates `listing.releaseNotes`.
    pub fn bump_manifest_version_json(
        &self,
        manifest_json: String,
        bump_kind: String,
        release_notes: Option<String>,
    ) -> Result<String, MobileCoreError> {
        authoring::bump_manifest_version_json_impl(manifest_json, bump_kind, release_notes)
    }

    /// Runs deterministic Stage-1 SAST & package preflight on device and returns JSON `PreflightReport`.
    pub fn run_preflight_fapp_json(&self, fapp_bytes: Vec<u8>) -> Result<String, MobileCoreError> {
        let policy = self.policy.read().clone();
        authoring::run_preflight_fapp_json_impl(&policy, fapp_bytes)
    }

    /// Generates a fresh CSPRNG Ed25519 developer signing key JSON for Keychain/Keystore & E2EE Vault.
    pub fn generate_developer_signing_key_json(&self) -> Result<String, MobileCoreError> {
        authoring::generate_developer_signing_key_json_impl()
    }

    /// Derives `{ keyId, publicKeyHex }` from a developer Ed25519 signing key seed hex.
    pub fn derive_developer_public_key_json(
        &self,
        signing_key_hex: String,
    ) -> Result<String, MobileCoreError> {
        authoring::derive_developer_public_key_json_impl(signing_key_hex)
    }
}

fn strip_untrusted_mobile_file_args(value: &mut Value) {
    use crate::miniapp::file_attachment::WEBMCP_FILES_ARG_KEY;
    use crate::miniapp::file_lease::WEBMCP_HOST_FILE_LEASES_ARG_KEY;

    if let Some(obj) = value.as_object_mut() {
        for key in ["file_path", "filePath", "file", "files"] {
            obj.remove(key);
        }
    }
    fn strip_reserved_recursive(val: &mut Value, depth: usize) {
        if depth > 64 {
            return;
        }
        match val {
            Value::Object(map) => {
                map.remove(WEBMCP_FILES_ARG_KEY);
                map.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY);
                for child in map.values_mut() {
                    strip_reserved_recursive(child, depth + 1);
                }
            }
            Value::Array(items) => {
                for child in items.iter_mut() {
                    strip_reserved_recursive(child, depth + 1);
                }
            }
            _ => {}
        }
    }
    strip_reserved_recursive(value, 0);
}

fn block_on_ffi<F, T>(fut: F) -> Result<T, MobileCoreError>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))?;
            Ok(rt.block_on(fut))
        })
        .join()
        .map_err(|_| MobileCoreError::RuntimeError("FFI bridge thread panicked".to_string()))?
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))?;
        Ok(rt.block_on(fut))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;
    use crate::apps::package::{FappPackageBuilder, generate_ed25519_keypair};
    use crate::apps::tests_wasm_headless::{build_abi_wasm, minimal_manifest, push_i32_const};

    fn echo_invoke_wasm() -> Vec<u8> {
        let prefix = br#"{"ok":true,"result":"#; // 20 bytes at offset 1024..1044
        let mut instrs = Vec::new();
        // memory.copy(dst=1044, src=local 0, len=local 1)
        push_i32_const(&mut instrs, 1044);
        instrs.extend_from_slice(&[0x20, 0x00, 0x20, 0x01, 0xFC, 0x0A, 0x00, 0x00]);
        // store '}' (0x7D) at 1044 + local 1
        push_i32_const(&mut instrs, 1044);
        instrs.extend_from_slice(&[0x20, 0x01, 0x6A]);
        push_i32_const(&mut instrs, 0x7D);
        instrs.extend_from_slice(&[0x3A, 0x00, 0x00]);
        // global 1 (result_len) = 21 + local 1
        push_i32_const(&mut instrs, 21);
        instrs.extend_from_slice(&[0x20, 0x01, 0x6A, 0x24, 0x01]);
        // return 1024
        push_i32_const(&mut instrs, 1024);
        build_abi_wasm(&[], &[], &[], &instrs, &[(1024, prefix)], 1, 4)
    }

    #[test]
    fn mobile_ffi_headless_blocks_shared_db_sibling_apps_forged_args_and_passes_now_ms() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("mobile_sandbox");
        let mobile =
            FabushiMobileAppCore::new(root.to_string_lossy().into_owned(), "ios".to_string())
                .unwrap();
        let (sk, vk) = generate_ed25519_keypair().unwrap();
        mobile
            .add_trusted_public_key("k-iso".to_string(), hex::encode(vk.to_bytes()))
            .unwrap();

        let mut b =
            FappPackageBuilder::new(minimal_manifest("com.fabushi.echo", "echo", true)).unwrap();
        b.add_file("ui/web/index.html", b"<html></html>".to_vec())
            .unwrap();
        b.add_file("logic/plugin.wasm", echo_invoke_wasm()).unwrap();
        let pkg = b.build_signed(&sk, "k-iso").unwrap();
        mobile.install_package(pkg, false).unwrap();

        let sibling_secret = root.join("apps/com.fabushi.sibling/data/secret.txt");
        fs::create_dir_all(sibling_secret.parent().unwrap()).unwrap();
        fs::write(&sibling_secret, b"sibling-private").unwrap();
        let user_upload = root.join("uploads/note.txt");
        fs::create_dir_all(user_upload.parent().unwrap()).unwrap();
        fs::write(&user_upload, b"hello-user-note").unwrap();

        for blocked in ["app_storage.db", "apps/com.fabushi.sibling/data/secret.txt"] {
            assert!(
                mobile
                    .invoke_headless_tool(
                        "com.fabushi.echo".to_string(),
                        "summarize_day".to_string(),
                        "{}".to_string(),
                        vec![blocked.to_string()],
                    )
                    .is_err(),
                "mobile FFI must reject internal path `{blocked}`"
            );
        }

        let out_raw = mobile
            .invoke_headless_tool(
                "com.fabushi.echo".to_string(),
                "summarize_day".to_string(),
                json!({
                    "safe": "ok",
                    "file_path": "app_storage.db",
                    "filePath": "apps/com.fabushi.sibling/data/secret.txt",
                    "_fabushi_files": [{"file_name": "spoof.txt"}],
                    "_fabushi_host_file_leases": ["fh_spoof"],
                    "nested": { "_fabushi_files": [{"file_name": "nested_spoof"}] }
                })
                .to_string(),
                vec![],
            )
            .expect("forged args stripped cleanly");
        let out: Value = serde_json::from_str(&out_raw).unwrap();
        let env = &out["result"];
        assert!(
            env["now_ms"].as_i64().unwrap_or(0) > 0,
            "Contract #6 must pass now_ms"
        );
        assert_eq!(env["args"]["safe"], "ok");
        assert!(env["args"].get("file_path").is_none());
        assert!(env["args"].get("filePath").is_none());
        assert!(env["args"].get("_fabushi_files").is_none());
        assert!(env["args"].get("_fabushi_host_file_leases").is_none());
        assert!(env["args"]["nested"].get("_fabushi_files").is_none());

        let ok_raw = mobile
            .invoke_headless_tool(
                "com.fabushi.echo".to_string(),
                "summarize_day".to_string(),
                r#"{"note":"ok"}"#.to_string(),
                vec!["uploads/note.txt".to_string()],
            )
            .expect("legitimate upload allowed");
        let ok_val: Value = serde_json::from_str(&ok_raw).unwrap();
        assert_eq!(
            ok_val["result"]["args"]["_fabushi_files"][0]["handle_id"],
            1
        );
        assert_eq!(
            ok_val["result"]["args"]["_fabushi_files"][0]["file_name"],
            "note.txt"
        );
    }
}
