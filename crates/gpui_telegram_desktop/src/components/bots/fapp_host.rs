#![forbid(unsafe_code)]

//! Desktop `.fapp` Host Subsystem (`DesktopFappHost`).
//!
//! Wraps the Layer-1 kernel (`fabushi_harness::apps::{FabushiAppInstaller, HostBridgeDispatcher,
//! AppStorageStore}`) rooted at `~/.fabushi/apps` via `BrandConfigPaths`, providing:
//! - Transactional `.fapp` inspect / install / A/B rollback / Circuit Breaker quarantine & re-enable / uninstall
//! - Upgrade Permission Diff Gate UX state (`PendingPermissionDiffGate`)
//! - Bundled flagship (`com.fabushi.global-dharma` v1.4.0) offline readiness via `fabushi_miniapp`
//! - Constant-time SHA-256 verified `fabushi-app://<app_id>/<rel_path>` offline asset serving
//! - Safe XSS-proof `fabushi.host.v1` JSON-RPC bridge dispatch & contribution projection

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use fabushi_harness::apps::{
    AiToolContribution, AppPlatform, AppStorageStore, AppSyncDeltaBatch, AppTrustTier,
    CrashDecision, FABUSHI_HOST_API_VERSION, FabushiAppInstaller, FappVerificationPolicy,
    FloatingPipContribution, HostBridgeDispatcher, HostBridgeRequest, HostBridgeResponse,
    HostShellAction, InstallOptions, InstallOutcome, InstalledAppDesiredState, InstalledAppRecord,
    InstalledAppStatus, InstallerError, PackageInspectionReport, PermissionDiffReport,
    RPC_ERR_INVALID_REQUEST, SyncMergeReport, SyncStoreError, VerifiedAsset,
    verifying_key_from_hex,
};
use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::tools::catalog::FabushiToolCatalog;
use fabushi_harness::vault::OsKeyringProvider;
use gpui_telegram_proto::miniapp_contracts::MiniAppUiSchema;
use parking_lot::Mutex;

#[path = "fapp_host_projections.rs"]
mod projections;

pub use projections::{
    DesktopFappContributionsSnapshot, ProjectedAiTool, ProjectedContextInspectorSection,
    ProjectedNavRailApp, ProjectedSlashCommand, SlashCommandDispatchResult,
    build_fabushi_host_event_js, build_fabushi_host_receive_js, encode_js_string_literal,
    fabushi_app_entry_uri, is_fabushi_app_uri, parse_desktop_fapp_uri,
    validate_fapp_bridge_frame_origin, validate_fapp_scheme_pinning,
};

static ACTIVE_DESKTOP_FAPP_HOST: Mutex<Option<Arc<DesktopFappHost>>> = Mutex::new(None);

/// Registers the active process-level [`DesktopFappHost`] used by macOS `WKURLSchemeHandler`
/// to serve constant-time verified `fabushi-app://` offline assets.
pub fn set_active_desktop_fapp_host(host: Option<Arc<DesktopFappHost>>) {
    *ACTIVE_DESKTOP_FAPP_HOST.lock() = host;
}

/// Returns the currently registered process-level [`DesktopFappHost`], if any.
pub fn active_desktop_fapp_host() -> Option<Arc<DesktopFappHost>> {
    ACTIVE_DESKTOP_FAPP_HOST.lock().clone()
}

/// Resolves a `fabushi-app://<app_id>/<rel_path>` URI against the active [`DesktopFappHost`].
pub fn resolve_active_host_uri(uri: &str) -> Result<VerifiedAsset, InstallerError> {
    let host = active_desktop_fapp_host().ok_or_else(|| InstallerError::AppNotFound {
        app_id: uri.to_string(),
    })?;
    host.resolve_fabushi_app_uri(uri)
}

/// Pending upgrade waiting for explicit user approval in the Desktop Permission Diff Gate modal.
#[derive(Debug, Clone)]
pub struct PendingPermissionDiffGate {
    pub app_id: String,
    pub app_name: String,
    pub from_version: String,
    pub to_version: String,
    pub diff: PermissionDiffReport,
    pub package_bytes: Vec<u8>,
    pub pin_nav_rail: bool,
}

