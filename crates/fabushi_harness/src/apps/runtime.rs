//! Portable `fabushi.host.v1` JSON-RPC bridge dispatcher, capability attenuation,
//! contribution activation, and `fabushi-app://` URI serving.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};

use super::installer::{
    AppSlot, FabushiAppInstaller, InstalledAppRecord, InstalledAppStatus, InstallerError,
    VerifiedAsset,
};
use super::manifest::{
    AppPlatform, FABUSHI_APP_URI_SCHEME, FABUSHI_HOST_API_VERSION, FABUSHI_HOST_PROTOCOL_V1,
    default_host_capabilities,
};
pub use super::runtime_auth_payments::{
    CANONICAL_AUTH_SCOPES, HIGH_RISK_AUTH_SCOPES, HostAuthPaymentDelegate, HostDelegateError,
    canonical_payment_approval_params, canonical_scope_approval_params,
};
use super::runtime_handlers::require_cap;
pub use super::runtime_types::*;
use super::runtime_udp_pool::{LoopbackUdpPairPool, UdpPayloadStore};
use super::sync_store::{AppStorageStore, StorageNamespace};
use super::wasm_runtime::{WasmLogicRuntime, WasmiModuleCache};
use crate::security::approval::{
    ApprovalLedger, sanitize_tool_arguments, tool_arguments_need_sanitization,
};
use crate::security::capability::{CapabilityError, CapabilityToken, SubagentCapabilityRequest};
use crate::security::http_client::SafeHttpClient;
use crate::security::udp_egress::UdpEgressSocketPool;
use crate::skills::{FabushiSkillsManager, scan_skill_content};
use crate::tools::catalog::{FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource};
use crate::vault::KeyringBackend;
use crate::workflows::DurableWorkflow;

const MAX_APP_CAPABILITY_CACHE_ENTRIES: usize = 512;

#[derive(Debug, Clone)]
struct CachedAppCapability {
    version: String,
    status: InstalledAppStatus,
    active_slot: AppSlot,
    granted_capabilities: Vec<String>,
    token: Arc<CapabilityToken>,
}

/// Zero-allocation read-only scan returning `true` iff `params` contains any restricted
/// trust-claim key or exceeds the sanitization nesting limit.
pub(super) fn params_need_sanitization(params: &Value) -> bool {
    tool_arguments_need_sanitization(params)
}

/// Parses a `fabushi-app://<app_id>/<rel_path>` URI into `(app_id, rel_path)`.
pub fn parse_fabushi_app_uri(uri: &str) -> Result<(String, String), String> {
    let trimmed = uri.trim();
    let prefix = format!("{FABUSHI_APP_URI_SCHEME}://");
    let Some(rest) = trimmed.strip_prefix(&prefix) else {
        return Err(format!("URI must start with `{prefix}`"));
    };
    let clean_rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (app_id, rel_path) = match clean_rest.split_once('/') {
        Some((id, path)) => (id, path),
        None => (clean_rest, ""),
    };
    if !super::manifest::is_valid_app_id(app_id) {
        return Err(format!("invalid app id `{app_id}` in fabushi-app URI"));
    }
    Ok((app_id.to_string(), rel_path.to_string()))
}

/// Normalizes a connected Fabushi server base URL (`http://` or `https://`, without trailing `/`),
/// rejecting embedded credentials, queries, fragments, or control characters.
pub(super) fn normalize_host_server_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.host_str().is_none_or(|h| h.is_empty())
    {
        return None;
    }
    let origin = super::installer_assets::normalize_csp_connect_origin(trimmed)?;
    let clean_path = parsed.path().trim_end_matches('/');
    if clean_path.is_empty() || clean_path == "/" {
        Some(origin)
    } else {
        Some(format!("{origin}{clean_path}"))
    }
}

