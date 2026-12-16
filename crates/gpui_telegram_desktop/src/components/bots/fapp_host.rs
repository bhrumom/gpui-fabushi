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
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use fabushi_harness::apps::{
    AiToolContribution, AppDistributionKind, AppPlatform, AppStorageStore, AppSyncDeltaBatch,
    AppTrustTier, CrashDecision, FABUSHI_HOST_API_VERSION, FabushiAppInstaller,
    FabushiAppManifestV1, FabushiHostedAppInstaller, FappVerificationPolicy,
    FloatingPipContribution, HeadlessWasmOp, HeadlessWasmOutcome, HeadlessWasmToolRequest,
    HostAuthPaymentDelegate, HostBridgeDispatcher, HostBridgeRequest, HostBridgeResponse,
    HostShellAction, HostedInstalledAppRecord, HostedInstallerError, HostedWebBridgeMode,
    HostedWebOwnershipMode, InstallOptions, InstallOutcome, InstalledAppDesiredState,
    InstalledAppRecord, InstalledAppStatus, InstallerError, NormalizedPluginPackage,
    PackageInspectionReport, PermissionDiffReport, PluginArchivePreviewReport,
    RPC_ERR_INVALID_REQUEST, SyncMergeReport, SyncStoreError, VerifiedAsset, validate_manifest,
    verifying_key_from_hex,
};
use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::scenes::{
    LocalSceneRuntimeServer, SceneDprMode, SceneInteractionMode, SceneRuntimeUrlOptions,
};
use fabushi_harness::tools::catalog::FabushiToolCatalog;
use fabushi_harness::vault::OsKeyringProvider;
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::miniapp_contracts::MiniAppUiSchema;
use parking_lot::Mutex;

#[path = "fapp_auth_payments.rs"]
pub mod auth_payments;
#[path = "fapp_host_projections.rs"]
mod projections;

pub use auth_payments::{
    DesktopHostAuthPaymentDelegate, NativePaymentOrigin, ParsedInvoiceTarget,
    PendingAuthScopeConsentModal, PendingNativePaymentSheet, extract_order_id_from_pay_token,
    format_minor_currency, harness_platform_to_miniapp_platform, is_valid_payment_order_id,
    parse_invoice_url_or_token, pay_response_to_bridge_json,
};
pub use projections::{
    DesktopFappContributionsSnapshot, FappResponseBatchQueue, ProjectedAiTool,
    ProjectedContextInspectorSection, ProjectedNavRailApp, ProjectedSlashCommand,
    SlashCommandDispatchResult, build_dom_only_blur_js, build_fabushi_host_event_js,
    build_fabushi_host_focus_js, build_fabushi_host_receive_batch_js,
    build_fabushi_host_receive_js, build_fabushi_host_visibility_js, encode_js_string_literal,
    extract_fapp_rpc_method, fabushi_app_entry_uri, fapp_origin_prefix, is_fabushi_app_uri,
    is_pure_data_fapp_rpc_method, parse_desktop_fapp_uri, try_parse_pure_data_fapp_rpc_method,
    validate_fapp_bridge_frame_origin, validate_fapp_bridge_frame_origin_fast,
    validate_fapp_scheme_pinning,
};

/// Default canonical Fabushi production server origin used when no custom server URL is attached.
pub const DEFAULT_FABUSHI_SERVER_ORIGIN: &str = "https://connect.ombhrum.com";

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

/// Returns the active [`DesktopFappHost`]'s connected Fabushi server base URL, if configured.
pub fn active_host_server_base_url() -> Option<String> {
    active_desktop_fapp_host().and_then(|host| host.host_server_url())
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

/// Outcome of attempting to install or upgrade a package through [`DesktopFappHost`].
#[derive(Debug, Clone)]
pub enum DesktopFappInstallResult {
    Installed(InstallOutcome),
    PendingPermissionDiff(PendingPermissionDiffGate),
}

/// Outcome of installing any standard plugin archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or
/// legacy `.fapp`) through [`DesktopFappHost`], preserving discovered skills, MCP servers, and hooks.
#[derive(Debug, Clone)]
pub enum DesktopStandardPluginInstallResult {
    Installed {
        outcome: InstallOutcome,
        normalized: NormalizedPluginPackage,
    },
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
    /// When `manifest.interactive.is_some()`, holds the capability-scoped loopback URL on
    /// `LocalSceneRuntimeServer` (`mode=explore&autoplay=0&muted=0&preload=0&dpr=auto`) so
    /// 3D/WebGL interactive `.fapp`s receive `/vendor/three@0.180.0/*` and `build_fapp_loopback_csp`
    /// while `entry_uri` preserves the canonical `fabushi-app://` plugin identity URI.
    pub interactive_loopback_url: Option<String>,
    pub verified_index: Option<VerifiedAsset>,
    pub ui_schema: MiniAppUiSchema,
    pub granted_capabilities: Vec<String>,
    pub floating_pip: Option<FloatingPipContribution>,
    pub ai_tools: Vec<AiToolContribution>,
    pub compat_bot_username: String,
    pub compat_short_name: String,
    pub fallback_web_url: Option<String>,
}

/// Host-authoritative launch plan prepared for an isolated standalone `hostedUrl`
/// (third-party website) MiniApp inside `BotAttachWebView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopHostedLaunchPlan {
    pub app_id: String,
    pub slug: String,
    pub title: String,
    pub version: String,
    pub launch_url: String,
    pub canonical_origin: String,
    pub allowed_nav_origins: Vec<String>,
    pub ownership_mode: HostedWebOwnershipMode,
    pub bridge_injection: HostedWebBridgeMode,
    pub attribution_text: String,
    pub icon_url: Option<String>,
    pub theme_color: Option<String>,
}

/// Outcome of a single-parse, app-isolated `fabushi.host.v1` JSON-RPC dispatch.
#[derive(Debug, Clone)]
pub struct FappRpcDispatchOutcome {
    /// Pre-serialized JSON response ready for direct delivery back to WebView JS.
    pub response_json: String,
    /// Structured response envelope for post-dispatch checks and deterministic test inspection.
    pub response: HostBridgeResponse,
    /// Parsed JSON-RPC `method` extracted during the single request parse (`None` on invalid JSON).
    pub method: Option<String>,
    /// Request `params` retained ONLY for small host-interpreted methods (`ai.registerTools`,
    /// `ai.emitState`, and approval-gated `auth.requestScope`) so high-frequency `net.udp.*` /
    /// `storage.*` payloads are never re-parsed or copied back to the UI thread.
    pub request_params: Option<serde_json::Value>,
    /// Host-shell actions drained strictly for `bound_app_id` (isolated across concurrent apps).
    pub shell_actions: Vec<HostShellAction>,
}

/// Canonical Desktop `.fapp` & `hostedUrl` host coordinating installation, offline asset serving,
/// `fabushi.host.v1` RPC dispatch, Permission Diff Gate, Circuit Breaker, hosted website apps,
/// and Desktop extension contributions.
pub struct DesktopFappHost {
    apps_root: PathBuf,
    installer: Arc<FabushiAppInstaller>,
    hosted_installer: Arc<FabushiHostedAppInstaller>,
    storage: Arc<AppStorageStore>,
    dispatcher: Arc<HostBridgeDispatcher>,
    auth_payment_delegate: Arc<DesktopHostAuthPaymentDelegate>,
    tool_catalog: Arc<Mutex<FabushiToolCatalog>>,
    policy: Mutex<FappVerificationPolicy>,
    pending_permission_diff: Mutex<Option<PendingPermissionDiffGate>>,
    pending_auth_scope_consent: Mutex<Option<PendingAuthScopeConsentModal>>,
    pending_native_payment_sheet: Mutex<Option<PendingNativePaymentSheet>>,
    interactive_runtime_server: Mutex<Option<Arc<LocalSceneRuntimeServer>>>,
    device_id: String,
    state_revision: AtomicU64,
}

