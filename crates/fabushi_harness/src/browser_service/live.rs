//! Default Layer 1 [`LiveBrowserRpcService`] implementing [`FabushiBrowserRpcHandler`]
//! backed by `bot_browser` (`BotBrowserOrchestrator`, `ExtensionHub`, `PageLedgerStore`,
//! `BrowserRunEngine`, `BrowserCodeRunner`, and `RoundStatusTracker`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bot_browser::code_runner::BrowserCodeRunner;
use bot_browser::extension_backend::ExtensionBridgeBackend;
use bot_browser::extension_hub::ExtensionHub;
use bot_browser::host_facts::HostFactsCollector;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::page_ledger::PageLedgerStore;
use bot_browser::{
    BotBrowserError, CefEngineHostPool, FingerprintProfileManager, NormalizedOrigin,
    ProxyBridgeManager, validate_and_canonicalize_navigation_url, validate_navigation_dns_ips,
};
use serde_json::{Value, json};

use super::profiles::BrowserProfilesRuntime;
use super::rpc::{
    FabushiBrowserRpcHandler, parse_chrome_tab_selector, parse_spaces_params,
    sanitize_browser_rpc_params,
};
use super::spaces::SpaceRegistry;
use super::types::{
    BROWSER_RPC_VERSION, BrowserRpcContext, BrowserRpcError, BrowserSpaceAction,
    LiveBrowserRpcConfig,
};

pub(super) const NO_BROWSER_REMEDIATION: &str = "Start Fabushi Desktop (with built-in CEF enabled), attach a BotBrowserOrchestrator, or connect and share a tab via the Fabushi Chrome MV3 Extension.";

/// Single authoritative Layer 1 browser RPC service shared by HTTP `/api/v1/fabushi/rpc`,
/// Official MCP `/mcp`, and Local Desktop/Daemon IPC hosts.
pub struct LiveBrowserRpcService {
    pub(super) config: LiveBrowserRpcConfig,
    pub(super) spaces: Arc<SpaceRegistry>,
    pub(super) profiles: Arc<BrowserProfilesRuntime>,
    pub(super) extension_hub: Option<Arc<ExtensionHub>>,
    pub(super) orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    pub(super) code_runner: Arc<BrowserCodeRunner>,
}

impl LiveBrowserRpcService {
    pub fn new(config: LiveBrowserRpcConfig) -> Self {
        let profiles = Arc::new(BrowserProfilesRuntime::new(config.data_dir.clone()));
        let spaces = Arc::new(SpaceRegistry::open(
            config.data_dir.clone(),
            config.browser_instance_id.clone(),
        ));
        Self {
            config,
            spaces,
            profiles,
            extension_hub: None,
            orchestrator: None,
            code_runner: Arc::new(BrowserCodeRunner::new()),
        }
    }

    pub fn with_extension_hub(mut self, hub: Arc<ExtensionHub>) -> Self {
        self.extension_hub = Some(hub);
        self
    }

    pub fn with_orchestrator(mut self, orchestrator: Arc<BotBrowserOrchestrator>) -> Self {
        if let Some(mgr) = orchestrator.fingerprint_profile_manager() {
            self.profiles.set_manager(mgr);
        }
        if let Some(bridges) = orchestrator.proxy_bridge_manager() {
            self.profiles.set_proxy_bridges(bridges);
        }
        if let Some(pool) = orchestrator.cef_host_pool() {
            self.profiles.set_host_pool(pool);
        }
        self.orchestrator = Some(orchestrator);
        self
    }

    pub fn with_fingerprint_profile_manager(
        self,
        manager: Arc<FingerprintProfileManager>,
    ) -> Self {
        self.profiles.set_manager(manager);
        self
    }

    pub fn with_proxy_bridge_manager(self, bridges: Arc<ProxyBridgeManager>) -> Self {
        self.profiles.set_proxy_bridges(bridges);
        self
    }

    pub fn with_cef_host_pool(self, pool: Arc<CefEngineHostPool>) -> Self {
        self.profiles.set_host_pool(pool);
        self
    }

    pub fn with_code_runner(mut self, runner: Arc<BrowserCodeRunner>) -> Self {
        self.code_runner = runner;
        self
    }

    pub fn with_default_member_id(mut self, member_id: impl Into<String>) -> Self {
        self.config = self.config.with_default_member_id(member_id);
        self
    }

    pub fn config(&self) -> &LiveBrowserRpcConfig {
        &self.config
    }

    pub fn ledger_store(&self) -> &Arc<PageLedgerStore> {
        self.spaces.ledger_store()
    }

    pub fn profiles_runtime(&self) -> &Arc<BrowserProfilesRuntime> {
        &self.profiles
    }

    pub fn extension_hub(&self) -> Option<&Arc<ExtensionHub>> {
        self.extension_hub.as_ref()
    }