/// Unified `fabushi.host.v1` security-enforcing bridge runtime.
pub struct HostBridgeDispatcher {
    pub(super) installer: Arc<FabushiAppInstaller>,
    pub(super) storage: Arc<AppStorageStore>,
    pub(super) approvals: Arc<ApprovalLedger>,
    pub(super) platform: AppPlatform,
    pub(super) host_api_version: String,
    pub(super) offline_mode: Arc<AtomicBool>,
    pub(super) takeover_active: Arc<AtomicBool>,
    pub(super) root_capability: CapabilityToken,
    pub(super) tool_catalog: Option<Arc<Mutex<FabushiToolCatalog>>>,
    pub(super) skills_manager: Option<Arc<FabushiSkillsManager>>,
    pub(super) vault_backend: Option<Arc<dyn KeyringBackend>>,
    pub(super) auth_payment_delegate: RwLock<Option<Arc<dyn HostAuthPaymentDelegate>>>,
    pub(super) entitlement_store: RwLock<Option<Arc<super::entitlement_store::FabushiEntitlementStore>>>,
    pub(super) host_server_url: RwLock<Option<String>>,
    pub(super) http_client: Option<SafeHttpClient>,
    pub(super) udp_egress_pool: UdpEgressSocketPool,
    pub(super) udp_payload_store: UdpPayloadStore,
    pub(super) loopback_udp_pool: LoopbackUdpPairPool,
    pub(super) wasm_runtime: WasmLogicRuntime,
    pub(super) wasmi_cache: Arc<WasmiModuleCache>,
    pub(super) app_states: Mutex<BTreeMap<String, Value>>,
    pub(super) shell_actions: Mutex<Vec<HostShellAction>>,
    capability_cache: Mutex<HashMap<String, CachedAppCapability>>,
    capability_cache_hits: AtomicU64,
    capability_cache_misses: AtomicU64,
}

impl HostBridgeDispatcher {
    pub fn new(
        installer: Arc<FabushiAppInstaller>,
        storage: Arc<AppStorageStore>,
        platform: AppPlatform,
    ) -> Self {
        let host_caps = default_host_capabilities(platform);
        let root_capability =
            CapabilityToken::new_root(host_caps, 4, false, None, installer.apps_root());
        let entitlement_store = super::entitlement_store::FabushiEntitlementStore::open(
            installer.apps_root(),
        )
        .ok()
        .map(Arc::new);
        Self {
            installer,
            storage,
            approvals: Arc::new(ApprovalLedger::new()),
            platform,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            offline_mode: Arc::new(AtomicBool::new(false)),
            takeover_active: Arc::new(AtomicBool::new(false)),
            root_capability,
            tool_catalog: None,
            skills_manager: None,
            vault_backend: None,
            auth_payment_delegate: RwLock::new(None),
            entitlement_store: RwLock::new(entitlement_store),
            host_server_url: RwLock::new(None),
            http_client: SafeHttpClient::default_pooled().ok().cloned(),
            udp_egress_pool: UdpEgressSocketPool::new(),
            udp_payload_store: UdpPayloadStore::new(),
            loopback_udp_pool: LoopbackUdpPairPool::new(),
            wasm_runtime: WasmLogicRuntime::default(),
            wasmi_cache: Arc::new(WasmiModuleCache::new()),
            app_states: Mutex::new(BTreeMap::new()),
            shell_actions: Mutex::new(Vec::new()),
            capability_cache: Mutex::new(HashMap::new()),
            capability_cache_hits: AtomicU64::new(0),
            capability_cache_misses: AtomicU64::new(0),
        }
    }

    pub fn with_tool_catalog(mut self, catalog: Arc<Mutex<FabushiToolCatalog>>) -> Self {
        self.tool_catalog = Some(catalog);
        self
    }

    pub fn with_skills_manager(mut self, skills: Arc<FabushiSkillsManager>) -> Self {
        self.skills_manager = Some(skills);
        self
    }

    /// Attaches a real keyring backend (e.g. `OsKeyringProvider::new()` in production).
    pub fn with_vault_backend(mut self, backend: Arc<dyn KeyringBackend>) -> Self {
        self.vault_backend = Some(backend);
        self
    }

    /// Attaches a real host-supplied auth & payment delegate (`auth.*` / `payments.*`).
    pub fn with_auth_payment_delegate(
        mut self,
        delegate: Arc<dyn HostAuthPaymentDelegate>,
    ) -> Self {
        *self.auth_payment_delegate.get_mut() = Some(delegate);
        self
    }

    /// Installs, replaces, or clears (`None` -> fail-closed) the live auth & payment delegate.
    pub fn set_auth_payment_delegate(&self, delegate: Option<Arc<dyn HostAuthPaymentDelegate>>) {
        *self.auth_payment_delegate.write() = delegate;
    }