impl std::fmt::Debug for DesktopFappHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopFappHost")
            .field("apps_root", &self.apps_root)
            .field("device_id", &self.device_id)
            .field("installed_count", &self.installer.list_installed().len())
            .field(
                "hosted_installed_count",
                &self.hosted_installer.list_installed().len(),
            )
            .field(
                "has_auth_payment_delegate",
                &self.dispatcher.has_auth_payment_delegate(),
            )
            .field(
                "has_interactive_runtime_server",
                &self.interactive_runtime_server.lock().is_some(),
            )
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
        let hosted_installer =
            Arc::new(FabushiHostedAppInstaller::open(&apps_root).map_err(|e| e.to_string())?);
        let storage_path = apps_root.join("app_storage.sqlite3");
        let storage =
            Arc::new(AppStorageStore::open(&storage_path, &dev_id).map_err(|e| e.to_string())?);
        let entitlement_store = fabushi_harness::apps::FabushiEntitlementStore::open(&apps_root)
            .ok()
            .map(Arc::new);

        let dispatcher = Arc::new(
            HostBridgeDispatcher::new(
                Arc::clone(&installer),
                Arc::clone(&storage),
                AppPlatform::Desktop,
            )
            .with_tool_catalog(Arc::clone(&tool_catalog))
            .with_vault_backend(Arc::new(OsKeyringProvider::new())),
        );
        if let Some(ref store) = entitlement_store {
            dispatcher.set_entitlement_store(Some(Arc::clone(store)));
        }
        let auth_payment_delegate = Arc::new(DesktopHostAuthPaymentDelegate::new(None));
        if let Some(ref store) = entitlement_store {
            auth_payment_delegate.set_entitlement_store(Some(Arc::clone(store)));
        }

        // Allow self-signed Ed25519 community `.fapp` packages published to the Official App Store,
        // while keeping `allow_unsigned_local_dev = false` for store installs (unsigned LocalDev is
        // ONLY accepted through explicit `install_local_dev_preview_package`).
        let mut policy = FappVerificationPolicy::default().allow_self_signed_community(true);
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
            hosted_installer,
            storage,
            dispatcher,
            auth_payment_delegate,
            tool_catalog,
            policy: Mutex::new(policy),
            pending_permission_diff: Mutex::new(None),
            pending_auth_scope_consent: Mutex::new(None),
            pending_native_payment_sheet: Mutex::new(None),
            interactive_runtime_server: Mutex::new(None),
            device_id: dev_id,
            state_revision: AtomicU64::new(0),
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

    pub fn installer_arc(&self) -> Arc<FabushiAppInstaller> {
        Arc::clone(&self.installer)
    }

    /// Lazily starts (or reuses) a sandboxed loopback [`LocalSceneRuntimeServer`] bound to this
    /// host's installer and `fabushi.host.v1` JSON-RPC handler so interactive 3D/WebGL/game `.fapp`s
    /// launched in Chat Side Panels, Floating Windows, or the Floating Dock serve offline
    /// `/vendor/three@0.180.0/*` modules and `build_fapp_loopback_csp` (`'unsafe-inline' blob: data:`)
    /// without relaxing strict `fabushi-app://` CSP for standard `.fapp` plugins.
    pub fn ensure_interactive_loopback_server(&self) -> Result<Arc<LocalSceneRuntimeServer>, String> {
        if let Some(existing) = self.interactive_runtime_server.lock().clone() {
            return Ok(existing);
        }
        let start_server = || async {
            #[cfg(test)]
            {
                LocalSceneRuntimeServer::start().await
            }
            #[cfg(not(test))]
            {
                LocalSceneRuntimeServer::start_persistent_with_port_base(
                    fabushi_harness::scenes::origin_store::DEFAULT_INTERACTIVE_FAPP_PORT_START,
                )
                .await
            }
        };
        let started = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| {
                s.spawn(|| fapp_tokio_runtime().block_on(start_server()))
                    .join()
                    .map_err(|_| {
                        "failed joining interactive loopback server startup thread".to_string()
                    })?
            })?
        } else {
            fapp_tokio_runtime().block_on(start_server())?
        };
        started.set_fapp_host(self.installer_arc(), Some(self.rpc_handler()));
        let server_arc = Arc::new(started);
        let mut guard = self.interactive_runtime_server.lock();
        if let Some(existing) = guard.clone() {
            return Ok(existing);
        }
        *guard = Some(Arc::clone(&server_arc));
        Ok(server_arc)
    }

    /// Resolves the capability-scoped loopback entry URL (`SceneInteractionMode::Explore`,
    /// `autoplay_tour = false`, `muted = false`, `preload = false`, `dpr = SceneDprMode::Auto`)
    /// when `app_id` is an active installed interactive `.fapp` (`manifest.interactive.is_some()`).
    /// Returns `Ok(None)` for non-interactive `.fapp`s so they remain on strict `fabushi-app://`.
    pub fn resolve_interactive_loopback_entry_url(
        &self,
        app_id: &str,
    ) -> Result<Option<String>, String> {
        let Some(rec) = self.installer.get_installed(app_id) else {
            return Ok(None);
        };
        if rec.status != InstalledAppStatus::Active
            || rec.manifest.interactive.is_none()
            || rec.manifest.entry.web_index.is_none()
        {
            return Ok(None);
        }
        let srv = self.ensure_interactive_loopback_server()?;
        Ok(Some(srv.fapp_entry_url_with_options(
            &rec.app_id,
            SceneRuntimeUrlOptions {
                mode: SceneInteractionMode::Explore,
                autoplay_tour: false,
                muted: false,
                preload: false,
                dpr: SceneDprMode::Auto,
            },
        )))
    }

    /// Returns a loopback-safe async `fabushi.host.v1` JSON-RPC handler bound to this host's
    /// [`HostBridgeDispatcher`] for [`fabushi_harness::scenes::LocalSceneRuntimeServer::set_fapp_host`].
    pub fn rpc_handler(&self) -> fabushi_harness::scenes::FappRpcHandler {
        let dispatcher = Arc::clone(&self.dispatcher);
        Arc::new(move |bound_app_id: String, req_val: serde_json::Value| {
            let dispatcher = Arc::clone(&dispatcher);
            Box::pin(async move {
                let resp = dispatcher
                    .dispatch_bound_value(&bound_app_id, req_val)
                    .await;
                let _ = dispatcher.drain_shell_actions_for_app(&bound_app_id);
                serde_json::to_value(&resp).unwrap_or_else(|_| {
                    serde_json::json!({
                        "ok": false,
                        "error": {
                            "code": RPC_ERR_INVALID_REQUEST,
                            "kind": "SERIALIZE_ERROR",
                            "message": "failed to serialize fabushi.host.v1 response"
                        }
                    })
                })
            })
        })
    }

    pub fn hosted_installer(&self) -> &Arc<FabushiHostedAppInstaller> {
        &self.hosted_installer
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

    /// Attaches or clears the live [`TelegramClient`] backing the Desktop `HostAuthPaymentDelegate`.
    /// Passing `None` (e.g. on logout) detaches the delegate fail-closed and dismisses any pending
    /// auth/payment confirmation modals while preserving the configured server base URL.
    pub fn attach_auth_payment_client(&self, client: Option<Arc<TelegramClient>>) {
        match client {
            Some(c) => {
                if !c.config.server_url.trim().is_empty() {
                    self.dispatcher
                        .set_host_server_url(Some(c.config.server_url.clone()));
                }
                self.auth_payment_delegate.set_client(Some(c));
                let delegate_trait: Arc<dyn HostAuthPaymentDelegate> =
                    self.auth_payment_delegate.clone();
                self.dispatcher
                    .set_auth_payment_delegate(Some(delegate_trait));
            }
            None => {
                self.auth_payment_delegate.set_client(None);
                self.dispatcher.set_auth_payment_delegate(None);
                *self.pending_auth_scope_consent.lock() = None;
                *self.pending_native_payment_sheet.lock() = None;
            }
        }
    }

    /// Configures the connected Fabushi server base URL exposed to `.fapp` MiniApps via
    /// `host.getContext` (`serverBaseUrl`) and appended to dynamic `fabushi-app://` CSP headers.
    pub fn set_host_server_url(&self, url: Option<String>) {
        self.dispatcher.set_host_server_url(url);
    }

    /// Returns the normalized connected Fabushi server base URL (without trailing `/`), if set.
    pub fn host_server_url(&self) -> Option<String> {
        self.dispatcher.host_server_url()
    }

    /// Installs a custom [`HostAuthPaymentDelegate`] (e.g. deterministic headless test harness).
    pub fn set_custom_auth_payment_delegate(
        &self,
        delegate: Option<Arc<dyn HostAuthPaymentDelegate>>,
    ) {
        self.dispatcher.set_auth_payment_delegate(delegate);
    }

    /// Returns `true` when a `HostAuthPaymentDelegate` is currently attached to the dispatcher.
    pub fn has_auth_payment_delegate(&self) -> bool {
        self.dispatcher.has_auth_payment_delegate()
    }

    /// Grants a single-use value-bound `ApproveOnce` for `payments.requestPayment` or
    /// `payments.requestSubscription`, bound strictly to `{ payToken, preferredRail? }`.
    pub fn approve_once_payment(
        &self,
        app_id: &str,
        method: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
    ) -> String {
        self.dispatcher
            .approve_once_payment(app_id, method, pay_token, preferred_rail)
    }

    /// Grants a single-use value-bound `ApproveOnce` for `auth.requestScope`, bound strictly to
    /// the canonical sorted requested scopes.
    pub fn approve_once_scope(&self, app_id: &str, scopes: &[String]) -> String {
        self.dispatcher.approve_once_scope(app_id, scopes)
    }

    pub fn pending_auth_scope_consent(&self) -> Option<PendingAuthScopeConsentModal> {
        self.pending_auth_scope_consent.lock().clone()
    }

    pub fn set_pending_auth_scope_consent(&self, modal: Option<PendingAuthScopeConsentModal>) {
        *self.pending_auth_scope_consent.lock() = modal;
    }

    pub fn take_pending_auth_scope_consent(&self) -> Option<PendingAuthScopeConsentModal> {
        self.pending_auth_scope_consent.lock().take()
    }

    pub fn update_pending_auth_scope_consent(
        &self,
        f: impl FnOnce(&mut PendingAuthScopeConsentModal),
    ) {
        if let Some(ref mut modal) = *self.pending_auth_scope_consent.lock() {
            f(modal);
        }
    }

    pub fn pending_native_payment_sheet(&self) -> Option<PendingNativePaymentSheet> {
        self.pending_native_payment_sheet.lock().clone()
    }

    pub fn set_pending_native_payment_sheet(&self, sheet: Option<PendingNativePaymentSheet>) {
        *self.pending_native_payment_sheet.lock() = sheet;
    }

    pub fn take_pending_native_payment_sheet(&self) -> Option<PendingNativePaymentSheet> {
        self.pending_native_payment_sheet.lock().take()
    }

    pub fn update_pending_native_payment_sheet(
        &self,
        f: impl FnOnce(&mut PendingNativePaymentSheet),
    ) {
        if let Some(ref mut sheet) = *self.pending_native_payment_sheet.lock() {
            f(sheet);
        }
    }

    /// Returns `true` while either the Native Auth Scope Consent modal or Native Payment Sheet is open.
    pub fn has_active_auth_or_payment_modal(&self) -> bool {
        self.pending_auth_scope_consent.lock().is_some()
            || self.pending_native_payment_sheet.lock().is_some()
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
    ///
    /// Runs a single-pass verification + install via `inspect_and_verify_fapp` +
    /// `install_verified_package` (zero duplicate ZIP/SHA-256/Ed25519/SAST work).
    pub fn install_package_with_gate(
        &self,
        fapp_bytes: &[u8],
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, InstallerError> {
        self.install_package_with_gate_expected(None, None, fapp_bytes, pin_nav_rail)
    }

    /// Single-pass verified `.fapp` install with optional expected `app_id` and SemVer pinning
    /// (enforcing anti-substitution before any disk write without re-parsing the archive).
    pub fn install_package_with_gate_expected(
        &self,
        expected_app_id: Option<&str>,
        expected_version: Option<&str>,
        fapp_bytes: &[u8],
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, InstallerError> {
        let policy = self.verification_policy();
        let verified = fabushi_harness::apps::inspect_and_verify_fapp(fapp_bytes, &policy)?;
        if let Some(expected_id) = expected_app_id {
            if verified.manifest.id != expected_id {
                return Err(InstallerError::AssetIntegrityFailed {
                    app_id: expected_id.to_string(),
                    rel_path: "manifest.json".to_string(),
                    reason: format!(
                        "downloaded package manifest.id `{}` does not match requested app_id `{expected_id}`",
                        verified.manifest.id
                    ),
                });
            }
        }
        if let Some(ver) = expected_version {
            if verified.manifest.version != ver {
                return Err(InstallerError::AssetIntegrityFailed {
                    app_id: verified.manifest.id.clone(),
                    rel_path: "manifest.json".to_string(),
                    reason: format!(
                        "downloaded package manifest.version `{}` does not match requested version `{ver}`",
                        verified.manifest.version
                    ),
                });
            }
        }
        let options = InstallOptions {
            approved_permission_diff: false,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail,
        };
        match self.installer.install_verified_package(&verified, &options) {
            Ok(outcome) => {
                *self.pending_permission_diff.lock() = None;
                self.after_install_or_activate(&outcome.record);
                Ok(DesktopFappInstallResult::Installed(outcome))
            }
            Err(InstallerError::PermissionDiffApprovalRequired { diff }) => {
                let gate = PendingPermissionDiffGate {
                    app_id: verified.manifest.id.clone(),
                    app_name: verified.manifest.name.clone(),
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
        let mut policy = self.verification_policy();
        if self
            .installer
            .get_installed(&gate.app_id)
            .is_some_and(|rec| rec.trust_tier == AppTrustTier::LocalDev)
        {
            policy.allow_unsigned_local_dev = true;
        }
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

    /// Returns `true` when the user explicitly uninstalled `app_id` (tombstone recorded in local desired state).
    pub fn was_explicitly_uninstalled(&self, app_id: &str) -> bool {
        self.storage
            .list_desired_states()
            .map(|(_, states)| {
                states
                    .iter()
                    .any(|s| s.app_id == app_id && s.deleted)
            })
            .unwrap_or(false)
    }

    /// Returns the cached SHA-256 hex digest of the bundled flagship `.fapp`'s canonical
    /// `integrity.sha256` manifest so existing installs auto-upgrade whenever any bundled asset
    /// (WASM, JS, manifest, schema, skill, workflow) changes within the same `FLAGSHIP_APP_VERSION`.
    pub fn bundled_flagship_integrity_sha256() -> &'static str {
        static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DIGEST
            .get_or_init(|| {
                use sha2::Digest as _;
                let files = fabushi_miniapp::flagship_fapp::flagship_payload_files();
                let raw = fabushi_miniapp::flagship_fapp::compute_integrity_manifest(&files);
                let hash = sha2::Sha256::digest(raw.as_bytes());
                let mut hex = String::with_capacity(64);
                for byte in hash {
                    use std::fmt::Write as _;
                    let _ = write!(&mut hex, "{byte:02x}");
                }
                hex
            })
            .as_str()
    }

    /// Returns the cached `(bundled_bytes, package_sha256)` for the official flagship `.fapp`
    /// so repeated `ensure_flagship_installed()` checks incur zero ZIP/SHA-256 UI-thread cost.
    fn cached_flagship_bundle() -> Result<&'static (Vec<u8>, String), String> {
        static BUNDLE: std::sync::OnceLock<Result<(Vec<u8>, String), String>> =
            std::sync::OnceLock::new();
        BUNDLE
            .get_or_init(|| {
                let bytes = fabushi_miniapp::build_flagship_fapp_bytes()?;
                let sha = fabushi_harness::apps::sha256_hex(&bytes);
                Ok((bytes, sha))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Installs the bundled official flagship `.fapp` (`com.fabushi.global-dharma`) via
    /// `fabushi_miniapp::build_flagship_fapp_bytes()` if not already installed, auto-upgrades any
    /// older installed SemVer (e.g. `1.4.0` -> `1.5.0`) without downgrading newer installs, and
    /// transparently refreshes stale same-version bundled installs when `ui/web/app.js` is missing,
    /// `integrity.sha256` or the embedded package SHA-256 differs, or any bundled runtime asset
    /// (`ui/web/index.html`, `ui/web/app.js`, `logic/plugin.wasm`) digest differs.
    pub fn ensure_flagship_installed(&self) -> Result<InstalledAppRecord, String> {
        let app_id = fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
        let bundled_version = fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION;
        let (bundled_bytes, expected_sha) = Self::cached_flagship_bundle()?;
        if let Some(rec) = self.installer.get_installed(app_id) {
            let bundled_integrity = Self::bundled_flagship_integrity_sha256();
            let version_cmp = match (
                fabushi_harness::apps::SemVer::parse(&rec.version),
                fabushi_harness::apps::SemVer::parse(bundled_version),
            ) {
                (Some(installed_sv), Some(bundled_sv)) => Some(installed_sv.cmp(&bundled_sv)),
                _ => None,
            };
            let installed_is_older = matches!(version_cmp, Some(std::cmp::Ordering::Less));
            let installed_is_same =
                matches!(version_cmp, Some(std::cmp::Ordering::Equal)) || rec.version == bundled_version;
            let same_version_stale = installed_is_same
                && (rec.integrity_sha256 != bundled_integrity
                    || !rec.package_sha256.eq_ignore_ascii_case(expected_sha)
                    || self
                        .installer
                        .resolve_verified_asset_arc(app_id, "ui/web/app.js")
                        .is_err()
                    || fabushi_miniapp::flagship_fapp::flagship_runtime_asset_digests()
                        .iter()
                        .any(|(path, asset_sha)| {
                            rec.file_hashes.get(*path).map(String::as_str)
                                != Some(asset_sha.as_str())
                        }));
            let needs_bundle_refresh = installed_is_older || same_version_stale;
            if !needs_bundle_refresh {
                let _ = self.dispatcher.activate_app_contributions(app_id);
                return Ok(rec);
            }
        }
        match self
            .install_package_with_gate(bundled_bytes, true)
            .map_err(|e| e.to_string())?
        {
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
        let (bytes, _) = Self::cached_flagship_bundle()?;
        self.install_package_with_gate(bytes, true)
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

    /// Disables an installed app without uninstalling its A/B slots or data directory,
    /// unregistering its active tool catalog contributions and persisting desired state.
    pub fn disable_app(&self, app_id: &str) -> Result<InstalledAppRecord, String> {
        let rec = self
            .installer
            .disable_app(app_id)
            .map_err(|e| e.to_string())?;
        self.tool_catalog
            .lock()
            .unregister_mcp_server(&format!("fapp:{app_id}"));
        let desired = InstalledAppDesiredState {
            app_id: rec.app_id.clone(),
            version: rec.version.clone(),
            enabled: false,
            pinned_nav_rail: rec.pinned_nav_rail,
            granted_capabilities: rec.granted_capabilities.clone(),
            trust_tier: rec.trust_tier,
            updated_at_ms: rec.updated_at_ms,
            deleted: false,
        };
        let _ = self.storage.upsert_desired_state(&desired);
        self.state_revision.fetch_add(1, Ordering::Relaxed);
        Ok(rec)
    }

    /// Installs an explicit local-development preview `.fapp` bundle (created during Bot co-creation
    /// in `~/.fabushi/miniapp-studio/<slug>/`) using a temporary preview-only verification policy
    /// with `allow_unsigned_local_dev = true`, without mutating the store install policy.
    /// Inspects and normalizes ANY standard plugin archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or
    /// legacy `.fapp`) — including Codex/Claude `plugin.json` + `skills/` + `mcp.json`, plain
    /// static web zips, and pure skill packs — without mutating disk.
    pub fn inspect_standard_plugin_archive(
        &self,
        raw_bytes: &[u8],
        file_name_hint: Option<&str>,
    ) -> Result<(NormalizedPluginPackage, PluginArchivePreviewReport), InstallerError> {
        let policy = self.verification_policy();
        self.installer
            .inspect_standard_archive(raw_bytes, file_name_hint, &policy)
    }

    /// Transactionally installs ANY standard plugin archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or
    /// legacy `.fapp`) into the Desktop A/B slot host, surfacing a [`PendingPermissionDiffGate`] on
    /// capability escalation and returning discovered Skills / MCP Servers / Hooks metadata for
    /// immediate activation in Fabushi.
    pub fn install_standard_plugin_archive_with_gate(
        &self,
        raw_bytes: &[u8],
        file_name_hint: Option<&str>,
        pin_nav_rail: bool,
    ) -> Result<DesktopStandardPluginInstallResult, InstallerError> {
        let policy = self.verification_policy();
        let (normalized, preview) =
            self.installer
                .inspect_standard_archive(raw_bytes, file_name_hint, &policy)?;
        let options = InstallOptions {
            approved_permission_diff: false,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail,
        };
        match self
            .installer
            .install_verified_package(&normalized.verified, &options)
        {
            Ok(outcome) => {
                *self.pending_permission_diff.lock() = None;
                self.after_install_or_activate(&outcome.record);
                Ok(DesktopStandardPluginInstallResult::Installed {
                    outcome,
                    normalized,
                })
            }
            Err(InstallerError::PermissionDiffApprovalRequired { diff }) => {
                let gate = PendingPermissionDiffGate {
                    app_id: preview.app_id,
                    app_name: preview.name,
                    from_version: diff.from_version.clone(),
                    to_version: diff.to_version.clone(),
                    diff,
                    package_bytes: normalized.canonical_zip_bytes,
                    pin_nav_rail,
                };
                *self.pending_permission_diff.lock() = Some(gate.clone());
                Ok(DesktopStandardPluginInstallResult::PendingPermissionDiff(
                    gate,
                ))
            }
            Err(other) => Err(other),
        }
    }

    pub fn install_local_dev_preview_package(
        &self,
        fapp_bytes: &[u8],
        pin_nav_rail: bool,
    ) -> Result<InstallOutcome, InstallerError> {
        let mut preview_policy = self.verification_policy();
        preview_policy.allow_unsigned_local_dev = true;
        preview_policy.allow_self_signed_community = true;
        let options = InstallOptions {
            approved_permission_diff: true,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail,
        };
        let (outcome, _normalized) = self.installer.install_standard_archive(
            fapp_bytes,
            None,
            &preview_policy,
            &options,
        )?;
        self.after_install_or_activate(&outcome.record);
        Ok(outcome)
    }

    /// Validates and installs (or updates) a standalone `hostedUrl` (third-party website) MiniApp.
    pub fn install_hosted_url_app(
        &self,
        manifest: &FabushiAppManifestV1,
    ) -> Result<HostedInstalledAppRecord, HostedInstallerError> {
        self.install_hosted_url_app_with_pin(manifest, false)
    }

    /// Validates and installs (or updates) a `hostedUrl` MiniApp with explicit NavRail pin state.
    pub fn install_hosted_url_app_with_pin(
        &self,
        manifest: &FabushiAppManifestV1,
        pin_nav_rail: bool,
    ) -> Result<HostedInstalledAppRecord, HostedInstallerError> {
        self.hosted_installer
            .install_or_update(manifest, pin_nav_rail)
    }

    /// Lists all locally installed `hostedUrl` MiniApps sorted by `app_id`.
    pub fn list_hosted_installed_records(&self) -> Vec<HostedInstalledAppRecord> {
        self.hosted_installer.list_installed()
    }

    /// Looks up a single locally installed `hostedUrl` MiniApp by `app_id`.
    pub fn get_hosted_installed(&self, app_id: &str) -> Option<HostedInstalledAppRecord> {
        self.hosted_installer.get_installed(app_id)
    }

    /// Finds an installed `hostedUrl` MiniApp by canonical origin (case-insensitive).
    pub fn find_hosted_by_origin(&self, canonical_origin: &str) -> Option<HostedInstalledAppRecord> {
        self.hosted_installer.find_by_origin(canonical_origin)
    }

    /// Sets the NavRail pin state for an installed `hostedUrl` MiniApp.
    pub fn set_hosted_pinned(
        &self,
        app_id: &str,
        pinned: bool,
    ) -> Result<HostedInstalledAppRecord, HostedInstallerError> {
        self.hosted_installer.set_pinned(app_id, pinned)
    }

    /// Uninstalls a locally installed `hostedUrl` MiniApp.
    pub fn uninstall_hosted_app(&self, app_id: &str) -> Result<bool, HostedInstallerError> {
        self.hosted_installer.uninstall(app_id)
    }

    /// Builds a validated, host-authoritative [`DesktopHostedLaunchPlan`] from a `hostedUrl` manifest.
    ///
    /// Enforces public HTTPS SSRF checks (`browser_policy::is_public_http_url`) and guarantees that
    /// `ThirdPartyDirectory` apps ALWAYS receive `HostedWebBridgeMode::None`.
    pub fn build_hosted_launch_plan_from_manifest(
        manifest: &FabushiAppManifestV1,
    ) -> Result<DesktopHostedLaunchPlan, String> {
        if manifest.distribution_kind != AppDistributionKind::HostedUrl {
            return Err(format!(
                "manifest `{}` is not a hostedUrl app (distributionKind={})",
                manifest.id,
                manifest.distribution_kind.as_str()
            ));
        }
        validate_manifest(manifest).map_err(|e| e.to_string())?;
        let hw = manifest
            .hosted_web
            .as_ref()
            .ok_or_else(|| format!("hostedUrl manifest `{}` missing hostedWeb spec", manifest.id))?;
        let launch_url = hw.launch_url.trim().to_string();
        if !launch_url.starts_with("https://") || !browser_policy::is_public_http_url(&launch_url) {
            return Err(format!(
                "blocked non-public or non-HTTPS hosted launch URL `{launch_url}`"
            ));
        }
        let canonical_origin = browser_policy::destination_origin(&launch_url)
            .ok_or_else(|| format!("cannot determine canonical origin for `{launch_url}`"))?;
        let mut allowed_nav_origins: Vec<String> = Vec::new();
        allowed_nav_origins.push(canonical_origin.clone());
        for raw_origin in &hw.allowed_nav_origins {
            if let Some(norm) = browser_policy::destination_origin(raw_origin.trim()) {
                if !allowed_nav_origins
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(&norm))
                {
                    allowed_nav_origins.push(norm);
                }
            }
        }
        // Hard security invariant: third-party directory websites NEVER receive host bridge JS
        // or `#tgWebAppData` injection.
        let bridge_injection = if hw.ownership_mode == HostedWebOwnershipMode::ThirdPartyDirectory {
            HostedWebBridgeMode::None
        } else {
            hw.bridge_injection
        };
        let attribution_text = if hw.attribution_text.trim().is_empty() {
            format!(
                "Third-party website hosted at {canonical_origin} — not affiliated with Fabushi"
            )
        } else {
            hw.attribution_text.trim().to_string()
        };
        let icon_url = hw
            .icon_url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("https://") && browser_policy::is_public_http_url(u))
            .map(str::to_string);
        let theme_color = hw
            .theme_color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Ok(DesktopHostedLaunchPlan {
            app_id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            title: manifest.name.clone(),
            version: manifest.version.clone(),
            launch_url,
            canonical_origin,
            allowed_nav_origins,
            ownership_mode: hw.ownership_mode,
            bridge_injection,
            attribution_text,
            icon_url,
            theme_color,
        })
    }

    /// Prepares a validated, host-authoritative launch plan for an installed `hostedUrl` MiniApp.
    pub fn prepare_hosted_launch(&self, app_id: &str) -> Result<DesktopHostedLaunchPlan, String> {
        let rec = self
            .hosted_installer
            .get_installed(app_id)
            .ok_or_else(|| format!("hosted website app `{app_id}` is not installed"))?;
        if rec.status != InstalledAppStatus::Active {
            return Err(format!(
                "hosted website app `{app_id}` is not active (status={:?})",
                rec.status
            ));
        }
        Self::build_hosted_launch_plan_from_manifest(&rec.manifest)
    }

    /// Uninstalls an app (`.fapp` or `hostedUrl`) and optionally purges its SQLite `storage.local` + `storage.sync` data.
    pub fn uninstall_app(&self, app_id: &str, purge_data: bool) -> Result<bool, InstallerError> {
        let prev = self.installer.get_installed(app_id);
        let removed_fapp = self.installer.uninstall(app_id, purge_data)?;
        if removed_fapp {
            self.tool_catalog
                .lock()
                .unregister_mcp_server(&format!("fapp:{app_id}"));
            if purge_data {
                let _ = self.storage.purge_app_data(app_id);
            }
            if let Some(rec) = prev {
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
            return Ok(true);
        }
        let removed_hosted = self.hosted_installer.uninstall(app_id).unwrap_or(false);
        Ok(removed_hosted)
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
        let interactive_loopback_url =
            if rec.manifest.interactive.is_some() && verified_index.is_some() {
                self.ensure_interactive_loopback_server().ok().map(|srv| {
                    srv.fapp_entry_url_with_options(
                        &rec.app_id,
                        SceneRuntimeUrlOptions {
                            mode: SceneInteractionMode::Explore,
                            autoplay_tour: false,
                            muted: false,
                            preload: false,
                            dpr: SceneDprMode::Auto,
                        },
                    )
                })
            } else {
                None
            };

        let ui_schema = self.load_verified_ui_schema(&rec)?;
        let _ = self.dispatcher.activate_app_contributions(&rec.app_id);

        let (compat_bot_username, compat_short_name) = sanitized_fapp_compat_bot_and_short(&rec);

        Ok(DesktopFappLaunchSpec {
            app_id: rec.app_id.clone(),
            slug: rec.slug.clone(),
            name: rec.name.clone(),
            version: rec.version.clone(),
            trust_tier: rec.trust_tier,
            entry_uri,
            interactive_loopback_url,
            verified_index,
            ui_schema,
            granted_capabilities: rec.granted_capabilities.clone(),
            floating_pip: rec.manifest.contributions.floating_pip.clone(),
            ai_tools: rec.manifest.contributions.ai_tools.clone(),
            compat_bot_username,
            compat_short_name,
            fallback_web_url: rec
                .manifest
                .entry
                .fallback_web_url
                .clone()
                .filter(|u| !u.trim().is_empty()),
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

    /// Single-parse, app-isolated async RPC dispatch returning the pre-serialized response JSON,
    /// parsed `method`, minimal retained request params (when host-interpreted), and shell actions
    /// drained strictly for `bound_app_id`.
    pub async fn dispatch_bridge_rpc_bound_with_outcome(
        &self,
        bound_app_id: &str,
        request_json: &str,
    ) -> FappRpcDispatchOutcome {
        dispatch_bridge_rpc_bound_with_outcome_on_dispatcher(
            &self.dispatcher,
            bound_app_id,
            request_json,
        )
        .await
    }

    /// Spawns a bound `fabushi.host.v1` JSON-RPC request directly onto [`fapp_tokio_runtime`]
    /// and returns a `futures::channel::oneshot::Receiver` that GPUI `cx.spawn` can `.await`
    /// without blocking the UI/AppKit main thread.
    pub fn spawn_bridge_rpc_bound(
        &self,
        bound_app_id: String,
        request_json: String,
    ) -> futures::channel::oneshot::Receiver<FappRpcDispatchOutcome> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let dispatcher = Arc::clone(&self.dispatcher);
        fapp_tokio_runtime().spawn(async move {
            let outcome = dispatch_bridge_rpc_bound_with_outcome_on_dispatcher(
                &dispatcher,
                &bound_app_id,
                &request_json,
            )
            .await;
            let _ = tx.send(outcome);
        });
        rx
    }

    /// Spawns a bound `fabushi.host.v1` JSON-RPC request directly onto [`fapp_tokio_runtime`]
    /// and invokes `on_complete` on the Tokio worker without bouncing through GPUI's foreground
    /// executor or entity locks (used by the macOS `WKWebView` pure-data RPC fast path).
    pub fn spawn_bridge_rpc_bound_callback<F>(
        &self,
        bound_app_id: String,
        request_json: String,
        on_complete: F,
    ) where
        F: FnOnce(FappRpcDispatchOutcome) + Send + 'static,
    {
        let dispatcher = Arc::clone(&self.dispatcher);
        fapp_tokio_runtime().spawn(async move {
            let outcome = dispatch_bridge_rpc_bound_with_outcome_on_dispatcher(
                &dispatcher,
                &bound_app_id,
                &request_json,
            )
            .await;
            on_complete(outcome);
        });
    }

    /// Drains host-shell UI/chat/workflow actions emitted by `.fapp` RPC calls.
    pub fn drain_shell_actions(&self) -> Vec<HostShellAction> {
        self.dispatcher.drain_shell_actions()
    }

    /// Returns the monotonic revision counter incremented whenever a Tier-1 Headless WASM call
    /// mutates shared `.fapp` SQLite state or emits `state_invalidated` / `ai.state`.
    pub fn current_state_revision(&self) -> u64 {
        self.state_revision.load(Ordering::Acquire)
    }

    /// Returns `true` when `app_id` is an active installed `.fapp` whose `logic/plugin.wasm`
    /// is eligible to run `tool_name` headlessly without launching a WebView.
    pub fn can_invoke_headless_wasm(&self, app_id: &str, tool_name: &str) -> bool {
        self.dispatcher.can_invoke_tool_headlessly(app_id, tool_name)
    }

    /// Executes a Tier-1 Headless WASM request (`ai_tool`, `list_tools`, `read_resource`, `slash_command`)
    /// directly inside Layer-1 `HostBridgeDispatcher`, bumping `state_revision` on state mutations.
    pub fn try_invoke_headless_wasm(&self, req: HeadlessWasmToolRequest) -> HeadlessWasmOutcome {
        let outcome = self.dispatcher.invoke_headless_request(req);
        if let HeadlessWasmOutcome::Executed(ref exec) = outcome {
            let mutated = exec.state_mutated
                || exec
                    .emitted_events
                    .iter()
                    .any(|e| e.kind == "state_invalidated" || e.kind == "ai.state");
            if mutated {
                self.state_revision.fetch_add(1, Ordering::AcqRel);
            }
        }
        outcome
    }

    /// Lists tools exposed headlessly by an installed `.fapp`'s `logic/plugin.wasm`.
    pub fn list_headless_tools(&self, app_id: &str) -> HeadlessWasmOutcome {
        self.dispatcher.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::ListTools,
            tool_name: String::new(),
            args: serde_json::json!({}),
            staged_files: Vec::new(),
            limits: None,
        })
    }

    /// Reads a Mini-App resource URI (`miniapp://...`) headlessly through `logic/plugin.wasm`.
    pub fn read_headless_resource(&self, app_id: &str, uri: &str) -> HeadlessWasmOutcome {
        self.dispatcher.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::ReadResource {
                uri: uri.to_string(),
            },
            tool_name: String::new(),
            args: serde_json::json!({ "resource_uri": uri }),
            staged_files: Vec::new(),
            limits: None,
        })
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

async fn dispatch_bridge_rpc_bound_with_outcome_on_dispatcher(
    dispatcher: &HostBridgeDispatcher,
    bound_app_id: &str,
    request_json: &str,
) -> FappRpcDispatchOutcome {
    let mut req: HostBridgeRequest = match serde_json::from_str(request_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            let response = HostBridgeResponse::err(
                "invalid",
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                format!("invalid fabushi.host.v1 JSON-RPC request: {err}"),
                None,
            );
            let response_json = serde_json::to_string(&response).unwrap_or_default();
            return FappRpcDispatchOutcome {
                response_json,
                response,
                method: None,
                request_params: None,
                shell_actions: Vec::new(),
            };
        }
    };
    let method = req.method.clone();
    if !req.app_id.trim().is_empty() && req.app_id != bound_app_id {
        let response = HostBridgeResponse::err(
            &req.id,
            RPC_ERR_INVALID_REQUEST,
            "INVALID_REQUEST",
            format!(
                "appId `{}` does not match authoritative container `{bound_app_id}`",
                req.app_id
            ),
            None,
        );
        let response_json = serde_json::to_string(&response).unwrap_or_default();
        return FappRpcDispatchOutcome {
            response_json,
            response,
            method: Some(method),
            request_params: None,
            shell_actions: Vec::new(),
        };
    }
    req.app_id = bound_app_id.to_string();
    let response = dispatcher.dispatch(&req).await;
    // Always drain strictly this app's shell actions so a failed RPC never leaves stale side
    // effects queued and concurrent `.fapp` instances never consume each other's actions.
    let shell_actions = dispatcher.drain_shell_actions_for_app(bound_app_id);
    let response_json = serde_json::to_string(&response).unwrap_or_default();
    let retain_params = (response.ok
        && matches!(method.as_str(), "ai.registerTools" | "ai.emitState"))
        || (!response.ok && method == "auth.requestScope");
    let request_params = retain_params.then_some(req.params);
    FappRpcDispatchOutcome {
        response_json,
        response,
        method: Some(method),
        request_params,
        shell_actions,
    }
}

/// Shared multi-threaded Tokio runtime backing Desktop `.fapp` async RPC dispatch (`net.fetch`,
/// `net.udp.*`, `storage.*`, `ai.*`) with active I/O and timer drivers.
pub(super) fn fapp_tokio_runtime() -> &'static tokio::runtime::Runtime {
    static FAPP_TOKIO_RT: std::sync::OnceLock<tokio::runtime::Runtime> =
        std::sync::OnceLock::new();
    FAPP_TOKIO_RT.get_or_init(|| {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(4, 8))
            .unwrap_or(4);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("fabushi-fapp-rpc")
            .enable_all()
            .build()
            .expect("initialize Tokio runtime for DesktopFappHost")
    })
}

/// Runs a `fabushi.host.v1` async future on a real Tokio runtime with active I/O and timer
/// drivers so `net.fetch` (`SafeHttpClient` / `reqwest`) never panics on non-Tokio GPUI threads
/// or inside nested Tokio `current_thread` / `multi_thread` runtimes.
pub(super) fn run_fapp_async<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle.runtime_flavor() {
            tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| handle.block_on(fut))
            }
            _ => std::thread::scope(|s| {
                s.spawn(move || fapp_tokio_runtime().block_on(fut))
                    .join()
                    .expect("fapp async RPC helper thread panicked")
            }),
        },
        Err(_) => fapp_tokio_runtime().block_on(fut),
    }
}

/// Builds the canonical catalog item for the official bundled flagship `.fapp`
/// (`com.fabushi.global-dharma`) so users can always inspect, reinstall, or choose
/// offline vs online mode even when offline or before a remote catalog fetch succeeds.
pub fn builtin_flagship_catalog_item(
) -> gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto {
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppCatalogItemDto, AppPlatform as ProtoAppPlatform, AppTrustTier as ProtoAppTrustTier,
        FabushiAppManifestV1,
    };

    let manifest: Option<FabushiAppManifestV1> =
        serde_json::from_str(fabushi_miniapp::flagship_fapp::flagship_manifest_json()).ok();
    let name = manifest
        .as_ref()
        .map(|m| m.name.clone())
        .unwrap_or_else(|| "全球法布施 / 禅房".to_string());
    let description = manifest
        .as_ref()
        .map(|m| m.description.clone())
        .unwrap_or_else(|| {
            "全球法布施与净心禅室 — 离线可用的 2D/3D 地球弘法传递与禅室共修".to_string()
        });
    let category = manifest
        .as_ref()
        .map(|m| m.category.clone())
        .unwrap_or_else(|| "lifestyle".to_string());
    let icon_emoji = manifest
        .as_ref()
        .and_then(|m| m.icon_emoji.clone())
        .or_else(|| Some("🪷".to_string()));
    let platforms = manifest
        .as_ref()
        .map(|m| m.platforms.clone())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            vec![
                ProtoAppPlatform::Desktop,
                ProtoAppPlatform::Ios,
                ProtoAppPlatform::Android,
                ProtoAppPlatform::Web,
            ]
        });

    let listing_ref = manifest.as_ref().and_then(|m| m.listing.as_ref());
    let release_notes = listing_ref.and_then(|l| l.release_notes.clone());
    let repository_url = listing_ref.and_then(|l| l.repository_url.clone());
    let allow_remix = listing_ref.is_some_and(|l| l.allow_remix);
    let forked_from = listing_ref.and_then(|l| l.forked_from.clone());
    let source_policy = manifest.as_ref().and_then(|m| m.source_policy.clone());
    let monetization = manifest.as_ref().and_then(|m| m.monetization.clone());

    AppCatalogItemDto {
        id: fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID.to_string(),
        slug: fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_SLUG.to_string(),
        name,
        version: fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION.to_string(),
        description,
        category,
        icon_emoji,
        trust_tier: ProtoAppTrustTier::Official,
        platforms,
        sha256: String::new(),
        download_url: format!(
            "/api/v1/fabushi/apps/{}/download/{}",
            fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID,
            fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
        ),
        install_count: 0,
        manifest,
        versions: Vec::new(),
        active_channel: Some("stable".to_string()),
        beta_version: None,
        repository_url,
        allow_remix,
        forked_from,
        release_notes,
        publisher_username: Some("fabushi_bot".to_string()),
        publisher_display_name: Some("Fabushi Official".to_string()),
        source_policy,
        monetization,
        has_ui: true,
        ..Default::default()
    }
}

