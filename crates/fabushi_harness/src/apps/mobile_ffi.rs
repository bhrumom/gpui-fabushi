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
        Ok(Self {
            platform: parsed_platform,
            installer,
            storage,
            bridge,
            policy: RwLock::new(FappVerificationPolicy::default()),
        })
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
        let outcome = self
            .installer
            .install_from_bytes(&fapp_bytes, &policy, &options)?;
        serde_json::to_string(&outcome).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Atomically rolls back `app_id` to its previous verified A/B slot and returns JSON record.
    pub fn rollback_app(&self, app_id: String) -> Result<String, MobileCoreError> {
        let record = self.installer.rollback(&app_id)?;
        serde_json::to_string(&record).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }

    /// Uninstalls `app_id`, removing A/B slots and optionally purging its SQLite storage & `data/`.
    pub fn uninstall_app(&self, app_id: String, purge_data: bool) -> Result<bool, MobileCoreError> {
        if purge_data {
            self.storage
                .purge_app_data(&app_id)
                .map_err(|e| MobileCoreError::StorageError(e.to_string()))?;
        }
        Ok(self.installer.uninstall(&app_id, purge_data)?)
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
        let verified = self.installer.resolve_verified_asset(&app_id, &rel_path)?;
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
        // Bind `app_id` authoritatively from the native host container (never trust WebView spoof).
        req.app_id = app_id;

        let bridge = Arc::clone(&self.bridge);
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
        let app_id = app_id.trim();
        if !super::manifest::is_valid_app_id(app_id) {
            return Err(MobileCoreError::InvalidArgument(format!(
                "invalid app_id `{app_id}`"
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
            || pay_token
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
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
        Ok(self.bridge.approve_once_payment(
            app_id,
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
        let app_id = app_id.trim();
        if !super::manifest::is_valid_app_id(app_id) {
            return Err(MobileCoreError::InvalidArgument(format!(
                "invalid app_id `{app_id}`"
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
        Ok(self.bridge.approve_once_rpc(app_id, method, &params))
    }

    #[cfg(test)]
    pub(super) fn bridge_for_test(&self) -> &Arc<HostBridgeDispatcher> {
        &self.bridge
    }

    /// Loads and returns the verified L1 `MiniAppUiSchema` JSON (`ui/schema.json`) for native SwiftUI/Compose.
    pub fn get_declarative_ui(&self, app_id: String) -> Result<String, MobileCoreError> {
        let rec = self
            .installer
            .get_installed(&app_id)
            .ok_or_else(|| MobileCoreError::AppNotFound(app_id.clone()))?;
        let schema_path = rec
            .manifest
            .entry
            .ui_schema
            .as_deref()
            .unwrap_or("ui/schema.json");
        let asset = self
            .installer
            .resolve_verified_asset(&app_id, schema_path)?;
        let val: Value = serde_json::from_slice(&asset.bytes)
            .map_err(|e| MobileCoreError::IntegrityFailed(format!("invalid ui/schema.json: {e}")))?;
        serde_json::to_string(&json!({
            "appId": rec.app_id,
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
        let batch = self
            .storage
            .export_sync_deltas(&app_id, since_rev)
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
        let report = self
            .storage
            .merge_sync_deltas(&app_id, &batch)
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
        let decision = self.installer.record_crash(&app_id, &reason, now_ms)?;
        serde_json::to_string(&decision).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
    }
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
