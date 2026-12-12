//! Layer 1 Fingerprint Browser Profile runtime & `"browser.profiles"` CRUD/lifecycle RPC handler.
//!
//! Wraps `bot_browser::FingerprintProfileManager`, `ProxyBridgeManager`, and `CefEngineHostPool`
//! into a single fail-closed runtime shared by `LiveBrowserRpcService`, CLI, Official MCP, HTTP
//! REST aliases, and Bot/AI tools. Proxy/audit/binding operations live in `profiles_ops.rs`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bot_browser::engine::engine_root_dir;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::{
    CefEngineHostPool, CreateFingerprintProfileInput, FINGERPRINT_PROFILES_DB_FILENAME,
    FingerprintProfileManager, FingerprintProfileRecord, ProxyBridgeManager,
    UpdateFingerprintProfilePatch, probe_exit_geo,
};
use browser_policy::{
    HardwareSpec, LocaleGeoSpec, ScreenGeometrySpec, WebGlSpec, list_template_summaries,
    validate_account_proxy_spec,
};
use parking_lot::RwLock;
use serde_json::{Value, json};

use super::profiles_ops::{
    DEFAULT_PROXY_PROBE_TIMEOUT_MS, enforce_caller_profile_access, is_bot_caller, map_profile_err,
    parse_optional_noise_mode, parse_optional_os_family, parse_optional_proxy_input,
    parse_optional_string_vec, parse_optional_typed, parse_optional_u16,
    parse_optional_webrtc_mode, require_profile_id,
};
pub use super::profiles_ops::{audit_report_json, redacted_profile_json};
use super::rpc::{opt_bool, opt_trimmed_str};
use super::spaces::SpaceRegistry;
use super::types::{BrowserRpcContext, BrowserRpcError};

/// Shared Layer 1 runtime holding persistent fingerprint profiles, authenticated loopback proxy
/// bridges, and optional per-profile CEF host pool.
pub struct BrowserProfilesRuntime {
    data_dir: PathBuf,
    manager: RwLock<Option<Arc<FingerprintProfileManager>>>,
    proxy_bridges: RwLock<Arc<ProxyBridgeManager>>,
    host_pool: RwLock<Option<Arc<CefEngineHostPool>>>,
}