/// Returns the merged list of installable `.fapp` catalog items, guaranteeing the built-in
/// official flagship `.fapp` is always present for install/reinstall even offline.
pub fn merge_available_fapp_catalog(
    remote: &[gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto],
) -> Vec<gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto> {
    let mut items = remote.to_vec();
    if !items
        .iter()
        .any(|i| i.id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
    {
        items.insert(0, builtin_flagship_catalog_item());
    }
    items
}

/// Returns `true` when `raw` names a reserved first-party Fabushi bot username that untrusted
/// or non-official third-party `.fapp` manifests must never impersonate via `compat.botUsername`.
pub fn is_reserved_first_party_bot_username(raw: &str) -> bool {
    let clean = raw.trim().trim_start_matches('@');
    clean.eq_ignore_ascii_case("fabushi_bot")
        || clean.eq_ignore_ascii_case("fabushi_official_bot")
        || clean.eq_ignore_ascii_case("fabushi")
}

/// Returns `true` ONLY when `rec` is the cryptographically verified Official flagship `.fapp`
/// (`com.fabushi.global-dharma` with `AppTrustTier::Official`).
pub fn is_official_flagship_record(rec: &InstalledAppRecord) -> bool {
    rec.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
        && rec.trust_tier == AppTrustTier::Official
}

/// Returns sanitized `(bot_username, short_name)` for an installed `.fapp` record, ignoring
/// reserved first-party `compat` claims on non-official packages (falling back to `rec.slug`).
pub fn sanitized_fapp_compat_bot_and_short(rec: &InstalledAppRecord) -> (String, String) {
    let is_official_flagship = is_official_flagship_record(rec);
    let raw_bot = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.bot_username.as_deref())
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty());
    let bot_username = match raw_bot {
        Some(b) if is_official_flagship || !is_reserved_first_party_bot_username(b) => {
            b.to_string()
        }
        _ => rec.slug.clone(),
    };
    let raw_short = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.short_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let short_name = match raw_short {
        Some(s)
            if is_official_flagship
                || !s.eq_ignore_ascii_case(fabushi_miniapp::manifest::FABUSHI_MINIAPP_SHORT_NAME) =>
        {
            s.to_string()
        }
        _ => rec.slug.clone(),
    };
    (bot_username, short_name)
}