impl PendingPermissionDiffGate {
    /// Human-readable summary lines detailing why explicit user approval is required.
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.diff.added_required.is_empty() {
            lines.push(format!(
                "Added required capabilities: {}",
                self.diff.added_required.join(", ")
            ));
        }
        if !self.diff.added_optional.is_empty() {
            lines.push(format!(
                "Added optional capabilities: {}",
                self.diff.added_optional.join(", ")
            ));
        }
        if !self.diff.added_hosts.is_empty() {
            lines.push(format!(
                "Added network allowlist hosts: {}",
                self.diff.added_hosts.join(", ")
            ));
        }
        if let Some(ref tc) = self.diff.trust_tier_changed {
            let label = if tc.downgraded {
                "Trust tier downgraded"
            } else {
                "Trust tier changed"
            };
            lines.push(format!("{label}: {:?} -> {:?}", tc.from, tc.to));
        }
        lines
    }
}

/// Outcome of attempting to install or upgrade a `.fapp` through [`DesktopFappHost`].
#[derive(Debug, Clone)]
pub enum DesktopFappInstallResult {
    Installed(InstallOutcome),
    PendingPermissionDiff(PendingPermissionDiffGate),
}

/// Verified offline launch specification prepared for `BotAttachWebView`.
#[derive(Debug, Clone)]
pub struct DesktopFappLaunchSpec {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub trust_tier: AppTrustTier,
    pub entry_uri: String,
    pub verified_index: Option<VerifiedAsset>,
    pub ui_schema: MiniAppUiSchema,
    pub granted_capabilities: Vec<String>,
    pub floating_pip: Option<FloatingPipContribution>,
    pub ai_tools: Vec<AiToolContribution>,
    pub compat_bot_username: String,
    pub compat_short_name: String,
}

/// Canonical Desktop `.fapp` host coordinating installation, offline asset serving,
/// `fabushi.host.v1` RPC dispatch, Permission Diff Gate, Circuit Breaker, and contributions.
pub struct DesktopFappHost {
    apps_root: PathBuf,
    installer: Arc<FabushiAppInstaller>,
    storage: Arc<AppStorageStore>,
    dispatcher: Arc<HostBridgeDispatcher>,
    tool_catalog: Arc<Mutex<FabushiToolCatalog>>,
    policy: Mutex<FappVerificationPolicy>,
    pending_permission_diff: Mutex<Option<PendingPermissionDiffGate>>,
    device_id: String,
}

impl std::fmt::Debug for DesktopFappHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopFappHost")
            .field("apps_root", &self.apps_root)
            .field("device_id", &self.device_id)
            .field("installed_count", &self.installer.list_installed().len())
            .finish()
    }
}