impl BrowserProfilesRuntime {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            manager: RwLock::new(None),
            proxy_bridges: RwLock::new(Arc::new(ProxyBridgeManager::new())),
            host_pool: RwLock::new(None),
        }
    }

    pub fn set_manager(&self, manager: Arc<FingerprintProfileManager>) {
        *self.manager.write() = Some(manager);
    }

    pub fn set_proxy_bridges(&self, bridges: Arc<ProxyBridgeManager>) {
        *self.proxy_bridges.write() = bridges;
    }

    pub fn set_host_pool(&self, pool: Arc<CefEngineHostPool>) {
        *self.host_pool.write() = Some(pool);
    }

    pub fn proxy_bridges(&self) -> Arc<ProxyBridgeManager> {
        Arc::clone(&self.proxy_bridges.read())
    }

    pub fn host_pool(&self) -> Option<Arc<CefEngineHostPool>> {
        self.host_pool.read().clone()
    }

    pub fn ensure_host_pool(&self) -> Arc<CefEngineHostPool> {
        if let Some(pool) = self.host_pool.read().clone() {
            return pool;
        }
        let mut guard = self.host_pool.write();
        if let Some(ref existing) = *guard {
            return Arc::clone(existing);
        }
        let created = Arc::new(CefEngineHostPool::new(
            &self.data_dir,
            engine_root_dir(&self.data_dir),
        ));
        *guard = Some(Arc::clone(&created));
        created
    }

    /// Lazily opens `FingerprintProfileManager` via production fail-closed OS Keyring -> `0o600`
    /// file master key store (never silently degrades to in-memory keys).
    pub fn manager(&self) -> Result<Arc<FingerprintProfileManager>, BrowserRpcError> {
        if let Some(existing) = self.manager.read().clone() {
            return Ok(existing);
        }
        let mut guard = self.manager.write();
        if let Some(ref existing) = *guard {
            return Ok(Arc::clone(existing));
        }
        let opened = Arc::new(
            FingerprintProfileManager::open_default(&self.data_dir).map_err(map_profile_err)?,
        );
        *guard = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// Returns stored profile count without touching OS Keyring on empty fresh directories.
    pub fn profiles_count(&self) -> usize {
        if let Some(mgr) = self.manager.read().clone() {
            return mgr.list_profiles().map(|v| v.len()).unwrap_or(0);
        }
        if !self.data_dir.join(FINGERPRINT_PROFILES_DB_FILENAME).exists() {
            return 0;
        }
        self.manager()
            .ok()
            .and_then(|mgr| mgr.list_profiles().ok())
            .map(|v| v.len())
            .unwrap_or(0)
    }

    pub fn stop_all_bridges(&self) {
        self.proxy_bridges().stop_all();
    }

    /// Validates profile access, starts/verifies the profile's fail-closed `LocalProxyBridge`
    /// when proxied, and binds `session_id` to `profile_id` on the attached orchestrator.
    pub async fn prepare_profile_session(
        &self,
        ctx: &BrowserRpcContext,
        profile_id: &str,
        orchestrator: Option<&Arc<BotBrowserOrchestrator>>,
        session_id: &str,
    ) -> Result<FingerprintProfileRecord, BrowserRpcError> {
        let mgr = self.manager()?;
        let record = mgr.get_profile(profile_id).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;

        let bridges = self.proxy_bridges();
        if record.spec.proxy.is_proxied() {
            validate_account_proxy_spec(&record.spec.proxy).map_err(|e| {
                BrowserRpcError::PermissionDenied(format!(
                    "proxy policy refused profile '{profile_id}' ({}): {e}",
                    e.code()
                ))
            })?;
            let creds = mgr
                .resolve_proxy_credentials(profile_id)
                .map_err(map_profile_err)?;
            let remote_cfg = bridges
                .ensure_bridge(profile_id, &record.spec.proxy, creds.as_deref())
                .await
                .map_err(map_profile_err)?;
            if let Some(pool) = self.host_pool() {
                pool.set_profile_proxy(profile_id, remote_cfg);
            }
        }

        if let Some(orch) = orchestrator {
            if orch.fingerprint_profile_manager().is_none() {
                let pool = self.ensure_host_pool();
                orch.attach_fingerprint_runtime(Arc::clone(&mgr), Arc::clone(&bridges), pool);
            }
            orch.bind_session_profile(session_id, profile_id)
                .map_err(map_profile_err)?;
        }

        let _ = mgr.touch_profile_used(profile_id);
        Ok(record)
    }

    /// Dispatches all `"browser.profiles"` actions cleanly and returns strictly redacted JSON.
    pub async fn handle_rpc(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
        spaces: &SpaceRegistry,
    ) -> Result<Value, BrowserRpcError> {
        let action = opt_trimmed_str(params, &["action"])
            .unwrap_or("list")
            .to_ascii_lowercase()
            .replace('-', "_");

        match action.as_str() {
            "templates" => self.handle_templates(params),
            "list" => self.handle_list(ctx, params),
            "get" => self.handle_get(ctx, params),
            "create" => self.handle_create(params).await,
            "update" => self.handle_update(ctx, params).await,
            "delete" => self.handle_delete(ctx, params, spaces),
            "clone" => self.handle_clone(ctx, params),
            "regenerate_seed" => self.handle_regenerate_seed(ctx, params),
            "set_proxy" => self.handle_set_proxy(ctx, params).await,
            "test_proxy" => self.handle_test_proxy(ctx, params).await,
            "audit" => self.handle_audit(ctx, params).await,
            "bind_space" => self.handle_bind_space(ctx, params, spaces, true),
            "unbind_space" => self.handle_bind_space(ctx, params, spaces, false),
            "bind_bot" => self.handle_bind_bot(ctx, params, true),
            "unbind_bot" => self.handle_bind_bot(ctx, params, false),
            "export_e2ee" => self.handle_export_e2ee(ctx, params),
            "import_e2ee" => self.handle_import_e2ee(ctx, params),
            "export_cookies" | "import_cookies" => {
                let pid = require_profile_id(params)?;
                let mgr = self.manager()?;
                let rec = mgr.get_profile(pid).map_err(map_profile_err)?;
                enforce_caller_profile_access(ctx, &rec)?;
                Ok(json!({
                    "ok": false,
                    "action": action,
                    "profile_id": rec.spec.profile_id,
                    "storage_dir": rec.storage_dir.display().to_string(),
                    "reason": "Direct cookie export/import over RPC is disabled to prevent session token exfiltration; persistent CEF cookies live inside the isolated profile storage directory and E2EE sync runs strictly in-process."
                }))
            }
            other => Err(BrowserRpcError::InvalidArgument(format!(
                "unknown browser.profiles action '{other}'; expected one of: list, templates, get, create, update, delete, clone, regenerate_seed, set_proxy, test_proxy, audit, bind_space, unbind_space, bind_bot, unbind_bot, export_e2ee, import_e2ee"
            ))),
        }
    }

    fn handle_templates(&self, params: &Value) -> Result<Value, BrowserRpcError> {
        let os_filter = parse_optional_os_family(params)?;
        let templates: Vec<_> = list_template_summaries()
            .into_iter()
            .filter(|t| os_filter.is_none_or(|want| t.os_family == want))
            .collect();
        Ok(json!({
            "ok": true,
            "action": "templates",
            "count": templates.len(),
            "templates": templates,
        }))
    }

    fn handle_list(&self, ctx: &BrowserRpcContext, params: &Value) -> Result<Value, BrowserRpcError> {
        let os_filter = parse_optional_os_family(params)?;
        let bot_filter = opt_trimmed_str(params, &["bot_id", "botId"]);
        let only_bot = is_bot_caller(ctx)
            || opt_bool(params, &["only_bot_accessible", "onlyBotAccessible"])?.unwrap_or(false);
        let include_templates =
            opt_bool(params, &["include_templates", "includeTemplates"])?.unwrap_or(false);

        let mgr = self.manager()?;
        let mut records = mgr.list_profiles().map_err(map_profile_err)?;
        if only_bot {
            records.retain(|r| r.spec.bot_accessible);
        }
        if let Some(os) = os_filter {
            records.retain(|r| r.spec.os_family == os);
        }
        if let Some(bid) = bot_filter {
            records.retain(|r| r.bound_bot_ids.iter().any(|b| b == bid));
        }

        let active_bridges = self.proxy_bridges().active_profile_ids();
        let profiles: Vec<Value> = records
            .iter()
            .map(|r| {
                let bridge_live = active_bridges.iter().any(|id| id == &r.spec.profile_id);
                redacted_profile_json(r, bridge_live)
            })
            .collect();

        let mut out = json!({
            "ok": true,
            "action": "list",
            "count": profiles.len(),
            "profiles": profiles,
        });
        if include_templates {
            let templates: Vec<_> = list_template_summaries()
                .into_iter()
                .filter(|t| os_filter.is_none_or(|want| t.os_family == want))
                .collect();
            out["templates"] = serde_json::to_value(templates).unwrap_or(Value::Null);
        }
        Ok(out)
    }

    fn handle_get(&self, ctx: &BrowserRpcContext, params: &Value) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let record = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;
        let audit = mgr
            .audit_profile(pid, None, None)
            .map_err(map_profile_err)?;
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": "get",
            "profile": redacted_profile_json(&record, bridge_live),
            "audit": audit_report_json(&audit, record.last_exit_geo.as_ref()),
        }))
    }

    async fn handle_create(&self, params: &Value) -> Result<Value, BrowserRpcError> {
        let mgr = self.manager()?;
        let name = opt_trimmed_str(params, &["name", "title"]).map(str::to_string);
        let template_id =
            opt_trimmed_str(params, &["template_id", "templateId", "template"]).map(str::to_string);
        let os_family = parse_optional_os_family(params)?;
        let timezone = opt_trimmed_str(params, &["timezone", "tz"]).map(str::to_string);
        let locale = opt_trimmed_str(params, &["locale"]).map(str::to_string);
        let accept_language =
            opt_trimmed_str(params, &["accept_language", "acceptLanguage"]).map(str::to_string);
        let webrtc_mode = parse_optional_webrtc_mode(params)?;
        let notes = opt_trimmed_str(params, &["notes"]).map(str::to_string);
        let tags = parse_optional_string_vec(params, "tags")?;
        let color_hue = parse_optional_u16(params, &["color_hue", "colorHue"])?;
        let bot_accessible = opt_bool(params, &["bot_accessible", "botAccessible"])?;
        let auto_align_geo = opt_bool(
            params,
            &["auto_align_geo", "autoAlignGeo", "auto_from_proxy", "autoFromProxy"],
        )?;
        let probe_on_create =
            opt_bool(params, &["probe_exit_ip", "probeExitIp", "test_proxy"])?.unwrap_or(false);

        let (proxy, proxy_user, proxy_pass) = parse_optional_proxy_input(params)?;

        let input = CreateFingerprintProfileInput {
            name,
            template_id,
            os_family,
            notes,
            color_hue,
            proxy,
            proxy_username: proxy_user.map(|z| (*z).clone()),
            proxy_password: proxy_pass.map(|z| (*z).clone()),
            timezone,
            locale,
            accept_language,
            auto_from_proxy: auto_align_geo,
            webrtc_mode,
            tags,
            bot_accessible,
            chromium_major: None,
        };

        let mut record = mgr.create_profile(input).map_err(map_profile_err)?;
        let mut proxy_probe_warning: Option<String> = None;
        let mut audit = mgr
            .audit_profile(&record.spec.profile_id, None, None)
            .map_err(map_profile_err)?;

        if probe_on_create && record.spec.proxy.is_proxied() {
            let creds = mgr
                .resolve_proxy_credentials(&record.spec.profile_id)
                .map_err(map_profile_err)?;
            let timeout = Duration::from_millis(DEFAULT_PROXY_PROBE_TIMEOUT_MS);
            match probe_exit_geo(&record.spec.proxy, creds.as_deref(), timeout).await {
                Ok(probe) => {
                    let align = auto_align_geo.unwrap_or(record.spec.locale_geo.auto_from_proxy);
                    let (updated, fresh_audit) = mgr
                        .record_exit_geo_and_audit(
                            &record.spec.profile_id,
                            Some(probe.exit_geo),
                            Some(probe.latency_ms),
                            align,
                        )
                        .map_err(map_profile_err)?;
                    record = updated;
                    audit = fresh_audit;
                }
                Err(err) => {
                    proxy_probe_warning = Some(format!(
                        "Profile created with proxy sealed in Vault, but live exit-IP probe failed: {err}"
                    ));
                }
            }
        }

        let mut resp = json!({
            "ok": true,
            "action": "create",
            "profile": redacted_profile_json(&record, false),
            "audit": audit_report_json(&audit, record.last_exit_geo.as_ref()),
        });
        if let Some(warn) = proxy_probe_warning {
            resp["proxy_probe_warning"] = json!(warn);
        }
        Ok(resp)
    }

    async fn handle_update(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let existing = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &existing)?;

        let (proxy, proxy_user, proxy_pass) = parse_optional_proxy_input(params)?;
        let proxy_touched = proxy.is_some() || proxy_user.is_some() || proxy_pass.is_some();
        let clear_proxy_credentials =
            opt_bool(params, &["clear_proxy_credentials", "clearProxyCredentials"])?
                .unwrap_or(false);

        let patch = UpdateFingerprintProfilePatch {
            name: opt_trimmed_str(params, &["name", "title"]).map(str::to_string),
            notes: params
                .get("notes")
                .and_then(Value::as_str)
                .map(str::to_string),
            color_hue: parse_optional_u16(params, &["color_hue", "colorHue"])?,
            proxy,
            proxy_username: proxy_user.map(|z| (*z).clone()),
            proxy_password: proxy_pass.map(|z| (*z).clone()),
            clear_proxy_credentials,
            screen: parse_optional_typed::<ScreenGeometrySpec>(params, "screen")?,
            hardware: parse_optional_typed::<HardwareSpec>(params, "hardware")?,
            webgl: parse_optional_typed::<WebGlSpec>(params, "webgl")?,
            canvas_mode: parse_optional_noise_mode(params, &["canvas_mode", "canvasMode"])?,
            audio_mode: parse_optional_noise_mode(params, &["audio_mode", "audioMode"])?,
            client_rects_mode: parse_optional_noise_mode(
                params,
                &["client_rects_mode", "clientRectsMode"],
            )?,
            font_measure_noise: parse_optional_noise_mode(
                params,
                &["font_measure_noise", "fontMeasureNoise"],
            )?,
            locale_geo: parse_optional_typed::<LocaleGeoSpec>(params, "locale_geo")?,
            timezone: opt_trimmed_str(params, &["timezone", "tz"]).map(str::to_string),
            locale: opt_trimmed_str(params, &["locale"]).map(str::to_string),
            accept_language: opt_trimmed_str(params, &["accept_language", "acceptLanguage"])
                .map(str::to_string),
            auto_from_proxy: opt_bool(
                params,
                &["auto_align_geo", "autoAlignGeo", "auto_from_proxy", "autoFromProxy"],
            )?,
            webrtc_mode: parse_optional_webrtc_mode(params)?,
            tags: parse_optional_string_vec(params, "tags")?,
            bot_accessible: opt_bool(params, &["bot_accessible", "botAccessible"])?,
            e2ee_synced: opt_bool(params, &["e2ee_synced", "e2eeSynced"])?,
        };

        let record = mgr.update_profile(pid, patch).map_err(map_profile_err)?;
        if let Some(pool) = self.host_pool() {
            pool.update_profile_fingerprint(pid, &record.spec);
        }
        let bridge_live = if proxy_touched || clear_proxy_credentials {
            self.sync_live_proxy_bridge(&mgr, &record, false).await?
        } else {
            self.proxy_bridges().get_remote_proxy_config(pid).is_some()
        };
        let audit = mgr
            .audit_profile(pid, None, None)
            .map_err(map_profile_err)?;
        Ok(json!({
            "ok": true,
            "action": "update",
            "profile": redacted_profile_json(&record, bridge_live),
            "audit": audit_report_json(&audit, record.last_exit_geo.as_ref()),
        }))
    }

    fn handle_delete(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
        spaces: &SpaceRegistry,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let remove_storage =
            opt_bool(params, &["remove_storage", "removeStorage"])?.unwrap_or(false);
        let mgr = self.manager()?;
        if let Ok(existing) = mgr.get_profile(pid) {
            enforce_caller_profile_access(ctx, &existing)?;
        }
        let bridge_stopped = self.proxy_bridges().stop_bridge(pid);
        let host_stopped = self
            .host_pool()
            .is_some_and(|pool| pool.shutdown_profile(pid));
        let deleted = mgr
            .delete_profile(pid, remove_storage)
            .map_err(map_profile_err)?;
        spaces.clear_profile_bindings(pid);
        Ok(json!({
            "ok": true,
            "action": "delete",
            "profile_id": pid,
            "deleted": deleted,
            "removed_storage": remove_storage,
            "bridge_stopped": bridge_stopped,
            "host_stopped": host_stopped,
        }))
    }

    fn handle_clone(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let source_id = opt_trimmed_str(
            params,
            &["source_profile_id", "sourceProfileId", "profile_id", "profileId"],
        )
        .ok_or_else(|| {
            BrowserRpcError::InvalidArgument(
                "browser.profiles action 'clone' requires 'source_profile_id' (or 'profile_id')"
                    .to_string(),
            )
        })?;
        let new_name = opt_trimmed_str(params, &["name", "new_name"]).map(str::to_string);
        let copy_creds =
            opt_bool(params, &["copy_proxy_credentials", "copyProxyCredentials"])?.unwrap_or(false);
        let mgr = self.manager()?;
        let source = mgr.get_profile(source_id).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &source)?;
        let cloned = mgr
            .clone_profile(source_id, new_name, copy_creds)
            .map_err(map_profile_err)?;
        let audit = mgr
            .audit_profile(&cloned.spec.profile_id, None, None)
            .map_err(map_profile_err)?;
        Ok(json!({
            "ok": true,
            "action": "clone",
            "source_profile_id": source_id,
            "profile": redacted_profile_json(&cloned, false),
            "audit": audit_report_json(&audit, cloned.last_exit_geo.as_ref()),
        }))
    }

    fn handle_regenerate_seed(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let existing = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &existing)?;
        let record = mgr.regenerate_seed(pid).map_err(map_profile_err)?;
        if let Some(pool) = self.host_pool() {
            pool.update_profile_fingerprint(pid, &record.spec);
        }
        let audit = mgr
            .audit_profile(pid, None, None)
            .map_err(map_profile_err)?;
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": "regenerate_seed",
            "profile": redacted_profile_json(&record, bridge_live),
            "audit": audit_report_json(&audit, record.last_exit_geo.as_ref()),
        }))
    }
}