    /// Returns `true` when an auth & payment delegate is currently attached.
    pub fn has_auth_payment_delegate(&self) -> bool {
        self.auth_payment_delegate.read().is_some()
    }

    /// Installs or replaces the verified offline entitlement lease store.
    pub fn set_entitlement_store(
        &self,
        store: Option<Arc<super::entitlement_store::FabushiEntitlementStore>>,
    ) {
        *self.entitlement_store.write() = store;
    }

    /// Returns the attached offline entitlement lease store, if configured.
    pub fn get_entitlement_store(
        &self,
    ) -> Option<Arc<super::entitlement_store::FabushiEntitlementStore>> {
        self.entitlement_store.read().clone()
    }

    /// Configures the connected Fabushi server base URL exposed to `.fapp` MiniApps via
    /// `host.getContext` (`serverBaseUrl`) and appended to dynamic `fabushi-app://` CSP `connect-src`.
    pub fn set_host_server_url(&self, url: Option<String>) {
        let normalized = url.and_then(|raw| normalize_host_server_base_url(&raw));
        *self.host_server_url.write() = normalized;
    }

    /// Builder variant of [`Self::set_host_server_url`].
    pub fn with_host_server_url(mut self, url: impl Into<String>) -> Self {
        *self.host_server_url.get_mut() = normalize_host_server_base_url(&url.into());
        self
    }

    /// Returns the normalized connected Fabushi server base URL (without trailing `/`), if set.
    pub fn host_server_url(&self) -> Option<String> {
        self.host_server_url.read().clone()
    }

    pub(super) fn get_auth_payment_delegate(&self) -> Option<Arc<dyn HostAuthPaymentDelegate>> {
        self.auth_payment_delegate.read().clone()
    }

    pub fn with_approvals(mut self, approvals: Arc<ApprovalLedger>) -> Self {
        self.approvals = approvals;
        self
    }

    pub fn with_root_capability(mut self, token: CapabilityToken) -> Self {
        self.root_capability = token;
        self.capability_cache.get_mut().clear();
        self
    }

    pub fn set_offline_mode(&self, offline: bool) {
        self.offline_mode.store(offline, Ordering::Relaxed);
    }

    pub fn is_offline_mode(&self) -> bool {
        self.offline_mode.load(Ordering::Relaxed)
    }

    pub fn set_takeover_active(&self, active: bool) {
        self.takeover_active.store(active, Ordering::Relaxed);
    }