impl DesktopFappHost {
    /// Opens the canonical Desktop `.fapp` host anchored at `~/.fabushi/apps` via [`BrandConfigPaths`].
    pub fn open_default() -> Result<Self, String> {
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            "could not resolve user home directory for ~/.fabushi/apps".to_string()
        })?;
        let apps_root = paths.primary_file_for_write("apps");
        Self::open_at(apps_root, default_desktop_device_id())
    }

    /// Opens a Desktop `.fapp` host anchored at an explicit `apps_root` directory.
    pub fn open_at(
        apps_root: impl Into<PathBuf>,
        device_id: impl Into<String>,
    ) -> Result<Self, String> {
        let tool_catalog = Arc::new(Mutex::new(FabushiToolCatalog::new()));
        Self::with_tool_catalog(apps_root, device_id, tool_catalog)
    }

    /// Opens a Desktop `.fapp` host sharing an existing [`FabushiToolCatalog`].
    pub fn with_tool_catalog(
        apps_root: impl Into<PathBuf>,
        device_id: impl Into<String>,
        tool_catalog: Arc<Mutex<FabushiToolCatalog>>,
    ) -> Result<Self, String> {
        let apps_root = apps_root.into();
        let dev_id = {
            let raw = device_id.into();
            if raw.trim().is_empty() {
                default_desktop_device_id()
            } else {
                raw
            }
        };
        let installer =
            Arc::new(FabushiAppInstaller::open(&apps_root).map_err(|e| e.to_string())?);
        let storage_path = apps_root.join("app_storage.sqlite3");
        let storage =
            Arc::new(AppStorageStore::open(&storage_path, &dev_id).map_err(|e| e.to_string())?);

        let dispatcher = Arc::new(
            HostBridgeDispatcher::new(
                Arc::clone(&installer),
                Arc::clone(&storage),
                AppPlatform::Desktop,
            )
            .with_tool_catalog(Arc::clone(&tool_catalog))
            .with_vault_backend(Arc::new(OsKeyringProvider::new())),
        );

        let mut policy = FappVerificationPolicy::default();
        let flagship_pub_hex = fabushi_miniapp::flagship_builtin_public_key_hex();
        if let Ok(vk) = verifying_key_from_hex(&flagship_pub_hex) {
            policy = policy.with_trusted_key(
                fabushi_miniapp::flagship_fapp::FLAGSHIP_BUILTIN_KEY_ID,
                vk,
            );
        }

        let host = Self {
            apps_root,
            installer,
            storage,
            dispatcher,
            tool_catalog,
            policy: Mutex::new(policy),
            pending_permission_diff: Mutex::new(None),
            device_id: dev_id,
        };
        let _ = host.sync_contributions_to_tool_catalog();
        Ok(host)
    }

    pub fn apps_root(&self) -> &Path {
        &self.apps_root
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn installer(&self) -> &Arc<FabushiAppInstaller> {
        &self.installer
    }

    pub fn storage(&self) -> &Arc<AppStorageStore> {
        &self.storage
    }

    pub fn dispatcher(&self) -> &Arc<HostBridgeDispatcher> {
        &self.dispatcher
    }

    pub fn tool_catalog(&self) -> &Arc<Mutex<FabushiToolCatalog>> {
        &self.tool_catalog
    }

    /// Registers an additional trusted Ed25519 publisher public key (`key_id` -> 64-hex public key).
    pub fn add_trusted_public_key(
        &self,
        key_id: impl Into<String>,
        public_key_hex: &str,
    ) -> Result<(), String> {
        let vk = verifying_key_from_hex(public_key_hex).map_err(|e| e.to_string())?;
        self.policy
            .lock()
            .trusted_public_keys
            .insert(key_id.into(), vk);
        Ok(())
    }

    pub fn set_allow_local_dev(&self, allow: bool) {
        self.policy.lock().allow_unsigned_local_dev = allow;
    }

    pub fn set_allow_self_signed_community(&self, allow: bool) {
        self.policy.lock().allow_self_signed_community = allow;
    }

    pub fn set_offline_mode(&self, offline: bool) {
        self.dispatcher.set_offline_mode(offline);
    }

    pub fn is_offline_mode(&self) -> bool {
        self.dispatcher.is_offline_mode()
    }

    pub fn verification_policy(&self) -> FappVerificationPolicy {
        self.policy.lock().clone()
    }

    /// Verifies a `.fapp` archive in memory and computes any upgrade Permission Diff without disk mutation.
    pub fn inspect_package(
        &self,
        fapp_bytes: &[u8],
    ) -> Result<PackageInspectionReport, InstallerError> {
        let policy = self.verification_policy();
        self.installer.inspect_package(fapp_bytes, &policy)
    }

    /// Installs or upgrades a `.fapp` package, surfacing a [`PendingPermissionDiffGate`] when
    /// an upgrade adds capabilities, network hosts, or changes trust tier instead of silently escalating.
    pub fn install_package_with_gate(
        &self,
        fapp_bytes: &[u8],
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, InstallerError> {
        let policy = self.verification_policy();
        let report = self.installer.inspect_package(fapp_bytes, &policy)?;
        let options = InstallOptions {
            approved_permission_diff: false,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail,
        };
        match self.installer.install_from_bytes(fapp_bytes, &policy, &options) {
            Ok(outcome) => {
                *self.pending_permission_diff.lock() = None;
                self.after_install_or_activate(&outcome.record);
                Ok(DesktopFappInstallResult::Installed(outcome))
            }
            Err(InstallerError::PermissionDiffApprovalRequired { diff }) => {
                let gate = PendingPermissionDiffGate {
                    app_id: report.manifest.id.clone(),
                    app_name: report.manifest.name.clone(),
                    from_version: diff.from_version.clone(),
                    to_version: diff.to_version.clone(),
                    diff,
                    package_bytes: fapp_bytes.to_vec(),
                    pin_nav_rail,
                };
                *self.pending_permission_diff.lock() = Some(gate.clone());
                Ok(DesktopFappInstallResult::PendingPermissionDiff(gate))
            }
            Err(other) => Err(other),
        }
    }

    /// Returns the currently staged Permission Diff Gate prompt, if any.
    pub fn pending_permission_diff(&self) -> Option<PendingPermissionDiffGate> {
        self.pending_permission_diff.lock().clone()
    }

    /// Commits the pending upgrade after explicit user approval of the Permission Diff Gate.
    pub fn approve_pending_permission_diff(&self) -> Result<InstallOutcome, InstallerError> {
        let gate = self
            .pending_permission_diff
            .lock()
            .take()
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: "<no-pending-permission-diff>".to_string(),
            })?;
        let policy = self.verification_policy();
        let options = InstallOptions {
            approved_permission_diff: true,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail: gate.pin_nav_rail,
        };
        let outcome = self
            .installer
            .install_from_bytes(&gate.package_bytes, &policy, &options)?;
        self.after_install_or_activate(&outcome.record);
        Ok(outcome)
    }

    /// Cancels and discards any pending Permission Diff Gate prompt.
    pub fn reject_pending_permission_diff(&self) -> Option<PendingPermissionDiffGate> {
        self.pending_permission_diff.lock().take()
    }

    /// Installs the bundled official flagship `.fapp` (`com.fabushi.global-dharma` v1.4.0) via
    /// `fabushi_miniapp::build_flagship_fapp_bytes()` if not already installed.
    pub fn ensure_flagship_installed(&self) -> Result<InstalledAppRecord, String> {
        let app_id = fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
        if let Some(rec) = self.installer.get_installed(app_id) {
            let _ = self.dispatcher.activate_app_contributions(app_id);
            return Ok(rec);
        }
        match self.install_flagship_package()? {
            DesktopFappInstallResult::Installed(outcome) => Ok(outcome.record),
            DesktopFappInstallResult::PendingPermissionDiff(gate) => {
                if gate.app_id != app_id {
                    let _ = self.reject_pending_permission_diff();
                    return Err(format!(
                        "unexpected permission diff gate for `{}` while installing flagship `{app_id}`",
                        gate.app_id
                    ));
                }
                self.approve_pending_permission_diff()
                    .map(|o| o.record)
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// Builds and verifies/installs the bundled official flagship `.fapp` package.
    pub fn install_flagship_package(&self) -> Result<DesktopFappInstallResult, String> {
        let bytes = fabushi_miniapp::build_flagship_fapp_bytes()?;
        self.install_package_with_gate(&bytes, true)
            .map_err(|e| e.to_string())
    }

    pub fn list_installed(&self) -> Vec<InstalledAppRecord> {
        self.installer.list_installed()
    }

    pub fn get_installed(&self, app_id: &str) -> Option<InstalledAppRecord> {
        self.installer.get_installed(app_id)
    }

    /// Atomically rolls back an installed `.fapp` to its previous verified A/B slot.
    pub fn rollback_app(&self, app_id: &str) -> Result<InstalledAppRecord, InstallerError> {
        let rec = self.installer.rollback(app_id)?;
        self.tool_catalog
            .lock()
            .unregister_mcp_server(&format!("fapp:{app_id}"));
        self.after_install_or_activate(&rec);
        Ok(rec)
    }

    /// Records a runtime crash against the app's Circuit Breaker (3 crashes / 5m -> `Quarantined`).
    pub fn record_app_crash(
        &self,
        app_id: &str,
        reason: &str,
    ) -> Result<CrashDecision, InstallerError> {
        self.record_app_crash_at(app_id, reason, Utc::now().timestamp_millis())
    }

    /// Deterministic timestamp variant of [`Self::record_app_crash`] for replay/tests.
    pub fn record_app_crash_at(
        &self,
        app_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<CrashDecision, InstallerError> {
        let decision = self.installer.record_crash(app_id, reason, now_ms)?;
        if decision.quarantined {
            self.tool_catalog
                .lock()
                .unregister_mcp_server(&format!("fapp:{app_id}"));
        }
        Ok(decision)
    }

    /// Re-enables a quarantined or disabled app and reactivates its contributions.
    pub fn reenable_app(&self, app_id: &str) -> Result<InstalledAppRecord, InstallerError> {
        let rec = self.installer.reenable_app(app_id)?;
        self.after_install_or_activate(&rec);
        Ok(rec)
    }

    /// Uninstalls an app and optionally purges its SQLite `storage.local` + `storage.sync` data.
    pub fn uninstall_app(&self, app_id: &str, purge_data: bool) -> Result<bool, InstallerError> {
        let prev = self.installer.get_installed(app_id);
        let removed = self.installer.uninstall(app_id, purge_data)?;
        if removed {
            self.tool_catalog
                .lock()
                .unregister_mcp_server(&format!("fapp:{app_id}"));
            if purge_data {
                let _ = self.storage.purge_app_data(app_id);
            } else if let Some(rec) = prev {
                let tombstone = InstalledAppDesiredState {
                    app_id: rec.app_id,
                    version: rec.version,
                    enabled: false,
                    pinned_nav_rail: false,
                    granted_capabilities: Vec::new(),
                    trust_tier: rec.trust_tier,
                    updated_at_ms: Utc::now().timestamp_millis(),
                    deleted: true,
                };
                let _ = self.storage.upsert_desired_state(&tombstone);
            }
        }
        Ok(removed)
    }

    /// Resolves and constant-time SHA-256 verifies an offline asset by `(app_id, rel_path)`.
    pub fn resolve_verified_asset(
        &self,
        app_id: &str,
        rel_path: &str,
    ) -> Result<VerifiedAsset, InstallerError> {
        self.installer.resolve_verified_asset(app_id, rel_path)
    }

    /// Resolves and constant-time SHA-256 verifies a `fabushi-app://<app_id>/<rel_path>` URI.
    pub fn resolve_fabushi_app_uri(&self, uri: &str) -> Result<VerifiedAsset, InstallerError> {
        self.dispatcher.resolve_app_uri(uri)
    }

    /// Prepares a fully verified offline launch spec for `BotAttachWebView`.
    /// Fails closed if the app is Quarantined/Disabled or if its entrypoint asset is tampered on disk.
    pub fn prepare_offline_launch(
        &self,
        app_id: &str,
    ) -> Result<DesktopFappLaunchSpec, InstallerError> {
        let rec = self
            .installer
            .get_installed(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        if rec.status != InstalledAppStatus::Active {
            return Err(InstallerError::AppQuarantined {
                app_id: app_id.to_string(),
                status: rec.status,
                reason: rec
                    .quarantine_reason
                    .unwrap_or_else(|| "app is not active".to_string()),
            });
        }

        let entry_uri = fabushi_app_entry_uri(&rec.app_id, rec.manifest.entry.web_index.as_deref());
        let verified_index = if let Some(web_index) = rec.manifest.entry.web_index.as_deref() {
            Some(self.installer.resolve_verified_asset(&rec.app_id, web_index)?)
        } else {
            None
        };

        let ui_schema = self.load_verified_ui_schema(&rec)?;
        let _ = self.dispatcher.activate_app_contributions(&rec.app_id);

        let compat_bot_username = rec
            .manifest
            .compat
            .as_ref()
            .and_then(|c| c.bot_username.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| rec.slug.clone());
        let compat_short_name = rec
            .manifest
            .compat
            .as_ref()
            .and_then(|c| c.short_name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| rec.slug.clone());

        Ok(DesktopFappLaunchSpec {
            app_id: rec.app_id.clone(),
            slug: rec.slug.clone(),
            name: rec.name.clone(),
            version: rec.version.clone(),
            trust_tier: rec.trust_tier,
            entry_uri,
            verified_index,
            ui_schema,
            granted_capabilities: rec.granted_capabilities.clone(),
            floating_pip: rec.manifest.contributions.floating_pip.clone(),
            ai_tools: rec.manifest.contributions.ai_tools.clone(),
            compat_bot_username,
            compat_short_name,
        })
    }

    /// Dispatches a raw `fabushi.host.v1` JSON-RPC string, strictly binding the request's
    /// `app_id` to the authoritative container `bound_app_id` (prevents cross-app spoofing).
    pub fn dispatch_bridge_rpc_bound(
        &self,
        bound_app_id: &str,
        raw_request_json: &str,
    ) -> HostBridgeResponse {
        run_fapp_async(self.dispatch_bridge_rpc_bound_async(bound_app_id, raw_request_json))
    }

    /// Async variant of [`Self::dispatch_bridge_rpc_bound`].
    pub async fn dispatch_bridge_rpc_bound_async(
        &self,
        bound_app_id: &str,
        raw_request_json: &str,
    ) -> HostBridgeResponse {
        let mut req: HostBridgeRequest = match serde_json::from_str(raw_request_json) {
            Ok(parsed) => parsed,
            Err(err) => {
                return HostBridgeResponse::err(
                    "invalid",
                    RPC_ERR_INVALID_REQUEST,
                    "INVALID_REQUEST",
                    format!("invalid fabushi.host.v1 JSON-RPC request: {err}"),
                    None,
                );
            }
        };
        if !req.app_id.trim().is_empty() && req.app_id != bound_app_id {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                format!(
                    "appId `{}` does not match authoritative container `{bound_app_id}`",
                    req.app_id
                ),
                None,
            );
        }
        req.app_id = bound_app_id.to_string();
        self.dispatcher.dispatch(&req).await
    }

    /// Drains host-shell UI/chat/workflow actions emitted by `.fapp` RPC calls.
    pub fn drain_shell_actions(&self) -> Vec<HostShellAction> {
        self.dispatcher.drain_shell_actions()
    }

    /// Synchronizes all active installed apps' AI tools into the shared `FabushiToolCatalog`.
    pub fn sync_contributions_to_tool_catalog(&self) -> usize {
        let mut total = 0usize;
        for rec in self.installer.list_installed() {
            if rec.status != InstalledAppStatus::Active {
                continue;
            }
            if let Ok((summary, _)) = self.dispatcher.activate_app_contributions(&rec.app_id) {
                total = total.saturating_add(summary.registered_tools.len());
            }
        }
        total
    }

    pub fn export_desired_states(&self) -> Result<Vec<InstalledAppDesiredState>, SyncStoreError> {
        self.storage.list_desired_states().map(|(_, states)| states)
    }

    pub fn export_sync_deltas(
        &self,
        app_id: &str,
        since_rev: u64,
    ) -> Result<AppSyncDeltaBatch, SyncStoreError> {
        self.storage.export_sync_deltas(app_id, since_rev)
    }

    pub fn merge_sync_deltas(
        &self,
        app_id: &str,
        batch: &AppSyncDeltaBatch,
    ) -> Result<SyncMergeReport, SyncStoreError> {
        self.storage.merge_sync_deltas(app_id, batch)
    }

    fn after_install_or_activate(&self, rec: &InstalledAppRecord) {
        let _ = self.dispatcher.activate_app_contributions(&rec.app_id);
        let desired = InstalledAppDesiredState {
            app_id: rec.app_id.clone(),
            version: rec.version.clone(),
            enabled: rec.status == InstalledAppStatus::Active,
            pinned_nav_rail: rec.pinned_nav_rail,
            granted_capabilities: rec.granted_capabilities.clone(),
            trust_tier: rec.trust_tier,
            updated_at_ms: rec.updated_at_ms,
            deleted: false,
        };
        let _ = self.storage.upsert_desired_state(&desired);
    }
}

/// Runs a `fabushi.host.v1` async future on a real Tokio runtime with active I/O and timer
/// drivers so `net.fetch` (`SafeHttpClient` / `reqwest`) never panics on non-Tokio GPUI threads
/// or inside nested Tokio `current_thread` / `multi_thread` runtimes.
pub(super) fn run_fapp_async<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    fn fallback_tokio_runtime() -> &'static tokio::runtime::Runtime {
        static FAPP_TOKIO_RT: std::sync::OnceLock<tokio::runtime::Runtime> =
            std::sync::OnceLock::new();
        FAPP_TOKIO_RT.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("fabushi-fapp-rpc")
                .enable_all()
                .build()
                .expect("initialize Tokio runtime for DesktopFappHost")
        })
    }

    match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle.runtime_flavor() {
            tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| handle.block_on(fut))
            }
            _ => std::thread::scope(|s| {
                s.spawn(move || fallback_tokio_runtime().block_on(fut))
                    .join()
                    .expect("fapp async RPC helper thread panicked")
            }),
        },
        Err(_) => fallback_tokio_runtime().block_on(fut),
    }
}

fn default_desktop_device_id() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "desktop".to_string());
    format!("fabushi-desktop-{}", host.trim())
}

#[cfg(test)]
#[path = "fapp_host_tests.rs"]
mod tests;