/// Canonical dual-mode matcher between a `.fapp` package (`app_id` + optional `compat` bot/short)
/// and an online Mini App (`bot_username`, `short_name`).
pub fn fapp_matches_miniapp(
    app_id: &str,
    compat_bot_username: Option<&str>,
    compat_short_name: Option<&str>,
    bot_username: &str,
    short_name: &str,
) -> bool {
    let want_bot = bot_username.trim().trim_start_matches('@');
    let want_short = short_name.trim();
    let is_flagship_id = app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
    if let Some(cb) = compat_bot_username
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
        .filter(|s| is_flagship_id || !is_reserved_first_party_bot_username(s))
    {
        if !want_bot.is_empty() && cb.eq_ignore_ascii_case(want_bot) {
            if let Some(cs) = compat_short_name.map(str::trim).filter(|s| !s.is_empty()) {
                if want_short.is_empty()
                    || cs.eq_ignore_ascii_case(want_short)
                    || want_short.eq_ignore_ascii_case("app")
                {
                    return true;
                }
            } else {
                return true;
            }
        }
    }
    if is_flagship_id
        && want_bot.eq_ignore_ascii_case("fabushi_bot")
        && (want_short.is_empty()
            || want_short.eq_ignore_ascii_case("fabushi")
            || want_short.eq_ignore_ascii_case("global-dharma")
            || want_short.eq_ignore_ascii_case("app"))
    {
        return true;
    }
    !want_short.is_empty() && app_id.eq_ignore_ascii_case(want_short)
}