    pub fn wasm_runtime(&self) -> &WasmLogicRuntime {
        &self.wasm_runtime
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    /// Returns `(hits, misses)` counters for the per-app attenuated capability token cache.
    pub fn capability_cache_stats(&self) -> (u64, u64) {
        (
            self.capability_cache_hits.load(Ordering::Relaxed),
            self.capability_cache_misses.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(super) fn loopback_udp_pool_binds(&self) -> u64 {
        self.loopback_udp_pool.pairs_bound_count()
    }

    #[cfg(test)]
    pub(super) fn udp_payload_store_stats(&self) -> (usize, usize) {
        self.udp_payload_store.stats()
    }

    /// Grants a single-use value-bound approval for a high-risk `fabushi.host.v1` RPC call.
    pub fn approve_once_rpc(&self, app_id: &str, method: &str, params: &Value) -> String {
        let canonical = Self::canonicalize_approval_params_for_method(method, params);
        self.approvals
            .grant_once(&format!("fapp:{app_id}"), method, &canonical)
    }

    /// Derives (or reuses from cache) a strictly attenuated `Arc<CapabilityToken>` scoped to
    /// `record`, recomputing automatically whenever `(version, status, active_slot,
    /// granted_capabilities)` or root cancellation/identity changes.
    pub(super) fn derive_app_capability_token_arc(
        &self,
        record: &InstalledAppRecord,
    ) -> Result<Arc<CapabilityToken>, CapabilityError> {
        if self.root_capability.is_cancelled() {
            return Err(CapabilityError::ParentCancelled);
        }
        let root_token_id = self.root_capability.token_id();
        {
            let cache = self.capability_cache.lock();
            if let Some(entry) = cache.get(&record.app_id)
                && entry.version == record.version
                && entry.status == record.status
                && entry.active_slot == record.active_slot
                && entry.granted_capabilities == record.granted_capabilities
                && entry.token.parent_token_id() == Some(root_token_id)
                && !entry.token.is_cancelled()
            {
                self.capability_cache_hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Arc::clone(&entry.token));
            }
        }

        self.capability_cache_misses.fetch_add(1, Ordering::Relaxed);
        let requested_toolsets: BTreeSet<String> = record
            .granted_capabilities
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let req = SubagentCapabilityRequest {
            requested_toolsets: Some(requested_toolsets),
            requested_max_depth: Some(1),
            requested_caller_is_admin: Some(false),
            requested_chat_ids: None,
            requested_workspace_root: Some(self.installer.app_data_dir(&record.app_id)),
        };
        let token = Arc::new(self.root_capability.derive_child(&req)?);
        {
            let mut cache = self.capability_cache.lock();
            if cache.len() >= MAX_APP_CAPABILITY_CACHE_ENTRIES
                && !cache.contains_key(&record.app_id)
            {
                cache.clear();
            }
            cache.insert(
                record.app_id.clone(),
                CachedAppCapability {
                    version: record.version.clone(),
                    status: record.status,
                    active_slot: record.active_slot,
                    granted_capabilities: record.granted_capabilities.clone(),
                    token: Arc::clone(&token),
                },
            );
        }
        Ok(token)
    }

    /// Derives a strictly attenuated [`CapabilityToken`] scoped to a single installed app's
    /// granted capabilities and `data/` directory (`child = host_root ∩ app_granted`).
    pub fn derive_app_capability_token(
        &self,
        record: &InstalledAppRecord,
    ) -> Result<CapabilityToken, CapabilityError> {
        self.derive_app_capability_token_arc(record)
            .map(|tok| (*tok).clone())
    }

    /// Resolves a `fabushi-app://<app_id>/<rel_path>` URI into constant-time verified offline bytes,
    /// serving bundled offline Three.js r180 vendor modules (`/vendor/three@0.180.0/*`) for active
    /// installed apps and enriching `csp_header` with the host's connected `host_server_url` origin.
    pub fn resolve_app_uri(&self, uri: &str) -> Result<VerifiedAsset, InstallerError> {
        let (app_id, rel_path) =
            parse_fabushi_app_uri(uri).map_err(|reason| InstallerError::InvalidAssetPath {
                rel_path: uri.to_string(),
                reason,
            })?;
        let mut asset = match self.installer.resolve_verified_asset(&app_id, &rel_path) {
            Ok(asset) => asset,
            Err(InstallerError::AssetNotFound { .. }) => {
                let clean = rel_path.trim().trim_start_matches('/');
                let vendor_prefix = format!(
                    "{}/",
                    crate::scenes::vendor::THREE_R180_VENDOR_PREFIX.trim_start_matches('/')
                );
                if let Some(vendor_rel) = clean.strip_prefix(&vendor_prefix)
                    && let Some(bytes) =
                        crate::scenes::vendor::resolve_vendor_three_asset(vendor_rel)
                {
                    let rec = self
                        .installer
                        .get_installed_arc(&app_id)
                        .ok_or_else(|| InstallerError::AppNotFound {
                            app_id: app_id.clone(),
                        })?;
                    if rec.status != InstalledAppStatus::Active {
                        return Err(InstallerError::AppQuarantined {
                            app_id,
                            status: rec.status,
                            reason: rec
                                .quarantine_reason
                                .clone()
                                .unwrap_or_else(|| "app is not active".to_string()),
                        });
                    }
                    let extra_origins: Vec<String> = self.host_server_url().into_iter().collect();
                    return Ok(VerifiedAsset {
                        app_id,
                        rel_path: format!("{vendor_prefix}{vendor_rel}"),
                        mime_type: "application/javascript; charset=utf-8".to_string(),
                        csp_header:
                            super::installer_assets::build_strict_csp_with_extra_connect_origins(
                                &rec.manifest,
                                &extra_origins,
                            ),
                        bytes: bytes.to_vec(),
                        sha256: super::package::sha256_hex(bytes),
                    });
                }
                return Err(InstallerError::AssetNotFound { app_id, rel_path });
            }
            Err(err) => return Err(err),
        };
        if let Some(server_url) = self.host_server_url() {
            if let Some(rec) = self.installer.get_installed_arc(&app_id) {
                asset.csp_header =
                    super::installer_assets::build_strict_csp_with_extra_connect_origins(
                        &rec.manifest,
                        &[server_url],
                    );
            }
        }
        Ok(asset)
    }

    /// Drains host-shell UI/chat/workflow actions emitted by `.fapp` RPC calls.
    pub fn drain_shell_actions(&self) -> Vec<HostShellAction> {
        std::mem::take(&mut *self.shell_actions.lock())
    }

    /// Drains only host-shell UI/chat/workflow actions emitted by `app_id`, preserving
    /// queued actions for all other apps in their original FIFO order.
    pub fn drain_shell_actions_for_app(&self, app_id: &str) -> Vec<HostShellAction> {
        let mut guard = self.shell_actions.lock();
        if !guard.iter().any(|action| action.app_id == app_id) {
            return Vec::new();
        }
        let mut matched = Vec::new();
        let mut remaining = Vec::with_capacity(guard.len());
        for action in guard.drain(..) {
            if action.app_id == app_id {
                matched.push(action);
            } else {
                remaining.push(action);
            }
        }
        *guard = remaining;
        matched
    }

    /// Reads the latest `ai.emitState` snapshot published by `app_id`.
    pub fn latest_app_state(&self, app_id: &str) -> Option<Value> {
        self.app_states.lock().get(app_id).cloned()
    }

    /// Activates an installed app's declared AI tools, bundled skills, and `DurableWorkflow` definitions.
    pub fn activate_app_contributions(
        &self,
        app_id: &str,
    ) -> Result<(AppActivationSummary, Vec<DurableWorkflow>), InstallerError> {
        let rec = self
            .installer
            .get_installed_arc(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        if rec.status != InstalledAppStatus::Active {
            return Err(InstallerError::AppQuarantined {
                app_id: app_id.to_string(),
                status: rec.status,
                reason: rec
                    .quarantine_reason
                    .clone()
                    .unwrap_or_else(|| "app is not active".to_string()),
            });
        }

        let mut summary = AppActivationSummary {
            app_id: app_id.to_string(),
            ..AppActivationSummary::default()
        };

        if let Some(catalog_arc) = &self.tool_catalog {
            let mut catalog = catalog_arc.lock();
            for tool in &rec.manifest.contributions.ai_tools {
                let namespaced = format!("app.{}.{}", rec.slug, tool.name);
                let def = ToolDefinition {
                    name: namespaced.clone(),
                    short_summary: tool.description.clone(),
                    description: tool.description.clone(),
                    parameters_schema: if tool.input_schema.is_object() {
                        tool.input_schema.clone()
                    } else {
                        json!({ "type": "object" })
                    },
                    tags: vec!["fapp".to_string(), rec.slug.clone(), rec.app_id.clone()],
                    tier: ToolExposureTier::Deferred,
                    source: ToolSource::Mcp {
                        server_id: format!("fapp:{app_id}"),
                    },
                    concurrency_safe: !tool.requires_approval,
                };
                if catalog.register(def).is_ok() {
                    summary.registered_tools.push(namespaced);
                }
            }
        }

        for skill in &rec.manifest.contributions.skills {
            let asset = self.installer.resolve_verified_asset_arc(app_id, &skill.path)?;
            let text = String::from_utf8_lossy(&asset.bytes);
            let report = scan_skill_content(&text);
            if let Some(skills_mgr) = &self.skills_manager {
                let scoped_slug = format!("app-{}-{}", rec.slug, skill.slug);
                let _ = skills_mgr.propose_skill_write(
                    &scoped_slug,
                    &text,
                    format!("fapp:{app_id}"),
                    "bundled .fapp skill activation",
                );
            }
            summary.scanned_skills.insert(skill.slug.clone(), report);
        }

        let mut workflows = Vec::new();
        for wf in &rec.manifest.contributions.workflows {
            let asset = self.installer.resolve_verified_asset_arc(app_id, &wf.path)?;
            let parsed: DurableWorkflow = serde_json::from_slice(&asset.bytes)?;
            summary.loaded_workflows.push(parsed.workflow_id.clone());
            workflows.push(parsed);
        }

        Ok((summary, workflows))
    }

    /// Dispatches a raw JSON `Value` request strictly bound to `bound_app_id`, eliminating
    /// redundant `Value -> String -> HostBridgeRequest` re-serialization on loopback HTTP bridges.
    pub async fn dispatch_bound_value(
        &self,
        bound_app_id: &str,
        req_val: Value,
    ) -> HostBridgeResponse {
        match super::runtime_udp_pool::parse_bound_bridge_request(bound_app_id, req_val) {
            Ok(req) => self.dispatch(&req).await,
            Err(resp) => resp,
        }
    }

    async fn dispatch_storage(
        &self,
        req: &HostBridgeRequest,
        ns: StorageNamespace,
        params: &Value,
    ) -> HostBridgeResponse {
        if tokio::runtime::Handle::try_current().is_err() {
            return self.handle_storage(req, ns, params);
        }
        super::runtime_udp_pool::handle_storage_rpc_blocking(
            Arc::clone(&self.storage),
            req,
            ns,
            params,
        )
        .await
    }

    /// Dispatches a single `fabushi.host.v1` JSON-RPC request with deny-by-default security enforcement.
    pub async fn dispatch(&self, req: &HostBridgeRequest) -> HostBridgeResponse {
        if req.protocol != FABUSHI_HOST_PROTOCOL_V1 || req.id.trim().is_empty() {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                "protocol must be `fabushi.host.v1` with a non-empty request id",
                None,
            );
        }

        let Some(rec) = self.installer.get_installed_arc(&req.app_id) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                format!("app `{}` is not installed", req.app_id),
                None,
            );
        };

        if rec.status != InstalledAppStatus::Active {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_APP_QUARANTINED,
                "APP_QUARANTINED",
                rec.quarantine_reason
                    .clone()
                    .unwrap_or_else(|| format!("app `{}` is not active ({:?})", rec.app_id, rec.status)),
                Some(json!({ "status": rec.status, "canRollback": rec.previous_slot.is_some() })),
            );
        }