    pub fn orchestrator(&self) -> Option<&Arc<BotBrowserOrchestrator>> {
        self.orchestrator.as_ref()
    }

    pub(super) fn effective_member<'a>(&'a self, ctx: &'a BrowserRpcContext) -> &'a str {
        ctx.effective_member_id(&self.config.default_member_id)
    }

    pub(super) fn map_bot_error(err: BotBrowserError) -> BrowserRpcError {
        match err {
            BotBrowserError::Unavailable(msg) => BrowserRpcError::unavailable(
                msg,
                "Ensure Node.js (>=18) is installed on PATH and either Fabushi CEF or the Chrome MV3 extension is connected.",
            ),
            BotBrowserError::SidecarStartFailed(msg) => {
                BrowserRpcError::unavailable(msg, NO_BROWSER_REMEDIATION)
            }
            BotBrowserError::SidecarTimeout { method, timeout_ms } => BrowserRpcError::Timeout(
                format!("browser operation '{method}' timed out after {timeout_ms}ms"),
            ),
            BotBrowserError::OriginDenied { code, reason } => {
                BrowserRpcError::PermissionDenied(format!("origin denied ({code}): {reason}"))
            }
            BotBrowserError::PermissionDenied(msg) => BrowserRpcError::PermissionDenied(msg),
            BotBrowserError::ScriptValidation(msg) | BotBrowserError::InvalidOrigin(msg) => {
                BrowserRpcError::InvalidArgument(msg)
            }
            BotBrowserError::ControlCancelled(msg) => BrowserRpcError::Conflict(msg),
            BotBrowserError::DialogBlocked {
                dialog_type,
                message,
            } => BrowserRpcError::Conflict(format!(
                "page blocked by active JS {dialog_type} dialog: {message}"
            )),
            BotBrowserError::Cdp(msg) => BrowserRpcError::unavailable(
                msg,
                "Verify the target CEF tab or Chrome extension session is connected and retry.",
            ),
            other => BrowserRpcError::Internal(other.to_string()),
        }
    }

    fn origin_matches_block_rule(origin: &NormalizedOrigin, rule: &str) -> bool {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.eq_ignore_ascii_case(origin.as_str()) {
            return true;
        }
        let host = origin.host().to_ascii_lowercase();
        let rule_lower = trimmed.to_ascii_lowercase();
        if let Some(base) = rule_lower.strip_prefix("*.") {
            return host.len() > base.len() + 1
                && host.ends_with(base)
                && host.as_bytes()[host.len() - base.len() - 1] == b'.';
        }
        host == rule_lower
    }