/// Returns `true` if installed `.fapp` record `rec` corresponds to `(bot_username, short_name)`.
pub fn fapp_record_matches_miniapp(
    rec: &InstalledAppRecord,
    bot_username: &str,
    short_name: &str,
) -> bool {
    let is_official_flagship = is_official_flagship_record(rec);
    let raw_cb = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.bot_username.as_deref())
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
        .filter(|s| is_official_flagship || !is_reserved_first_party_bot_username(s));
    let raw_cs = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.short_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| {
            is_official_flagship
                || !s.eq_ignore_ascii_case(fabushi_miniapp::manifest::FABUSHI_MINIAPP_SHORT_NAME)
        });
    if fapp_matches_miniapp(&rec.app_id, raw_cb, raw_cs, bot_username, short_name) {
        return true;
    }
    let want_bot = bot_username.trim().trim_start_matches('@');
    let want_short = short_name.trim();
    if !want_bot.is_empty() && rec.app_id.eq_ignore_ascii_case(want_bot) {
        return true;
    }
    let bot_compatible = want_bot.is_empty()
        || want_bot.eq_ignore_ascii_case(&rec.slug)
        || raw_cb.is_some_and(|b| b.eq_ignore_ascii_case(want_bot));
    bot_compatible && !want_short.is_empty() && rec.slug.eq_ignore_ascii_case(want_short)
}