        let cap_token = match self.derive_app_capability_token_arc(&rec) {
            Ok(tok) => tok,
            Err(err) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_PERMISSION_DENIED,
                    "PERMISSION_DENIED",
                    format!("failed deriving attenuated app capability token: {err}"),
                    None,
                );
            }
        };

        // Strip untrusted trust-claim fields (`approveNode`, `allowedRoots`, `walletBalance`, etc.)
        // with zero-copy borrowing when read-only scan proves no restricted key or deep nesting exists.
        let sanitized_params: Cow<'_, Value> = if params_need_sanitization(&req.params) {
            Cow::Owned(sanitize_tool_arguments(&req.params).value)
        } else {
            Cow::Borrowed(&req.params)
        };

        match req.method.as_str() {
            "host.getCapabilities" => self.handle_get_capabilities(req, &rec, &cap_token),
            "host.getContext" => self.handle_get_context(req, &rec, &cap_token),
            "storage.local.get" | "storage.local.set" | "storage.local.remove" | "storage.local.keys" => {
                if let Some(err) = require_cap(req, &cap_token, "storage.local") {
                    return err;
                }
                self.dispatch_storage(req, StorageNamespace::Local, &sanitized_params)
                    .await
            }
            "storage.sync.get" | "storage.sync.set" | "storage.sync.remove" | "storage.sync.keys" => {
                if let Some(err) = require_cap(req, &cap_token, "storage.sync") {
                    return err;
                }
                self.dispatch_storage(req, StorageNamespace::Sync, &sanitized_params)
                    .await
            }
            "vault.get" | "vault.set" | "vault.delete" => {
                if let Some(err) = require_cap(req, &cap_token, "vault.secrets") {
                    return err;
                }
                self.handle_vault(req, &sanitized_params)
            }
            "net.fetch" => {
                if let Some(err) = require_cap(req, &cap_token, "net.fetch") {
                    return err;
                }
                self.handle_net_fetch(req, &rec, &sanitized_params).await
            }
            "net.udp.stagePayload"
            | "net.udp.send"
            | "net.udp.sendBatch"
            | "net.udp.loopback"
            | "net.udp.fieldBroadcast" => {
                if let Some(err) = require_cap(req, &cap_token, "net.udp") {
                    return err;
                }
                match req.method.as_str() {
                    "net.udp.stagePayload" => {
                        self.handle_net_udp_stage_payload(req, &sanitized_params)
                    }
                    "net.udp.sendBatch" => {
                        self.handle_net_udp_send_batch(req, &sanitized_params).await
                    }
                    "net.udp.loopback" => {
                        self.handle_net_udp_loopback(req, &sanitized_params).await
                    }
                    "net.udp.fieldBroadcast" => {
                        self.handle_net_udp_field_broadcast(req, &sanitized_params)
                            .await
                    }
                    _ => self.handle_net_udp_send(req, &sanitized_params).await,
                }
            }
            "ui.toast" => self.handle_ui_action(req, &cap_token, "ui.toast", &sanitized_params),
            "ui.modal" => self.handle_ui_action(req, &cap_token, "ui.modal", &sanitized_params),
            "ui.setChrome" => {
                self.handle_ui_action(req, &cap_token, "ui.chrome", &sanitized_params)
            }
            "ui.haptics" => self.handle_ui_action(req, &cap_token, "ui.haptics", &sanitized_params),
            "ui.close" => {
                self.record_shell_action(&req.app_id, "ui.close", sanitized_params.into_owned());
                HostBridgeResponse::ok(&req.id, json!({ "closed": true }))
            }
            "ui.openExternal" => {
                if let Some(err) = require_cap(req, &cap_token, "ui.openExternal") {
                    return err;
                }
                self.handle_open_external(req, &sanitized_params)
            }
            "chat.sendCard" => {
                if let Some(err) = require_cap(req, &cap_token, "chat.sendCard") {
                    return err;
                }
                self.record_shell_action(&req.app_id, "chat.sendCard", sanitized_params.into_owned());
                HostBridgeResponse::ok(&req.id, json!({ "dispatched": true }))
            }
            "chat.sendData" => {
                if let Some(err) = require_cap(req, &cap_token, "chat.sendMessage") {
                    return err;
                }
                if let Some(err) = self.require_high_risk_approval(req, "chat.sendMessage", &sanitized_params) {
                    return err;
                }
                self.record_shell_action(&req.app_id, "chat.sendData", sanitized_params.into_owned());
                HostBridgeResponse::ok(&req.id, json!({ "sent": true }))
            }
            "ai.registerTools" => {
                if let Some(err) = require_cap(req, &cap_token, "ai.tools") {
                    return err;
                }
                self.handle_ai_register_tools(req, &rec, &sanitized_params)
            }
            "ai.unregisterTools" => {
                if let Some(err) = require_cap(req, &cap_token, "ai.tools") {
                    return err;
                }
                self.handle_ai_unregister_tools(req, &rec, &sanitized_params)
            }
            "ai.emitState" => {
                if let Some(err) = require_cap(req, &cap_token, "ai.tools") {
                    return err;
                }
                let state = sanitized_params.get("state").cloned().unwrap_or(Value::Null);
                self.app_states.lock().insert(req.app_id.clone(), state);
                HostBridgeResponse::ok(&req.id, json!({ "accepted": true }))
            }
            "workflow.trigger" => {
                if let Some(err) = require_cap(req, &cap_token, "workflow.trigger") {
                    return err;
                }
                self.handle_workflow_trigger(req, &rec, &sanitized_params)
            }
            "auth.getInitData" => self.handle_auth_get_init_data(req, &rec, &cap_token).await,
            "auth.login" => {
                self.handle_auth_login(req, &cap_token, &sanitized_params)
                    .await
            }
            "auth.requestScope" => {
                self.handle_auth_request_scope(req, &cap_token, &sanitized_params)
                    .await
            }
            "auth.getScopes" => self.handle_auth_get_scopes(req, &cap_token).await,
            "payments.requestPayment" => {
                self.handle_payment_request(req, &cap_token, &sanitized_params, false)
                    .await
            }
            "payments.getOrderStatus" => {
                self.handle_payment_get_order_status(req, &cap_token, &sanitized_params)
                    .await
            }
            "payments.requestSubscription" => {
                self.handle_payment_request(req, &cap_token, &sanitized_params, true)
                    .await
            }
            "payments.getEntitlement" => {
                self.handle_payment_get_entitlement(req, &rec, &cap_token, &sanitized_params)
                    .await
            }
            _ => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_METHOD_NOT_FOUND,
                "METHOD_NOT_FOUND",
                format!("unknown bridge method `{}`", req.method),
                None,
            ),
        }
    }
}