    pub(super) async fn validate_public_url(
        &self,
        raw_url: &str,
        member_id: &str,
    ) -> Result<String, BrowserRpcError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(BrowserRpcError::InvalidArgument(
                "navigation URL cannot be empty".to_string(),
            ));
        }
        if trimmed.eq_ignore_ascii_case("about:blank") {
            return Err(BrowserRpcError::PermissionDenied(
                "only public HTTP(S) destinations are permitted via browser RPC".to_string(),
            ));
        }
        let (canonical_url, maybe_origin) =
            validate_and_canonicalize_navigation_url(trimmed, None, &[])
                .map_err(Self::map_bot_error)?;
        let origin = maybe_origin.ok_or_else(|| {
            BrowserRpcError::PermissionDenied(
                "navigation URL must resolve to a valid HTTP(S) origin".to_string(),
            )
        })?;
        if let Some(hub) = &self.extension_hub {
            let policy = hub.policy_for_member(member_id);
            if policy
                .blocked_origins
                .iter()
                .any(|rule| Self::origin_matches_block_rule(&origin, rule))
            {
                return Err(BrowserRpcError::PermissionDenied(format!(
                    "origin '{}' is blocked by user policy",
                    origin.as_str()
                )));
            }
        }
        validate_navigation_dns_ips(&canonical_url, None)
            .await
            .map_err(Self::map_bot_error)?;
        Ok(canonical_url)
    }

    /// Resolves an active Chrome Extension backend when a target explicitly addresses a
    /// `chrome:...` tab OR when CEF is absent and the member has a connected shared Chrome tab.
    pub(super) fn resolve_extension_backend(
        &self,
        member_id: &str,
        tab_id: Option<&str>,
        session_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Option<ExtensionBridgeBackend>, BrowserRpcError> {
        let Some(hub) = &self.extension_hub else {
            return Ok(None);
        };
        let mut backend = if let Some(raw_tab) = tab_id {
            if let Some((_tid, Some(ntid))) = parse_chrome_tab_selector(raw_tab) {
                ExtensionBridgeBackend::from_namespaced_tab(Arc::clone(hub), member_id, &ntid)
                    .map_err(Self::map_bot_error)?
            } else if let Some((tid, None)) = parse_chrome_tab_selector(raw_tab) {
                let status = hub.member_status(member_id);
                let sid = session_id
                    .map(str::to_string)
                    .or_else(|| {
                        status
                            .shared_tabs
                            .iter()
                            .find(|t| t.tab.tab_id == tid)
                            .map(|t| t.session_id.clone())
                    })
                    .or_else(|| status.sessions.first().map(|s| s.session_id.clone()));
                let Some(resolved_sid) = sid else {
                    return Ok(None);
                };
                ExtensionBridgeBackend::new(Arc::clone(hub), member_id, resolved_sid, tid)
            } else {
                return Ok(None);
            }
        } else {
            let shared = hub.list_shared_tabs_for_member(member_id);
            let Some(chosen) = shared.iter().find(|t| t.tab.active).or(shared.first()) else {
                return Ok(None);
            };
            ExtensionBridgeBackend::from_namespaced_tab(
                Arc::clone(hub),
                member_id,
                &chosen.namespaced_tab_id,
            )
            .map_err(Self::map_bot_error)?
        };

        if let Some(ms) = timeout_ms {
            backend = backend.with_command_timeout(Duration::from_millis(ms));
        }
        let facts = Arc::new(HostFactsCollector::new(
            format!("rpc-{member_id}"),
            backend.session_id().to_string(),
        ));
        backend.set_host_facts(Some(facts));
        Ok(Some(backend))
    }

    async fn handle_status(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let member_id = self.effective_member(ctx);
        let requested_tab = params
            .get("tab_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let ext_status = self
            .extension_hub
            .as_ref()
            .map(|hub| hub.member_status(member_id));
        let ext_connected = ext_status.as_ref().is_some_and(|s| s.connected);
        let shared_tabs = ext_status
            .as_ref()
            .map(|s| s.shared_tabs.clone())
            .unwrap_or_default();
        let cef_sessions = match &self.orchestrator {
            Some(orch) => orch.active_session_ids().await,
            None => Vec::new(),
        };
        let cef_available = self.orchestrator.is_some();
        let (spaces, active_space_id) = self.spaces.list_spaces();
        let active_profile_id = self.spaces.active_space_profile_id();
        let profiles_count = self.profiles.profiles_count();
        let round_status_line = self.spaces.format_round_status_line(None);

        let backend_mode = match (cef_available, ext_connected) {
            (true, true) => "cef+extension",
            (true, false) => "cef_only",
            (false, true) => "extension_only",
            (false, false) => "unavailable",
        };
        let remediation = if !cef_available && !ext_connected {
            Some(NO_BROWSER_REMEDIATION)
        } else {
            None
        };

        Ok(json!({
            "ok": true,
            "version": BROWSER_RPC_VERSION,
            "member_id": member_id,
            "backend": backend_mode,
            "cef_available": cef_available,
            "cef_active_sessions": cef_sessions,
            "connected": ext_connected,
            "shared_tabs": shared_tabs,
            "extension": ext_status,
            "spaces": spaces,
            "active_space_id": active_space_id,
            "active_profile_id": active_profile_id,
            "profiles_count": profiles_count,
            "requested_tab_id": requested_tab,
            "round_status_line": round_status_line,
            "remediation": remediation,
        }))
    }

    async fn handle_spaces(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_spaces_params(params)?;
        let member_id = self.effective_member(ctx);

        match parsed.action {
            BrowserSpaceAction::List => {
                let (spaces, active_space_id) = self.spaces.list_spaces();
                let round_status_line = self.spaces.format_round_status_line(None);
                Ok(json!({
                    "ok": true,
                    "action": "list",
                    "spaces": spaces,
                    "active_space_id": active_space_id,
                    "cef_available": self.orchestrator.is_some(),
                    "round_status_line": round_status_line,
                }))
            }
            BrowserSpaceAction::Create => {
                if let Some(ref pid) = parsed.profile_id {
                    let mgr = self.profiles.manager()?;
                    let rec = mgr
                        .get_profile(pid)
                        .map_err(super::profiles_ops::map_profile_err)?;
                    if matches!(
                        ctx.caller_scope.trim().to_ascii_lowercase().as_str(),
                        "bot" | "agent" | "subagent" | "hermes"
                    ) && !rec.spec.bot_accessible
                    {
                        return Err(BrowserRpcError::PermissionDenied(format!(
                            "fingerprint profile '{pid}' has bot_accessible=false and cannot be bound by bots"
                        )));
                    }
                }
                let created = self.spaces.create_space_with_profile(
                    parsed.name,
                    None,
                    parsed.profile_id.clone(),
                )?;
                if let Some(ref pid) = parsed.profile_id {
                    if let Ok(mgr) = self.profiles.manager() {
                        let _ = mgr.bind_space(pid, &created.space_id);
                    }
                }
                let mut navigation_note: Option<String> = None;
                if let Some(raw_url) = parsed.url.as_deref() {
                    let canonical = self.validate_public_url(raw_url, member_id).await?;
                    if let Some(orch) = &self.orchestrator {
                        let session_id = self
                            .spaces
                            .resolve_orchestrator_session_id(Some(created.numeric_id), Some("p1"));
                        if let Some(ref pid) = parsed.profile_id {
                            self.profiles
                                .prepare_profile_session(ctx, pid, Some(orch), &session_id)
                                .await?;
                        }
                        orch.browser_navigate(&session_id, &canonical)
                            .await
                            .map_err(Self::map_bot_error)?;
                    } else {
                        navigation_note = Some(format!(
                            "TaskSpace created in PageLedgerStore without an attached CEF engine; initial URL '{canonical}' was validated but not loaded. {NO_BROWSER_REMEDIATION}"
                        ));
                    }
                }
                let (spaces, active_space_id) = self.spaces.list_spaces();
                let round_status_line = self
                    .spaces
                    .format_round_status_line(Some(created.numeric_id));
                Ok(json!({
                    "ok": true,
                    "action": "create",
                    "space": created,
                    "spaces": spaces,
                    "active_space_id": active_space_id,
                    "cef_available": self.orchestrator.is_some(),
                    "note": navigation_note,
                    "round_status_line": round_status_line,
                }))
            }
            BrowserSpaceAction::Claim => {
                let sid = parsed.space_id.expect("validated by parse_spaces_params");
                let space = self.spaces.claim_space(sid)?;
                let round_status_line = self.spaces.format_round_status_line(Some(sid));
                Ok(json!({
                    "ok": true,
                    "action": "claim",
                    "space": space,
                    "round_status_line": round_status_line,
                }))
            }
            BrowserSpaceAction::HandOff => {
                let sid = parsed.space_id.expect("validated by parse_spaces_params");
                let space = self.spaces.transition_to_user_control(sid, "user")?;
                let round_status_line = self.spaces.format_round_status_line(Some(sid));
                Ok(json!({
                    "ok": true,
                    "action": "hand_off",
                    "space": space,
                    "round_status_line": round_status_line,
                }))
            }
            BrowserSpaceAction::TakeOver => {
                let sid = parsed.space_id.expect("validated by parse_spaces_params");
                let space = self.spaces.transition_to_user_control(sid, "user")?;
                let round_status_line = self.spaces.format_round_status_line(Some(sid));
                Ok(json!({
                    "ok": true,
                    "action": "take_over",
                    "space": space,
                    "round_status_line": round_status_line,
                }))
            }
            BrowserSpaceAction::Finish => {
                let sid = parsed.space_id.expect("validated by parse_spaces_params");
                let (space, finish_plan) = self.spaces.finish_space(sid, parsed.keep)?;
                let mut closed_cef_sessions = 0usize;
                if let Some(orch) = &self.orchestrator {
                    for target_id in &finish_plan.close_targets {
                        if orch.close_session(target_id).await.is_ok() {
                            closed_cef_sessions += 1;
                        }
                    }
                }
                let round_status_line = self.spaces.format_round_status_line(Some(sid));
                Ok(json!({
                    "ok": true,
                    "action": "finish",
                    "keep": parsed.keep,
                    "space": space,
                    "finish_plan": finish_plan,
                    "closed_cef_sessions": closed_cef_sessions,
                    "round_status_line": round_status_line,
                }))
            }
        }
    }
}

#[async_trait]
impl FabushiBrowserRpcHandler for LiveBrowserRpcService {
    async fn handle_browser_rpc(
        &self,
        ctx: &BrowserRpcContext,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserRpcError> {
        let method_clean = method.trim();
        let safe_params = sanitize_browser_rpc_params(method_clean, &params)?;
        match method_clean {
            "browser.status" => self.handle_status(ctx, &safe_params).await,
            "browser.spaces" => self.handle_spaces(ctx, &safe_params).await,
            "browser.tabs" => self.handle_tabs(ctx, &safe_params).await,
            "browser.snapshot" => self.handle_snapshot(ctx, &safe_params).await,
            "browser.run" => self.handle_run(ctx, &safe_params).await,
            "browser.js" | "browser.code" => self.handle_js(ctx, &safe_params).await,
            "browser.profiles" => {
                self.profiles
                    .handle_rpc(ctx, &safe_params, &self.spaces)
                    .await
            }
            "browser.emergency_stop" => self.handle_emergency_stop(ctx, &safe_params).await,
            other => Err(BrowserRpcError::NotFound(format!(
                "unknown browser RPC method '{other}'"
            ))),
        }
    }
}