/// Returns `true` if `.fapp` catalog item `item` corresponds to `(bot_username, short_name)`.
pub fn fapp_catalog_item_matches_miniapp(
    item: &gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto,
    bot_username: &str,
    short_name: &str,
) -> bool {
    let cb = item
        .manifest
        .as_ref()
        .and_then(|m| m.compat.as_ref())
        .and_then(|c| c.bot_username.as_deref());
    let cs = item
        .manifest
        .as_ref()
        .and_then(|m| m.compat.as_ref())
        .and_then(|c| c.short_name.as_deref());
    fapp_matches_miniapp(&item.id, cb, cs, bot_username, short_name)
}

/// Resolves the paired online `(bot_username, short_name, fallback_web_url)` for an installed `.fapp`.
pub fn fapp_record_online_target(rec: &InstalledAppRecord) -> Option<(String, String, Option<String>)> {
    let fallback = rec
        .manifest
        .entry
        .fallback_web_url
        .clone()
        .filter(|u| !u.trim().is_empty() && !is_fabushi_app_uri(u));
    let compat_bot = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.bot_username.clone())
        .map(|s| s.trim().trim_start_matches('@').to_string())
        .filter(|s| !s.is_empty());
    let compat_short = rec
        .manifest
        .compat
        .as_ref()
        .and_then(|c| c.short_name.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match (compat_bot, compat_short) {
        (Some(b), Some(s)) => Some((b, s, fallback)),
        _ if rec.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID => Some((
            "fabushi_bot".to_string(),
            "fabushi".to_string(),
            fallback.or_else(|| {
                let base = active_host_server_base_url()
                    .unwrap_or_else(|| DEFAULT_FABUSHI_SERVER_ORIGIN.to_string());
                Some(format!(
                    "{}/miniapps/fabushi_bot/fabushi",
                    base.trim_end_matches('/')
                ))
            }),
        )),
        _ => None,
    }
}

/// Resolves the paired online `(bot_username, short_name, fallback_web_url)` for a `.fapp` catalog item.
pub fn fapp_catalog_item_online_target(
    item: &gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto,
) -> Option<(String, String, Option<String>)> {
    let fallback = item
        .manifest
        .as_ref()
        .and_then(|m| m.entry.fallback_web_url.clone())
        .filter(|u| !u.trim().is_empty() && !is_fabushi_app_uri(u));
    let compat_bot = item
        .manifest
        .as_ref()
        .and_then(|m| m.compat.as_ref())
        .and_then(|c| c.bot_username.clone())
        .map(|s| s.trim().trim_start_matches('@').to_string())
        .filter(|s| !s.is_empty());
    let compat_short = item
        .manifest
        .as_ref()
        .and_then(|m| m.compat.as_ref())
        .and_then(|c| c.short_name.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match (compat_bot, compat_short) {
        (Some(b), Some(s)) => Some((b, s, fallback)),
        _ if item.id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID => Some((
            "fabushi_bot".to_string(),
            "fabushi".to_string(),
            fallback.or_else(|| {
                let base = active_host_server_base_url()
                    .unwrap_or_else(|| DEFAULT_FABUSHI_SERVER_ORIGIN.to_string());
                Some(format!(
                    "{}/miniapps/fabushi_bot/fabushi",
                    base.trim_end_matches('/')
                ))
            }),
        )),
        _ => None,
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
