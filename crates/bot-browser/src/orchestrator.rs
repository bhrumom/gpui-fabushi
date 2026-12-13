use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Child;
use tokio::sync::{Mutex, Notify, broadcast, oneshot};
use url::Url;
use uuid::Uuid;

use crate::backend::{
    ActionOutcome, BrowserSessionBackend, CdpBrowserBackend, ChromeLaunchConfig,
    discover_chrome_binary, spawn_chrome_cdp_process, validate_and_canonicalize_navigation_url,
    validate_navigation_dns_ips,
};
use crate::browser_run::BrowserRunGuard;
use crate::cdp::{
    CdpBridge, CdpTransport, FillSubmitResult, LoginFormSelectors, WsCdpTransport,
};
use crate::code_runner::{
    BrowserCodeHost, BrowserCodeRequest, BrowserCodeResult, BrowserCodeRunner,
    CodeRunnerProcessTracker, CodeRunnerTabSummary, CodeRunnerTaskSpaceInfo,
};
use crate::engine::{CefEngineHostPool, CefEngineSessionFactory};
use crate::fingerprint_profiles::FingerprintProfileManager;
use crate::host_facts::{HostFactsCollector, redact_sensitive_url};
use crate::page_ledger::PageOrigin;
use crate::proxy_bridge::ProxyBridgeManager;
use crate::round_status::{RoundSpaceState, RoundStatusPage};
use crate::sandbox::SessionSandbox;
use crate::script_app::{
    AutomationScriptApp, BrowserControlGate, CredentialVaultSecretResolver,
    DeterministicScriptRunner, ScriptReplayReport, ScriptRunOptions, WorkflowBrowserScriptOutcome,
};
use crate::session_import::BrowserProfileStore;
use crate::sidecar::ProfileNamespace;
use crate::totp::generate_totp_now;
use crate::types::{
    AssistCardPayload, AssistCardStatus, BotBrowserError, BotBrowserEvent, BrowserSnapshot,
    CredentialMeta, LocalLoginSubmission, NormalizedClickPoint, NormalizedOrigin,
    PageProtectionSignals, ReusePolicy, SemanticLocator, TakeoverReason, TaskWakeup,
};
use crate::vault::CredentialVault;

const TIMED_OUT_RESUMABLE_NOTE: &str = "上轮已超时，补填后将自动保存并续跑";
const REUSE_TIMED_OUT_NOTE: &str = "上轮已超时，确认后将自动登录并续跑";
const MAX_CACHED_CARDS: usize = 256;
const TERMINAL_CARD_TTL_MS: i64 = 30 * 60 * 1000;
const RESUMABLE_CARD_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_CONSECUTIVE_QR_ORIGIN_ERRORS: u32 = 3;

/// Configuration governing `BotBrowserOrchestrator` timeouts and storage paths.
#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    pub data_dir: PathBuf,
    pub card_wait_timeout: Duration,
    pub qr_refresh_interval: Duration,
    pub qr_max_wait: Duration,
    pub click_wait_timeout: Duration,
    /// Idle browser session timeout after which unused headless browser processes are
    /// automatically flushed and terminated to prevent background energy drain. Set to
    /// `Duration::ZERO` to disable automatic idle reaping.
    pub idle_session_ttl: Duration,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from(".bot-browser"),
            card_wait_timeout: Duration::from_secs(300),
            qr_refresh_interval: Duration::from_secs(3),
            qr_max_wait: Duration::from_secs(180),
            click_wait_timeout: Duration::from_secs(180),
            idle_session_ttl: Duration::from_secs(180),
        }
    }
}

impl OrchestratorConfig {
    /// Creates an `OrchestratorConfig` rooted at `data_dir` with production default timeouts.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            ..Self::default()
        }
    }
}

/// Pluggable factory creating per-session CDP transports (CEF 156 sidecar or Chromium CDP in production, mock in tests).
#[async_trait]
pub trait SessionTransportFactory: Send + Sync {
    async fn create_transport(
        &self,
        session_id: &str,
        data_dir: &Path,
        origin_hint: Option<&NormalizedOrigin>,
        event_tx: &broadcast::Sender<BotBrowserEvent>,
    ) -> Result<Arc<dyn CdpTransport>, BotBrowserError>;

    async fn close_transport(
        &self,
        _session_id: &str,
        _transport: Arc<dyn CdpTransport>,
    ) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

/// Production `SessionTransportFactory` using the OpenCode-architecture out-of-process CEF 156
/// browser engine when installed/configured, gracefully falling back to system Chromium/Chrome/Edge/Brave
/// headless CDP when the CEF 156 engine archive has not been downloaded yet.
pub struct PreferredBrowserSessionFactory {
    cef: CefEngineSessionFactory,
    command_timeout: Duration,
    startup_timeout: Duration,
    chrome_children: parking_lot::Mutex<HashMap<String, Child>>,
    profile_manager: parking_lot::Mutex<Option<Arc<FingerprintProfileManager>>>,
    session_profiles: parking_lot::Mutex<HashMap<String, String>>,
}

impl Default for PreferredBrowserSessionFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl PreferredBrowserSessionFactory {
    pub fn new() -> Self {
        Self {
            cef: CefEngineSessionFactory::new(),
            command_timeout: Duration::from_secs(15),
            startup_timeout: Duration::from_secs(15),
            chrome_children: parking_lot::Mutex::new(HashMap::new()),
            profile_manager: parking_lot::Mutex::new(None),
            session_profiles: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    pub fn with_cef_host(host: Arc<crate::engine::CefEngineHost>) -> Self {
        Self {
            cef: CefEngineSessionFactory::with_shared_host(host),
            command_timeout: Duration::from_secs(15),
            startup_timeout: Duration::from_secs(15),
            chrome_children: parking_lot::Mutex::new(HashMap::new()),
            profile_manager: parking_lot::Mutex::new(None),
            session_profiles: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    pub fn set_profile_runtime(
        &self,
        host_pool: Arc<CefEngineHostPool>,
        profile_manager: Arc<FingerprintProfileManager>,
        proxy_bridge_manager: Arc<ProxyBridgeManager>,
    ) {
        *self.profile_manager.lock() = Some(Arc::clone(&profile_manager));
        self.cef
            .set_profile_runtime(host_pool, profile_manager, proxy_bridge_manager);
    }

    pub fn configure_session_profile(&self, session_id: &str, profile_id: impl Into<String>) {
        let pid = profile_id.into().trim().to_owned();
        if pid.is_empty() {
            self.unbind_session_profile(session_id);
            return;
        }
        self.session_profiles
            .lock()
            .insert(session_id.to_owned(), pid.clone());
        self.cef.configure_session_profile(session_id, pid);
    }

    pub fn unbind_session_profile(&self, session_id: &str) -> Option<String> {
        self.cef.unbind_session_profile(session_id);
        self.session_profiles.lock().remove(session_id)
    }

    pub fn active_session_profile(&self, session_id: &str) -> Option<String> {
        self.session_profiles.lock().get(session_id).cloned()
    }

    pub fn shared_cef_host(&self) -> Option<Arc<crate::engine::CefEngineHost>> {
        self.cef.shared_host()
    }
}

impl Drop for PreferredBrowserSessionFactory {
    fn drop(&mut self) {
        let mut children = self.chrome_children.lock();
        for (_, mut child) in children.drain() {
            crate::backend::terminate_chrome_child_now(&mut child);
        }
    }
}

#[async_trait]
impl SessionTransportFactory for PreferredBrowserSessionFactory {
    async fn create_transport(
        &self,
        session_id: &str,
        data_dir: &Path,
        origin_hint: Option<&NormalizedOrigin>,
        event_tx: &broadcast::Sender<BotBrowserEvent>,
    ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
        let requested_profile_id = self.session_profiles.lock().get(session_id).cloned();

        // 1. Prefer the installed OpenCode-architecture CEF 156 browser engine sidecar.
        if self.cef.is_available_for(data_dir) {
            match self
                .cef
                .create_transport(session_id, data_dir, origin_hint, event_tx)
                .await
            {
                Ok(transport) => return Ok(transport),
                Err(err) => {
                    if requested_profile_id.is_some()
                        && matches!(
                            err,
                            BotBrowserError::Unavailable(_)
                                | BotBrowserError::PermissionDenied(_)
                                | BotBrowserError::Storage(_)
                        )
                    {
                        return Err(err);
                    }
                    tracing::warn!(
                        session_id = %session_id,
                        error = %err,
                        "CEF 156 engine launch failed; trying system Chromium CDP fallback"
                    );
                }
            }
        }

        // 2. Fallback to system Chromium/Chrome/Edge/Brave CDP when CEF engine is not yet installed.
        if let Some(chrome_bin) = discover_chrome_binary() {
            let bound_profile = match (
                requested_profile_id.as_ref(),
                self.profile_manager.lock().clone(),
            ) {
                (Some(profile_id), Some(profile_mgr)) => {
                    Some(profile_mgr.get_profile(profile_id)?)
                }
                (Some(profile_id), None) => {
                    return Err(BotBrowserError::Unavailable(format!(
                        "fingerprint profile `{profile_id}` requires an active FingerprintProfileManager (refusing fail-open default Chrome profile)"
                    )));
                }
                (None, _) => None,
            };
            if let Some(ref rec) = bound_profile {
                if rec.spec.proxy.is_proxied() {
                    return Err(BotBrowserError::Unavailable(format!(
                        "proxied fingerprint profile `{}` requires the built-in CEF 156 engine for fail-closed authenticated proxy isolation",
                        rec.spec.profile_id
                    )));
                }
            }

            let user_data_dir = bound_profile
                .as_ref()
                .map(|rec| rec.storage_dir.join("chrome_profile"))
                .unwrap_or_else(|| {
                    ProfileNamespace::storage_dir_for(data_dir, session_id, origin_hint)
                        .join("chrome_profile")
                });
            let mut cfg = ChromeLaunchConfig::new(user_data_dir);
            cfg.binary_path = Some(chrome_bin);
            cfg.headless = true;
            cfg.startup_timeout = self.startup_timeout;
            cfg.command_timeout = self.command_timeout;

            let (mut child, ws_endpoint) = spawn_chrome_cdp_process(&cfg).await?;
            let transport: Arc<dyn CdpTransport> = Arc::new(WsCdpTransport::with_timeout(
                ws_endpoint,
                self.command_timeout,
            ));
            let init_bridge = CdpBridge::new(Arc::clone(&transport));
            if let Some(ref rec) = bound_profile {
                let (w, h) = rec.spec.screen.default_viewport();
                init_bridge
                    .configure_desktop_viewport_and_locale(w, h, &rec.spec.locale_geo.locale)
                    .await;
                if let Err(err) = init_bridge.apply_fingerprint_profile(&rec.spec).await {
                    crate::backend::terminate_chrome_child_now(&mut child);
                    return Err(BotBrowserError::SidecarStartFailed(format!(
                        "failed applying fingerprint profile `{}` to isolated Chromium CDP session: {err}",
                        rec.spec.profile_id
                    )));
                }
            } else {
                init_bridge
                    .configure_desktop_viewport_and_locale(1280, 800, "zh-CN")
                    .await;
            }
            let prior = self
                .chrome_children
                .lock()
                .insert(session_id.to_string(), child);
            if let Some(mut old_child) = prior {
                crate::backend::terminate_chrome_child_now(&mut old_child);
            }
            return Ok(transport);
        }

        if let Some(profile_id) = requested_profile_id {
            return Err(BotBrowserError::SidecarStartFailed(format!(
                "Fingerprint profile `{profile_id}` requires the built-in CEF 156 browser engine (download it in Browser settings) or a local Chromium binary for isolated sessions."
            )));
        }

        Err(BotBrowserError::SidecarStartFailed(
            "Built-in CEF browser engine is not installed yet (download it in the Browser tab) and no system Chromium binary was found.".to_string(),
        ))
    }

    async fn close_transport(
        &self,
        session_id: &str,
        transport: Arc<dyn CdpTransport>,
    ) -> Result<(), BotBrowserError> {
        let removed_chrome = self.chrome_children.lock().remove(session_id);
        if let Some(mut child) = removed_chrome {
            let _ = tokio::time::timeout(Duration::from_millis(250), transport.host_close()).await;
            crate::backend::terminate_chrome_child_now(&mut child);
            if tokio::time::timeout(Duration::from_secs(3), child.wait())
                .await
                .is_err()
            {
                tracing::warn!(
                    session_id,
                    phase = "chrome_close_transport",
                    "Chrome child process did not exit within 3s after kill signal"
                );
            }
            return Ok(());
        }
        self.cef.close_transport(session_id, transport).await
    }
}

/// AI-safe navigation outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserNavigateResult {
    pub session_id: String,
    pub url: String,
    pub origin: String,
}

/// AI-safe click outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserClickResult {
    pub session_id: String,
    pub clicked_selector: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

/// AI-safe non-secret typing outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTypeResult {
    pub session_id: String,
    pub chars_typed: usize,
    pub submitted: bool,
}

/// AI-safe credential metadata listing for the active page origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultListResult {
    pub origin: String,
    pub credentials: Vec<CredentialMeta>,
}

/// AI-safe outcome from `tool_vault_request_card` (never contains plaintext secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRequestCardResult {
    pub status: String,
    pub card_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    pub origin: String,
}

/// Local UI submission outcome returned to GPUI after saving credentials (and optionally resuming).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSubmissionOutcome {
    pub card_id: String,
    pub credential_id: String,
    pub account_hint: String,
    pub origin: String,
    pub resumed_timed_out_task: bool,
    pub auto_filled: bool,
    pub used_totp: bool,
}

/// AI-safe outcome from `tool_vault_fill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultFillResult {
    pub status: String,
    pub origin: String,
    pub credential_id: String,
    pub used_totp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
}

/// Local UI approval outcome returned to GPUI for `ReuseConfirm` cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReuseApprovalOutcome {
    pub card_id: String,
    pub credential_id: String,
    pub origin: String,
    pub approved: bool,
    pub resumed_timed_out_task: bool,
    pub auto_filled: bool,
    pub used_totp: bool,
}

/// AI-safe outcome from `tool_human_assist_qr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QrAssistResult {
    pub status: String,
    pub card_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirected_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_cookie: Option<String>,
    pub poll_attempts: u32,
}

/// AI-safe outcome from `tool_human_assist_click`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClickAssistResult {
    pub status: String,
    pub card_id: String,
    pub count: usize,
    pub dispatched_points: Vec<(f64, f64)>,
}

struct SessionState {
    bridge: Arc<CdpBridge>,
}

#[derive(Clone)]
struct LoginWaitResolution {
    credential_id: String,
    account_hint: String,
}

enum CardWaiter {
    Login(oneshot::Sender<Result<LoginWaitResolution, BotBrowserError>>),
    Reuse(oneshot::Sender<Result<bool, BotBrowserError>>),
    Click(oneshot::Sender<Result<Vec<NormalizedClickPoint>, BotBrowserError>>),
}

enum CardResumeContext {
    Login {
        selectors: LoginFormSelectors,
    },
    Reuse {
        selectors: LoginFormSelectors,
    },
    Qr {
        cancel_notify: Arc<Notify>,
    },
    Click,
}

struct ActiveCardEntry {
    payload: AssistCardPayload,
    waiter: Option<CardWaiter>,
    context: CardResumeContext,
}

/// Coordinates built-in CEF 156 / Chromium browser sessions, zero-knowledge Vault operations,
/// decoupled human-assist cards, 3s QR polling, and automatic late-submit wakeups.
pub struct BotBrowserOrchestrator {
    config: OrchestratorConfig,
    vault: Arc<CredentialVault>,
    transport_factory: Arc<dyn SessionTransportFactory>,
    preferred_factory: Option<Arc<PreferredBrowserSessionFactory>>,
    profile_manager: Arc<RwLock<Option<Arc<FingerprintProfileManager>>>>,
    proxy_bridge_manager: Arc<RwLock<Option<Arc<ProxyBridgeManager>>>>,
    host_pool: Arc<RwLock<Option<Arc<CefEngineHostPool>>>>,
    session_profiles: Arc<RwLock<HashMap<String, String>>>,
    sessions: Arc<Mutex<HashMap<String, SessionState>>>,
    /// Per-session async mutex serializing transport creation only for identical `session_id`s
    /// so spawning one browser session (up to 15s) never blocks unrelated sessions.
    session_init_locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
    /// Synchronous mirror of live session backends so late calls to `bind_session_sandbox`,
    /// `ensure_session_sandbox`, `set_origin_policy`, `allow_session_origin`, and
    /// `ensure_host_facts` propagate immediately to already-open CEF tabs and backends.
    session_backends: Arc<RwLock<HashMap<String, Arc<CdpBrowserBackend>>>>,
    cards: Arc<RwLock<HashMap<String, ActiveCardEntry>>>,
    /// Ref-counted session pins (e.g. active human takeover waits) exempt from idle reaping.
    pinned_sessions: Arc<RwLock<HashMap<String, usize>>>,
    origin_policy: Arc<RwLock<Option<browser_policy::OriginPolicyConfig>>>,
    session_allowed_origins: Arc<RwLock<HashMap<String, Vec<String>>>>,
    sandboxes: Arc<RwLock<HashMap<String, Arc<SessionSandbox>>>>,
    host_facts: Arc<RwLock<HashMap<String, Arc<HostFactsCollector>>>>,
    reaper_running: Arc<std::sync::atomic::AtomicBool>,
    reaper_notify: Arc<Notify>,
    code_runner_tracker: Arc<CodeRunnerProcessTracker>,
    event_tx: broadcast::Sender<BotBrowserEvent>,
    wakeup_tx: broadcast::Sender<TaskWakeup>,
}

impl BotBrowserOrchestrator {
    /// Creates an orchestrator backed by `PreferredBrowserSessionFactory` (OpenCode CEF 156
    /// sidecar engine with graceful system Chromium CDP fallback).
    pub fn new(config: OrchestratorConfig, vault: Arc<CredentialVault>) -> Self {
        let factory = Arc::new(PreferredBrowserSessionFactory::new());
        Self::with_preferred_factory(config, vault, factory)
    }

    /// Creates an orchestrator sharing an existing [`crate::engine::CefEngineHost`] so bot
    /// browser automation and embedded desktop views render the exact same native CEF tabs.
    pub fn with_cef_host(
        config: OrchestratorConfig,
        vault: Arc<CredentialVault>,
        cef_host: Arc<crate::engine::CefEngineHost>,
    ) -> Self {
        let factory = Arc::new(PreferredBrowserSessionFactory::with_cef_host(cef_host));
        Self::with_preferred_factory(config, vault, factory)
    }

    fn with_preferred_factory(
        config: OrchestratorConfig,
        vault: Arc<CredentialVault>,
        factory: Arc<PreferredBrowserSessionFactory>,
    ) -> Self {
        let transport_factory: Arc<dyn SessionTransportFactory> = Arc::clone(&factory) as _;
        let mut orch = Self::with_transport_factory(config, vault, transport_factory);
        orch.preferred_factory = Some(factory);
        orch
    }

    /// Creates an orchestrator with a custom `SessionTransportFactory` (e.g. mock CDP in tests).
    pub fn with_transport_factory(
        config: OrchestratorConfig,
        vault: Arc<CredentialVault>,
        transport_factory: Arc<dyn SessionTransportFactory>,
    ) -> Self {
        let (event_tx, _) = broadcast::channel(256);
        let (wakeup_tx, _) = broadcast::channel(128);
        Self {
            config,
            vault,
            transport_factory,
            preferred_factory: None,
            profile_manager: Arc::new(RwLock::new(None)),
            proxy_bridge_manager: Arc::new(RwLock::new(None)),
            host_pool: Arc::new(RwLock::new(None)),
            session_profiles: Arc::new(RwLock::new(HashMap::new())),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            session_init_locks: Arc::new(RwLock::new(HashMap::new())),
            session_backends: Arc::new(RwLock::new(HashMap::new())),
            cards: Arc::new(RwLock::new(HashMap::new())),
            pinned_sessions: Arc::new(RwLock::new(HashMap::new())),
            origin_policy: Arc::new(RwLock::new(None)),
            session_allowed_origins: Arc::new(RwLock::new(HashMap::new())),
            sandboxes: Arc::new(RwLock::new(HashMap::new())),
            host_facts: Arc::new(RwLock::new(HashMap::new())),
            reaper_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reaper_notify: Arc::new(Notify::new()),
            code_runner_tracker: Arc::new(CodeRunnerProcessTracker::new()),
            event_tx,
            wakeup_tx,
        }
    }

    /// Attaches the persistent [`FingerprintProfileManager`], [`ProxyBridgeManager`], and
    /// [`CefEngineHostPool`] to this orchestrator and its default transport factory.
    pub fn attach_fingerprint_runtime(
        &self,
        profile_manager: Arc<FingerprintProfileManager>,
        proxy_bridge_manager: Arc<ProxyBridgeManager>,
        host_pool: Arc<CefEngineHostPool>,
    ) {
        *self.profile_manager.write() = Some(Arc::clone(&profile_manager));
        *self.proxy_bridge_manager.write() = Some(Arc::clone(&proxy_bridge_manager));
        *self.host_pool.write() = Some(Arc::clone(&host_pool));
        if let Some(ref factory) = self.preferred_factory {
            factory.set_profile_runtime(host_pool, profile_manager, proxy_bridge_manager);
        }
    }

    pub fn fingerprint_profile_manager(&self) -> Option<Arc<FingerprintProfileManager>> {
        self.profile_manager.read().clone()
    }

    pub fn proxy_bridge_manager(&self) -> Option<Arc<ProxyBridgeManager>> {
        self.proxy_bridge_manager.read().clone()
    }

    pub fn cef_host_pool(&self) -> Option<Arc<CefEngineHostPool>> {
        self.host_pool.read().clone()
    }

    /// Returns the shared default [`crate::engine::CefEngineHost`] when this orchestrator was
    /// constructed via [`Self::with_cef_host`], allowing callers to resolve the exact shared
    /// `engine_root` when attaching a [`CefEngineHostPool`].
    pub fn shared_cef_host(&self) -> Option<Arc<crate::engine::CefEngineHost>> {
        self.preferred_factory
            .as_ref()
            .and_then(|f| f.shared_cef_host())
    }

    /// Binds a persistent fingerprint `profile_id` to `session_id` (validating that `profile_id`
    /// exists whenever a [`FingerprintProfileManager`] is attached).
    pub fn bind_session_profile(
        &self,
        session_id: &str,
        profile_id: impl Into<String>,
    ) -> Result<(), BotBrowserError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(BotBrowserError::Storage(
                "session_id cannot be empty".to_owned(),
            ));
        }
        let pid = profile_id.into().trim().to_owned();
        if pid.is_empty() {
            return Err(BotBrowserError::Storage(
                "profile_id cannot be empty".to_owned(),
            ));
        }
        if let Some(mgr) = self.profile_manager.read().clone() {
            let _ = mgr.get_profile(&pid)?;
        }
        self.session_profiles
            .write()
            .insert(sid.to_owned(), pid.clone());
        if let Some(ref factory) = self.preferred_factory {
            factory.configure_session_profile(sid, pid);
        }
        Ok(())
    }

    /// Unbinds any fingerprint profile associated with `session_id`.
    pub fn unbind_session_profile(&self, session_id: &str) -> Option<String> {
        if let Some(ref factory) = self.preferred_factory {
            factory.unbind_session_profile(session_id);
        }
        self.session_profiles.write().remove(session_id)
    }

    /// Returns the fingerprint `profile_id` currently bound to `session_id`, if any.
    pub fn active_session_profile(&self, session_id: &str) -> Option<String> {
        self.session_profiles.read().get(session_id).cloned()
    }

    /// Returns the shared process tracker monitoring active [`BrowserCodeRunner`] subprocesses.
    pub fn code_runner_process_tracker(&self) -> Arc<CodeRunnerProcessTracker> {
        Arc::clone(&self.code_runner_tracker)
    }

    /// Sets or clears the orchestrator-wide origin access policy enforced during navigation and
    /// post-redirect verification.
    pub fn set_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        *self.origin_policy.write() = policy.clone();
        let active: Vec<Arc<CdpBrowserBackend>> =
            self.session_backends.read().values().cloned().collect();
        for backend in active {
            backend.set_origin_policy(policy.clone());
        }
    }

    pub fn origin_policy(&self) -> Option<browser_policy::OriginPolicyConfig> {
        self.origin_policy.read().clone()
    }

    /// Grants a one-session temporary origin allowance for `session_id`.
    pub fn allow_session_origin(&self, session_id: &str, origin: impl Into<String>) {
        let raw = origin.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        {
            let mut guard = self.session_allowed_origins.write();
            let list = guard.entry(session_id.to_string()).or_default();
            if !list.iter().any(|existing| existing == trimmed) {
                list.push(trimmed.to_string());
            }
        }
        if let Some(backend) = self.session_backends.read().get(session_id).cloned() {
            backend.allow_session_origin(trimmed);
        }
    }

    pub fn session_allowed_origins(&self, session_id: &str) -> Vec<String> {
        self.session_allowed_origins
            .read()
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Creates (or returns the existing) per-session [`SessionSandbox`] under `config.data_dir`.
    pub fn ensure_session_sandbox(
        &self,
        session_id: &str,
    ) -> Result<Arc<SessionSandbox>, BotBrowserError> {
        let sandbox = if let Some(existing) = self.sandboxes.read().get(session_id).cloned() {
            existing
        } else {
            let created = Arc::new(SessionSandbox::new(&self.config.data_dir, session_id)?);
            self.sandboxes
                .write()
                .insert(session_id.to_string(), Arc::clone(&created));
            created
        };
        if let Some(backend) = self.session_backends.read().get(session_id).cloned() {
            backend.set_sandbox(Some(Arc::clone(&sandbox)));
        }
        Ok(sandbox)
    }

    /// Explicitly binds a pre-constructed [`SessionSandbox`] to `session_id` and immediately
    /// propagates the binding to any already-open session backend / CEF tab.
    pub fn bind_session_sandbox(&self, session_id: &str, sandbox: Arc<SessionSandbox>) {
        self.sandboxes
            .write()
            .insert(session_id.to_string(), Arc::clone(&sandbox));
        if let Some(backend) = self.session_backends.read().get(session_id).cloned() {
            backend.set_sandbox(Some(sandbox));
        }
    }

    /// Returns the bound [`SessionSandbox`] for `session_id`, if any.
    pub fn session_sandbox(&self, session_id: &str) -> Option<Arc<SessionSandbox>> {
        self.sandboxes.read().get(session_id).cloned()
    }

    /// Creates (or returns the existing) [`HostFactsCollector`] bound to `session_id`.
    pub fn ensure_host_facts(
        &self,
        session_id: &str,
        subagent_session_id: impl Into<String>,
    ) -> Arc<HostFactsCollector> {
        let collector = if let Some(existing) = self.host_facts.read().get(session_id).cloned() {
            existing
        } else {
            let created = Arc::new(HostFactsCollector::new(subagent_session_id, session_id));
            self.host_facts
                .write()
                .insert(session_id.to_string(), Arc::clone(&created));
            created
        };
        if let Some(backend) = self.session_backends.read().get(session_id).cloned() {
            backend.set_host_facts(Some(Arc::clone(&collector)));
        }
        collector
    }

    /// Returns the bound [`HostFactsCollector`] for `session_id`, if any.
    pub fn host_facts(&self, session_id: &str) -> Option<Arc<HostFactsCollector>> {
        self.host_facts.read().get(session_id).cloned()
    }

    fn sync_backend_security_bindings(&self, session_id: &str, backend: &CdpBrowserBackend) {
        backend.set_origin_policy(self.origin_policy());
        for allowed in self.session_allowed_origins(session_id) {
            backend.allow_session_origin(allowed);
        }
        if let Some(sandbox) = self.session_sandbox(session_id) {
            backend.set_sandbox(Some(sandbox));
        }
        if let Some(facts) = self.host_facts(session_id) {
            backend.set_host_facts(Some(facts));
        }
    }

    /// Pins `session_id` (ref-counted) so the background idle reaper will not close it while
    /// awaiting human takeover or interactive confirmation.
    pub fn pin_session(&self, session_id: &str) {
        let mut guard = self.pinned_sessions.write();
        *guard.entry(session_id.to_string()).or_insert(0) += 1;
    }

    /// Releases one pin acquired via [`Self::pin_session`].
    pub fn unpin_session(&self, session_id: &str) {
        let mut unpinned = false;
        {
            let mut guard = self.pinned_sessions.write();
            if let Some(count) = guard.get_mut(session_id) {
                if *count <= 1 {
                    guard.remove(session_id);
                    unpinned = true;
                } else {
                    *count -= 1;
                }
            }
        }
        if unpinned {
            self.reaper_notify.notify_one();
        }
    }

    pub fn config(&self) -> &OrchestratorConfig {
        &self.config
    }

    pub fn vault(&self) -> &Arc<CredentialVault> {
        &self.vault
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<BotBrowserEvent> {
        self.event_tx.subscribe()
    }

    pub fn subscribe_wakeups(&self) -> broadcast::Receiver<TaskWakeup> {
        self.wakeup_tx.subscribe()
    }

    pub fn get_card(&self, card_id: &str) -> Option<AssistCardPayload> {
        self.cards
            .read()
            .get(card_id)
            .map(|entry| entry.payload.clone())
    }

    /// Returns all active or historical assist cards, optionally filtered by `chat_id`.
    pub fn list_cards_for_chat(&self, chat_id: Option<i64>) -> Vec<AssistCardPayload> {
        let guard = self.cards.read();
        let mut out: Vec<AssistCardPayload> = guard
            .values()
            .filter(|entry| match chat_id {
                Some(cid) => entry.payload.chat_id() == Some(cid),
                None => true,
            })
            .map(|entry| entry.payload.clone())
            .collect();
        out.sort_by_key(card_created_at_ms);
        out
    }

    /// Prunes expired terminal/resumable cards and enforces the bounded `MAX_CACHED_CARDS` cap
    /// while preserving cards that still have an active blocking waiter.
    pub fn prune_expired_cards(&self) -> usize {
        let mut cards = self.cards.write();
        prune_cards_locked(&mut cards, Utc::now().timestamp_millis(), MAX_CACHED_CARDS)
    }

    /// Returns the number of currently retained assist cards in memory.
    pub fn cached_card_count(&self) -> usize {
        self.cards.read().len()
    }

    /// Computes whether the session table is empty, the earliest millisecond wait across reapable
    /// (unpinned, unattached, non-awaiting) sessions (`None` when all live sessions are protected),
    /// and the active `CefEngineHost` (if any) so the reaper can park on `Notify` + `watch` with
    /// 0.00 Hz idle wakeups until a session detaches/unpins.
    async fn compute_next_reap_wait_ms(
        sessions_arc: &Mutex<HashMap<String, SessionState>>,
        cards_arc: &RwLock<HashMap<String, ActiveCardEntry>>,
        pinned_arc: &RwLock<HashMap<String, usize>>,
        idle_ttl: Duration,
    ) -> (bool, Option<u64>, Option<Arc<crate::engine::CefEngineHost>>) {
        let ttl_ms = idle_ttl.as_millis().min(u64::MAX as u128) as u64;
        let now_ms = Utc::now().timestamp_millis();
        let active_awaiting: std::collections::HashSet<String> = cards_arc
            .read()
            .values()
            .filter(|entry| entry.payload.status() == AssistCardStatus::AwaitingUser)
            .map(|entry| entry.payload.session_id().to_string())
            .collect();
        let pinned_ids: std::collections::HashSet<String> = pinned_arc
            .read()
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(sid, _)| sid.clone())
            .collect();

        let guard = sessions_arc.lock().await;
        if guard.is_empty() {
            return (true, None, None);
        }

        let mut earliest_wait_ms: Option<u64> = None;
        let mut first_cef_host: Option<Arc<crate::engine::CefEngineHost>> = None;

        for (sid, state) in guard.iter() {
            let cef_target = state.bridge.transport().cef_surface_target();
            if first_cef_host.is_none() {
                if let Some((ref host, _)) = cef_target {
                    first_cef_host = Some(Arc::clone(host));
                }
            }
            if active_awaiting.contains(sid) || pinned_ids.contains(sid) {
                continue;
            }
            let transport_wait_ms = match cef_target {
                Some((host, tab_id)) => match host.tab_idle_reap_wait_ms(tab_id, idle_ttl) {
                    Some(wait) => wait,
                    None => continue,
                },
                None => {
                    if state.bridge.transport().is_pinned_or_user_active(idle_ttl) {
                        continue;
                    }
                    0
                }
            };
            let bridge_wait_ms = if state.bridge.is_atomic_fill_active() {
                ttl_ms
            } else {
                let elapsed_ms = now_ms
                    .saturating_sub(state.bridge.last_activity_ms())
                    .max(0) as u64;
                ttl_ms.saturating_sub(elapsed_ms)
            };
            let session_wait_ms = bridge_wait_ms.max(transport_wait_ms);
            earliest_wait_ms = Some(
                earliest_wait_ms.map_or(session_wait_ms, |prev| prev.min(session_wait_ms)),
            );
        }

        (false, earliest_wait_ms, first_cef_host)
    }

    /// Lazily spawns an exact-deadline idle-session reaper while at least one browser session is
    /// open. Sleeps directly until the earliest reapable session expiry, parks completely on
    /// `Notify` + CEF state watch (0.00 Hz wakeups) when all live sessions are UI-attached or
    /// pinned, and exits automatically once all sessions are closed.
    fn maybe_spawn_idle_reaper(&self) {
        let idle_ttl = self.config.idle_session_ttl;
        if idle_ttl.is_zero() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self
            .reaper_running
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            self.reaper_notify.notify_one();
            return;
        }
        let sessions_weak = Arc::downgrade(&self.sessions);
        let session_init_locks_weak = Arc::downgrade(&self.session_init_locks);
        let session_backends_weak = Arc::downgrade(&self.session_backends);
        let cards_weak = Arc::downgrade(&self.cards);
        let pinned_weak = Arc::downgrade(&self.pinned_sessions);
        let sandboxes_weak = Arc::downgrade(&self.sandboxes);
        let allows_weak = Arc::downgrade(&self.session_allowed_origins);
        let factory = Arc::clone(&self.transport_factory);
        let running = Arc::clone(&self.reaper_running);
        let notify = Arc::clone(&self.reaper_notify);

        handle.spawn(async move {
            let mut watched_cef: Option<(usize, tokio::sync::watch::Receiver<u64>)> = None;
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let (
                    Some(sessions_arc),
                    Some(session_init_locks_arc),
                    Some(session_backends_arc),
                    Some(cards_arc),
                    Some(pinned_arc),
                    Some(sandboxes_arc),
                    Some(allows_arc),
                ) = (
                    sessions_weak.upgrade(),
                    session_init_locks_weak.upgrade(),
                    session_backends_weak.upgrade(),
                    cards_weak.upgrade(),
                    pinned_weak.upgrade(),
                    sandboxes_weak.upgrade(),
                    allows_weak.upgrade(),
                ) else {
                    running.store(false, std::sync::atomic::Ordering::Release);
                    break;
                };

                if let Some((_, ref mut rx)) = watched_cef {
                    let _ = rx.borrow_and_update();
                }

                let (is_empty, earliest_wait_ms, cef_host_opt) = Self::compute_next_reap_wait_ms(
                    &sessions_arc,
                    &cards_arc,
                    &pinned_arc,
                    idle_ttl,
                )
                .await;

                if is_empty {
                    running.store(false, std::sync::atomic::Ordering::Release);
                    // Re-check after clearing flag to avoid racing with a concurrent insert.
                    if !sessions_arc.lock().await.is_empty()
                        && running
                            .compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::AcqRel,
                                std::sync::atomic::Ordering::Acquire,
                            )
                            .is_ok()
                    {
                        continue;
                    }
                    break;
                }

                if let Some(host) = cef_host_opt {
                    let ptr_key = Arc::as_ptr(&host) as usize;
                    if watched_cef.as_ref().is_none_or(|(k, _)| *k != ptr_key) {
                        watched_cef = Some((ptr_key, host.subscribe_state()));
                        continue;
                    }
                } else {
                    watched_cef = None;
                }

                match earliest_wait_ms {
                    Some(0) => {
                        let closed = Self::reap_idle_sessions_inner(
                            &sessions_arc,
                            &session_init_locks_arc,
                            &session_backends_arc,
                            &cards_arc,
                            &pinned_arc,
                            &sandboxes_arc,
                            &allows_arc,
                            &factory,
                            idle_ttl,
                        )
                        .await;
                        if closed.is_empty() {
                            let backoff = Duration::from_millis(50);
                            let mut clear_watched = false;
                            if let Some((_, ref mut rx)) = watched_cef {
                                tokio::select! {
                                    _ = &mut notified => {},
                                    res = rx.changed() => {
                                        if res.is_err() {
                                            clear_watched = true;
                                        }
                                    }
                                    _ = tokio::time::sleep(backoff) => {},
                                }
                            } else {
                                tokio::select! {
                                    _ = &mut notified => {},
                                    _ = tokio::time::sleep(backoff) => {},
                                }
                            }
                            if clear_watched {
                                watched_cef = None;
                            }
                        }
                    }
                    Some(wait_ms) => {
                        let target = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                        let mut clear_watched = false;
                        if let Some((_, ref mut rx)) = watched_cef {
                            tokio::select! {
                                _ = &mut notified => {},
                                res = rx.changed() => {
                                    if res.is_err() {
                                        clear_watched = true;
                                    }
                                }
                                _ = tokio::time::sleep_until(target) => {},
                            }
                        } else {
                            tokio::select! {
                                _ = &mut notified => {},
                                _ = tokio::time::sleep_until(target) => {},
                            }
                        }
                        if clear_watched {
                            watched_cef = None;
                        }
                    }
                    None => {
                        let mut clear_watched = false;
                        if let Some((_, ref mut rx)) = watched_cef {
                            tokio::select! {
                                _ = &mut notified => {},
                                res = rx.changed() => {
                                    if res.is_err() {
                                        clear_watched = true;
                                    }
                                }
                            }
                        } else {
                            notified.await;
                        }
                        if clear_watched {
                            watched_cef = None;
                        }
                    }
                }
            }
        });
    }

    fn prune_init_lock_in_map(
        locks_map: &RwLock<HashMap<String, Arc<Mutex<()>>>>,
        session_id: &str,
        held_lock: &Arc<Mutex<()>>,
    ) {
        let mut locks = locks_map.write();
        if let Some(current) = locks.get(session_id) {
            if Arc::ptr_eq(current, held_lock) && Arc::strong_count(current) <= 2 {
                locks.remove(session_id);
            }
        }
    }

    fn acquire_session_init_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.session_init_locks.write();
        Arc::clone(
            locks
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn reap_idle_sessions_inner(
        sessions_arc: &Mutex<HashMap<String, SessionState>>,
        session_init_locks_arc: &RwLock<HashMap<String, Arc<Mutex<()>>>>,
        session_backends_arc: &RwLock<HashMap<String, Arc<CdpBrowserBackend>>>,
        cards_arc: &RwLock<HashMap<String, ActiveCardEntry>>,
        pinned_arc: &RwLock<HashMap<String, usize>>,
        sandboxes_arc: &RwLock<HashMap<String, Arc<SessionSandbox>>>,
        allows_arc: &RwLock<HashMap<String, Vec<String>>>,
        factory: &Arc<dyn SessionTransportFactory>,
        idle_ttl: Duration,
    ) -> Vec<String> {
        let ttl_ms = idle_ttl.as_millis().min(i64::MAX as u128) as i64;
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut cards_guard = cards_arc.write();
            prune_cards_locked(&mut cards_guard, now_ms, MAX_CACHED_CARDS);
        }
        let active_awaiting: std::collections::HashSet<String> = cards_arc
            .read()
            .values()
            .filter(|entry| entry.payload.status() == AssistCardStatus::AwaitingUser)
            .map(|entry| entry.payload.session_id().to_string())
            .collect();
        let pinned_ids: std::collections::HashSet<String> = pinned_arc
            .read()
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(sid, _)| sid.clone())
            .collect();

        // Snapshot candidate idle session IDs first so we always honor lock order
        // `init_lock -> sessions -> session_backends/session_init_locks`.
        let candidate_ids: Vec<String> = {
            let guard = sessions_arc.lock().await;
            guard
                .iter()
                .filter(|(sid, state)| {
                    !active_awaiting.contains(*sid)
                        && !pinned_ids.contains(*sid)
                        && !state.bridge.is_atomic_fill_active()
                        && !state.bridge.transport().is_pinned_or_user_active(idle_ttl)
                        && now_ms.saturating_sub(state.bridge.last_activity_ms()) >= ttl_ms
                })
                .map(|(sid, _)| sid.clone())
                .collect()
        };

        let mut closed_ids = Vec::with_capacity(candidate_ids.len());
        for sid in candidate_ids {
            let init_lock = {
                let mut locks = session_init_locks_arc.write();
                Arc::clone(
                    locks
                        .entry(sid.clone())
                        .or_insert_with(|| Arc::new(Mutex::new(()))),
                )
            };
            // Skip any session actively initializing or closing on this tick.
            let Ok(_init_guard) = init_lock.try_lock() else {
                continue;
            };

            let removed = {
                let mut guard = sessions_arc.lock().await;
                let still_idle = guard.get(&sid).is_some_and(|state| {
                    !active_awaiting.contains(&sid)
                        && !pinned_ids.contains(&sid)
                        && !state.bridge.is_atomic_fill_active()
                        && !state.bridge.transport().is_pinned_or_user_active(idle_ttl)
                        && now_ms.saturating_sub(state.bridge.last_activity_ms()) >= ttl_ms
                });
                if still_idle {
                    session_backends_arc.write().remove(&sid);
                    guard.remove(&sid)
                } else {
                    None
                }
            };

            if let Some(state) = removed {
                if let Some((host, tab_id)) = state.bridge.transport().cef_surface_target() {
                    host.unbind_tab_sandbox(tab_id);
                }
                if let Some(sandbox) = sandboxes_arc.write().remove(&sid) {
                    let _ = sandbox.cleanup_all();
                }
                allows_arc.write().remove(&sid);
                let _ = factory
                    .close_transport(&sid, Arc::clone(state.bridge.transport()))
                    .await;
                Self::prune_init_lock_in_map(session_init_locks_arc, &sid, &init_lock);
                closed_ids.push(sid);
            } else if !session_backends_arc.read().contains_key(&sid) {
                Self::prune_init_lock_in_map(session_init_locks_arc, &sid, &init_lock);
            }
        }
        closed_ids
    }

    /// Reaps any browser sessions idle for at least `idle_ttl` with no active user-assist card,
    /// no active takeover pin, and no live UI-attached/user-active browser tab.
    pub async fn reap_idle_sessions(&self, idle_ttl: Duration) -> Vec<String> {
        Self::reap_idle_sessions_inner(
            &self.sessions,
            &self.session_init_locks,
            &self.session_backends,
            &self.cards,
            &self.pinned_sessions,
            &self.sandboxes,
            &self.session_allowed_origins,
            &self.transport_factory,
            idle_ttl,
        )
        .await
    }

    /// Returns currently open browser session IDs.
    pub async fn active_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.sessions.lock().await.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Closes all active (and any in-flight initializing) browser sessions and terminates their
    /// underlying browser processes without racing with concurrent `ensure_session_backend` calls.
    pub async fn close_all_sessions(&self) -> usize {
        self.code_runner_tracker.kill_all();
        let mut sids: Vec<String> = self.sessions.lock().await.keys().cloned().collect();
        {
            let locks = self.session_init_locks.read();
            for sid in locks.keys() {
                if !sids.iter().any(|existing| existing == sid) {
                    sids.push(sid.clone());
                }
            }
        }
        let mut closed_count = 0usize;
        for sid in sids {
            if let Ok(true) = self.close_session_inner(&sid).await {
                closed_count += 1;
            }
        }
        closed_count
    }

    /// Ensures a live `CdpBridge` exists for `session_id`, spawning/connecting via the factory if absent.
    pub async fn ensure_session_bridge(
        &self,
        session_id: &str,
        origin_hint: Option<&NormalizedOrigin>,
    ) -> Result<Arc<CdpBridge>, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, origin_hint).await?;
        Ok(Arc::clone(backend.bridge()))
    }

    /// Ensures a live `CdpBrowserBackend` exists for `session_id`, spawning/connecting via the factory if absent.
    ///
    /// Uses a lock-free fast path (`session_backends` RwLock) for existing sessions and per-session
    /// initialization locks (`session_init_locks`) for new sessions so spawning one slow browser
    /// session (up to 15s) NEVER blocks unrelated sessions behind the global `sessions` mutex.
    pub async fn ensure_session_backend(
        &self,
        session_id: &str,
        origin_hint: Option<&NormalizedOrigin>,
    ) -> Result<Arc<CdpBrowserBackend>, BotBrowserError> {
        if session_id.trim().is_empty() {
            return Err(BotBrowserError::Cdp(
                "session_id cannot be empty when acquiring a browser session".to_string(),
            ));
        }

        // Fast path: existing session requires zero async lock contention.
        if let Some(existing) = self.session_backends.read().get(session_id).cloned() {
            existing.bridge().touch_activity();
            self.sync_backend_security_bindings(session_id, &existing);
            return Ok(existing);
        }

        // Slow path: serialize concurrent creation/close strictly for the SAME `session_id`.
        // Lock order across all callers: `init_lock -> sessions -> session_backends/session_init_locks`.
        let init_lock = self.acquire_session_init_lock(session_id);
        let _init_guard = init_lock.lock().await;
        let mut prune_guard = SessionInitLockPruneGuard {
            locks: &self.session_init_locks,
            session_id,
            held_lock: &init_lock,
            armed: true,
        };

        if let Some(existing) = self.session_backends.read().get(session_id).cloned() {
            prune_guard.armed = false;
            existing.bridge().touch_activity();
            self.sync_backend_security_bindings(session_id, &existing);
            return Ok(existing);
        }

        let started = Instant::now();
        let transport = self
            .transport_factory
            .create_transport(session_id, &self.config.data_dir, origin_hint, &self.event_tx)
            .await?;
        let backend_kind = transport.backend_kind_hint();
        let bridge = Arc::new(CdpBridge::new(transport));
        let backend = Arc::new(CdpBrowserBackend::from_bridge(
            backend_kind,
            Arc::clone(&bridge),
        ));
        self.sync_backend_security_bindings(session_id, &backend);
        if let Err(err) = backend.configure_sandbox_download_dir().await {
            tracing::debug!(
                session_id,
                phase = "session_sandbox_download_dir",
                error = %err,
                "optional sandbox download dir setup skipped during session init"
            );
        }

        {
            let mut sessions = self.sessions.lock().await;
            self.session_backends
                .write()
                .insert(session_id.to_string(), Arc::clone(&backend));
            sessions.insert(
                session_id.to_string(),
                SessionState { bridge },
            );
        }
        prune_guard.armed = false;
        tracing::info!(
            session_id,
            phase = "session_created",
            elapsed_ms = started.elapsed().as_millis() as u64,
            "initialized browser session backend"
        );
        self.maybe_spawn_idle_reaper();
        Ok(backend)
    }

    pub fn profile_store(&self) -> BrowserProfileStore {
        BrowserProfileStore::new(&self.config.data_dir)
    }

    pub async fn persist_session_cookies(
        &self,
        session_id: &str,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<usize, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, origin).await?;
        let domain_filter = origin.map(|o| o.host());
        let cookies = backend.export_cookies(domain_filter).await?;
        let count = cookies.len();
        self.profile_store()
            .save_cookies(namespace, origin, &cookies)?;
        Ok(count)
    }

    pub async fn restore_session_cookies(
        &self,
        session_id: &str,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<usize, BotBrowserError> {
        let cookies = self.profile_store().load_cookies(namespace, origin)?;
        if cookies.is_empty() {
            return Ok(0);
        }
        let backend = self.ensure_session_backend(session_id, origin).await?;
        backend.import_cookies(&cookies).await
    }

    pub async fn run_script_app(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        control: Option<&BrowserControlGate>,
    ) -> Result<ScriptReplayReport, BotBrowserError> {
        let origin_hint = app
            .target_domains
            .first()
            .and_then(|d| NormalizedOrigin::parse(&format!("https://{d}")).ok());
        let backend = self
            .ensure_session_backend(session_id, origin_hint.as_ref())
            .await?;
        let resolver = CredentialVaultSecretResolver::new(Arc::clone(&self.vault));
        DeterministicScriptRunner::run(
            backend.as_ref(),
            app,
            params,
            Some(&resolver),
            control,
        )
        .await
    }

    /// Executes an [`AutomationScriptApp`] deterministically (`used_llm == false`) inside
    /// Fabushi's internal browser stack with automatic cookie restore/persist, `browser_policy`
    /// enforcement, authoritative [`HostFactsCollector`] capture, and automatic protected-page
    /// (`AuthRequired` / `CaptchaChallenge` / `PaymentRequired`) checkpointing.
    pub async fn run_workflow_script_app(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        opts: ScriptRunOptions,
    ) -> Result<WorkflowBrowserScriptOutcome, BotBrowserError> {
        self.run_workflow_script_app_with_control(session_id, app, opts, None)
            .await
    }

    /// Same as [`Self::run_workflow_script_app`], with an optional live [`BrowserControlGate`].
    pub async fn run_workflow_script_app_with_control(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        mut opts: ScriptRunOptions,
        control: Option<&BrowserControlGate>,
    ) -> Result<WorkflowBrowserScriptOutcome, BotBrowserError> {
        let origin_hint = app.target_domains.first().and_then(|d| {
            let trimmed = d.trim();
            if trimmed.is_empty() {
                return None;
            }
            let raw = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.to_string()
            } else {
                format!("https://{trimmed}")
            };
            NormalizedOrigin::parse(&raw).ok()
        });

        let backend = self
            .ensure_session_backend(session_id, origin_hint.as_ref())
            .await?;
        let facts = self.ensure_host_facts(session_id, format!("workflow:{}", app.app_id));

        if opts.origin_policy.is_none() {
            opts.origin_policy = self.origin_policy();
        }
        for allowed in self.session_allowed_origins(session_id) {
            if !opts.session_allowed_origins.iter().any(|x| x == &allowed) {
                opts.session_allowed_origins.push(allowed);
            }
        }

        let namespace = opts
            .session_namespace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut cookies_restored = 0usize;
        if let Some(ref ns) = namespace {
            if let Ok(n) = self.restore_session_cookies(session_id, ns, None).await {
                cookies_restored += n;
            }
            if let Some(ref orig) = origin_hint {
                if let Ok(n) = self
                    .restore_session_cookies(session_id, ns, Some(orig))
                    .await
                {
                    cookies_restored += n;
                }
            }
        }

        let resolver = CredentialVaultSecretResolver::new(Arc::clone(&self.vault));
        let run_res = DeterministicScriptRunner::run_with_options_and_facts(
            backend.as_ref(),
            app,
            &opts.params,
            Some(&resolver),
            control,
            &opts,
            Some(Arc::clone(&facts)),
        )
        .await;

        let mut cookies_persisted = 0usize;
        if let Some(ref ns) = namespace {
            if let Ok(cookies) = backend.export_cookies(None).await {
                if !cookies.is_empty()
                    && self.profile_store().save_cookies(ns, None, &cookies).is_ok()
                {
                    cookies_persisted = cookies.len();
                }
            }
        }

        let mut report = run_res?;
        if report.host_facts.is_none() {
            report.host_facts = Some(facts.snapshot());
        }
        if report.paused_for_checkpoint {
            self.pin_session(session_id);
        }

        Ok(WorkflowBrowserScriptOutcome::from_run_report(
            report,
            cookies_restored,
            cookies_persisted,
        ))
    }

    /// Executes a sandboxed Code-Mode JavaScript snippet (`BrowserCodeRequest`) against
    /// `session_id` using [`BrowserCodeRunner`], with real multi-page orchestration (`newPage()`
    /// opens isolated session tabs for concurrent `Promise.all`), `BrowserRunGuard`,
    /// `SessionSandbox`, `HostFactsCollector`, and automatic child-process cleanup on close/drop.
    pub async fn execute_browser_code(
        &self,
        session_id: &str,
        request: &BrowserCodeRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserCodeResult, BotBrowserError> {
        let runner = BrowserCodeRunner::new();
        self.execute_browser_code_with_runner(session_id, &runner, request, guard)
            .await
    }

    /// Same as [`Self::execute_browser_code`], using a caller-configured [`BrowserCodeRunner`].
    pub async fn execute_browser_code_with_runner(
        &self,
        session_id: &str,
        runner: &BrowserCodeRunner,
        request: &BrowserCodeRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserCodeResult, BotBrowserError> {
        let _ = self.ensure_session_backend(session_id, None).await?;
        let facts = self.ensure_host_facts(session_id, format!("browser_code:{session_id}"));
        let sandbox = self.session_sandbox(session_id);

        let mut bound_runner = runner
            .clone()
            .with_process_tracker(Arc::clone(&self.code_runner_tracker))
            .with_host_facts(Arc::clone(&facts));
        if let Some(sb) = sandbox.clone() {
            bound_runner = bound_runner.with_sandbox(sb);
        }

        let host = OrchestratorCodeHost::new(self, session_id, sandbox, facts);
        let result = bound_runner.execute_with_host(&host, request, guard).await;
        host.cleanup_closed_secondary_sessions().await;
        result
    }

    /// Closes and removes a browser session, serializing with any in-flight
    /// `ensure_session_backend` for the same `session_id` so a concurrent init can neither
    /// resurrect the closed session nor spawn a duplicate browser process.
    pub async fn close_session(&self, session_id: &str) -> Result<(), BotBrowserError> {
        let _ = self.close_session_inner(session_id).await?;
        Ok(())
    }

    async fn close_session_inner(&self, session_id: &str) -> Result<bool, BotBrowserError> {
        // Acquire the per-session init lock BEFORE mutating `sessions` / `session_backends` so
        // any in-flight `create_transport` finishes and gets torn down cleanly, and any concurrent
        // re-init waits until `close_transport` finishes.
        let init_lock = self.acquire_session_init_lock(session_id);
        let _init_guard = init_lock.lock().await;
        // Declared after `_init_guard` so Drop runs while `_init_guard` is still held, pruning
        // `session_init_locks[session_id]` after `close_transport` (or on future cancellation)
        // only if no other waiter holds the same `Arc`.
        let _prune_guard = SessionInitLockPruneGuard {
            locks: &self.session_init_locks,
            session_id,
            held_lock: &init_lock,
            armed: true,
        };

        let removed = {
            let mut sessions = self.sessions.lock().await;
            self.session_backends.write().remove(session_id);
            sessions.remove(session_id)
        };
        if let Some(sandbox) = self.sandboxes.write().remove(session_id) {
            let _ = sandbox.cleanup_all();
        }
        self.session_allowed_origins.write().remove(session_id);
        self.unbind_session_profile(session_id);

        if let Some(state) = removed {
            self.reaper_notify.notify_one();
            if let Some((host, tab_id)) = state.bridge.transport().cef_surface_target() {
                host.unbind_tab_sandbox(tab_id);
            }
            self.transport_factory
                .close_transport(session_id, Arc::clone(state.bridge.transport()))
                .await?;
            tracing::debug!(session_id, phase = "session_closed", "closed browser session");
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Navigates the session's browser tab to an `http://` or `https://` URL, enforcing
    /// `browser_policy` SSRF/origin rules before navigation and again after redirects, and
    /// automatically wiping `uploads/` on cross-origin transitions.
    pub async fn browser_navigate(
        &self,
        session_id: &str,
        url: &str,
    ) -> Result<BrowserNavigateResult, BotBrowserError> {
        let policy_opt = self.origin_policy();
        let session_allows = self.session_allowed_origins(session_id);
        self.browser_navigate_internal(session_id, url, policy_opt.as_ref(), &session_allows)
            .await
    }

    /// Navigates the session's browser tab with an explicit [`browser_policy::OriginPolicyConfig`]
    /// and additional session-level allowed origins.
    pub async fn browser_navigate_with_policy(
        &self,
        session_id: &str,
        url: &str,
        policy: &browser_policy::OriginPolicyConfig,
        extra_session_allows: &[String],
    ) -> Result<BrowserNavigateResult, BotBrowserError> {
        let mut combined = self.session_allowed_origins(session_id);
        for extra in extra_session_allows {
            if !combined.iter().any(|existing| existing == extra) {
                combined.push(extra.clone());
            }
        }
        self.browser_navigate_internal(session_id, url, Some(policy), &combined)
            .await
    }

    fn clear_session_uploads_and_record_block(
        &self,
        session_id: &str,
        blocked_url: &str,
        blocked_origin: Option<String>,
        err: &BotBrowserError,
    ) {
        if let Some(sandbox) = self.session_sandbox(session_id) {
            if let Ok(report) = sandbox.clear_uploads() {
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts(session_id) {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
        }
        if let BotBrowserError::OriginDenied { code, reason } = err {
            if let Some(facts) = self.host_facts(session_id) {
                facts.record_blocked_origin(
                    blocked_url,
                    blocked_origin.or_else(|| browser_policy::destination_origin(blocked_url)),
                    code.clone(),
                    reason.clone(),
                );
            }
        }
    }

    async fn browser_navigate_internal(
        &self,
        session_id: &str,
        url: &str,
        policy_opt: Option<&browser_policy::OriginPolicyConfig>,
        session_allows: &[String],
    ) -> Result<BrowserNavigateResult, BotBrowserError> {
        let (canonical_url, origin_opt) =
            match validate_and_canonicalize_navigation_url(url, policy_opt, session_allows) {
                Ok(pair) => pair,
                Err(err) => {
                    if let BotBrowserError::OriginDenied { ref code, ref reason } = err {
                        if let Some(facts) = self.host_facts(session_id) {
                            facts.record_blocked_origin(
                                url,
                                browser_policy::destination_origin(url),
                                code.clone(),
                                reason.clone(),
                            );
                        }
                    }
                    return Err(err);
                }
            };

        let backend = self
            .ensure_session_backend(session_id, origin_opt.as_ref())
            .await?;
        if backend.sandbox().is_some() {
            let _ = backend.configure_sandbox_download_dir().await;
        }
        let bridge = Arc::clone(backend.bridge());

        let is_real_transport = bridge.transport().is_real_browser_transport();
        if is_real_transport && !canonical_url.eq_ignore_ascii_case("about:blank") {
            if let Err(err) = validate_navigation_dns_ips(&canonical_url, policy_opt).await {
                tracing::warn!(
                    session_id,
                    phase = "orchestrator_navigate_pre_dns",
                    error = %err,
                    "blocked browser_navigate due to DNS SSRF/origin check"
                );
                if let BotBrowserError::OriginDenied { ref code, ref reason } = err {
                    if let Some(facts) = self.host_facts(session_id) {
                        facts.record_blocked_origin(
                            &canonical_url,
                            origin_opt.as_ref().map(|o| o.as_str().to_string()),
                            code.clone(),
                            reason.clone(),
                        );
                    }
                }
                return Err(err);
            }
        }

        let nav_res = if canonical_url.eq_ignore_ascii_case("about:blank") {
            bridge.navigate_about_blank().await
        } else if let Some(policy) = policy_opt {
            bridge
                .navigate_with_policy(&canonical_url, policy, session_allows)
                .await
        } else {
            bridge.navigate(&canonical_url).await
        };
        if let Err(err) = nav_res {
            if matches!(
                err,
                BotBrowserError::OriginDenied { .. } | BotBrowserError::OriginApprovalRequired { .. }
            ) {
                self.clear_session_uploads_and_record_block(
                    session_id,
                    &canonical_url,
                    origin_opt.as_ref().map(|o| o.as_str().to_string()),
                    &err,
                );
            }
            return Err(err);
        }
        bridge.wait_for_page_settled(Duration::from_secs(3)).await;

        // Fail-Closed authoritative main-frame URL inspection via browser-process `Page.getFrameTree`
        // (never trusts spoofable webpage `JSON.stringify` or falls back to requested `url`).
        let final_url = match bridge.authoritative_main_frame_url().await {
            Ok(authoritative) => authoritative,
            Err(origin_err) => {
                tracing::warn!(
                    session_id,
                    phase = "orchestrator_navigate_post_origin",
                    error = %origin_err,
                    "authoritative main-frame URL unavailable after navigate; resetting to about:blank"
                );
                let _ = bridge.navigate_about_blank().await;
                let deny = BotBrowserError::OriginDenied {
                    code: "authoritative_origin_unavailable".to_string(),
                    reason: format!(
                        "unable to verify authoritative main-frame URL after navigation: {origin_err}"
                    ),
                };
                self.clear_session_uploads_and_record_block(
                    session_id,
                    &canonical_url,
                    origin_opt.as_ref().map(|o| o.as_str().to_string()),
                    &deny,
                );
                return Err(deny);
            }
        };

        // Secondary post-redirect verification to stop open-redirect escapes off allowlisted hosts
        // and post-redirect DNS rebinding to private/loopback/metadata IPs.
        if !final_url.trim().eq_ignore_ascii_case("about:blank") {
            let post_check: Result<(), BotBrowserError> =
                match validate_and_canonicalize_navigation_url(&final_url, policy_opt, session_allows) {
                    Ok((final_canon, _)) => {
                        if is_real_transport {
                            validate_navigation_dns_ips(&final_canon, policy_opt).await
                        } else {
                            Ok(())
                        }
                    }
                    Err(err) => Err(err),
                };
            if let Err(err) = post_check {
                tracing::warn!(
                    session_id,
                    phase = "orchestrator_navigate_post_redirect",
                    error = %err,
                    "post-redirect destination violated origin/SSRF policy; resetting to about:blank"
                );
                let _ = bridge.navigate_about_blank().await;
                self.clear_session_uploads_and_record_block(session_id, &final_url, None, &err);
                return Err(err);
            }
        }

        let final_origin = if final_url.trim().eq_ignore_ascii_case("about:blank") {
            "about:blank".to_string()
        } else {
            match NormalizedOrigin::parse(&final_url) {
                Ok(o) => o.as_str().to_string(),
                Err(parse_err) => {
                    let _ = bridge.navigate_about_blank().await;
                    let deny = BotBrowserError::OriginDenied {
                        code: "invalid_final_origin".to_string(),
                        reason: format!(
                            "unparseable authoritative final URL '{final_url}': {parse_err}"
                        ),
                    };
                    self.clear_session_uploads_and_record_block(
                        session_id, &final_url, None, &deny,
                    );
                    return Err(deny);
                }
            }
        };

        if let Some(sandbox) = self.session_sandbox(session_id) {
            if let Ok(report) = sandbox.on_origin_changed(&final_origin) {
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts(session_id) {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
            backend.ingest_sandbox_downloads(Some(&final_origin));
        }
        if let Some(facts) = self.host_facts(session_id) {
            facts.record_origin_observation("navigate", &final_origin, &final_url);
        }
        backend.invalidate_page_refs("main");

        Ok(BrowserNavigateResult {
            session_id: session_id.to_string(),
            url: final_url,
            origin: final_origin,
        })
    }

    /// Uploads one or more single-segment filenames staged inside `session_id`'s `uploads/`
    /// sandbox directory into the `<input type="file">` matched by `locator`.
    pub async fn browser_upload_sandboxed_files(
        &self,
        session_id: &str,
        locator: &SemanticLocator,
        filenames: &[String],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let sandbox = self.session_sandbox(session_id).ok_or_else(|| {
            BotBrowserError::Sandbox(format!(
                "session '{session_id}' has no bound SessionSandbox for file upload"
            ))
        })?;
        let verified_paths = sandbox.resolve_upload_batch(filenames)?;
        let backend = self.ensure_session_backend(session_id, None).await?;
        backend
            .upload_sandboxed_files(locator, &verified_paths)
            .await
    }

    /// Collects live DOM & iframe protection signals for `session_id`.
    pub async fn inspect_page_protection_signals(
        &self,
        session_id: &str,
    ) -> Result<PageProtectionSignals, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, None).await?;
        backend.inspect_page_protection_signals().await
    }

    /// Classifies whether `session_id`'s current page triggers a mandatory human takeover
    /// (`Payment` / `Captcha` / `Login`, with `vault_available` populated from `CredentialVault`).
    pub async fn detect_protected_page(
        &self,
        session_id: &str,
    ) -> Result<Option<TakeoverReason>, BotBrowserError> {
        let signals = self.inspect_page_protection_signals(session_id).await?;
        let Some(matched) = signals.classify() else {
            return Ok(None);
        };
        let vault_available = if matched.kind == browser_policy::ProtectedPageKind::AuthRequired {
            NormalizedOrigin::parse(&signals.origin)
                .or_else(|_| NormalizedOrigin::parse(&signals.url))
                .ok()
                .and_then(|norm| self.vault.list_for_origin(norm.as_str()).ok())
                .is_some_and(|creds| !creds.is_empty())
        } else {
            false
        };
        let origin = if !signals.origin.trim().is_empty() {
            signals.origin
        } else {
            signals.url
        };
        Ok(Some(TakeoverReason::from_protected_page(
            origin,
            &matched,
            vault_available,
        )))
    }

    /// Clicks an element by CSS selector or page coordinates `(x, y)`.
    pub async fn browser_click(
        &self,
        session_id: &str,
        selector: Option<&str>,
        x: Option<f64>,
        y: Option<f64>,
    ) -> Result<BrowserClickResult, BotBrowserError> {
        let cleaned_selector = selector.map(str::trim).filter(|s| !s.is_empty());
        if cleaned_selector.is_none() {
            match (x, y) {
                (Some(px), Some(py)) if !px.is_finite() || !py.is_finite() => {
                    return Err(BotBrowserError::Cdp(format!(
                        "browser_click requires finite pixel coordinates, got x={px}, y={py}"
                    )));
                }
                (Some(_), Some(_)) => {}
                _ => {
                    return Err(BotBrowserError::Cdp(
                        "Provide either a non-empty 'selector' or finite ('x', 'y') coordinates"
                            .to_string(),
                    ));
                }
            }
        }
        let backend = self.ensure_session_backend(session_id, None).await?;
        if let Some(sel) = cleaned_selector {
            let outcome = backend
                .click_locator(&SemanticLocator::from_css(sel))
                .await?;
            return Ok(BrowserClickResult {
                session_id: session_id.to_string(),
                clicked_selector: Some(sel.to_string()),
                x: outcome.x,
                y: outcome.y,
            });
        }
        if let (Some(px), Some(py)) = (x, y) {
            let pre_url = backend.bridge().authoritative_main_frame_url().await.ok();
            backend.bridge().click_coords(px, py).await?;
            let (post_url, _) = backend.enforce_post_action_origin_policy("click").await?;
            if pre_url.is_some() && post_url.is_some() && pre_url != post_url {
                backend.invalidate_page_refs("main");
            }
            return Ok(BrowserClickResult {
                session_id: session_id.to_string(),
                clicked_selector: None,
                x: Some(px),
                y: Some(py),
            });
        }
        Err(BotBrowserError::Cdp(
            "Provide either a non-empty 'selector' or finite ('x', 'y') coordinates".to_string(),
        ))
    }

    /// Types non-secret text into a focused or selected element; blocks password/OTP inputs and atomic secret fill.
    pub async fn browser_type(
        &self,
        session_id: &str,
        selector: Option<&str>,
        text: &str,
        submit: bool,
    ) -> Result<BrowserTypeResult, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, None).await?;
        let bridge = Arc::clone(backend.bridge());
        if bridge.is_atomic_fill_active() {
            return Err(BotBrowserError::SessionLockedForSecretFill);
        }

        let cleaned_selector = selector.map(str::trim).filter(|s| !s.is_empty());
        if let Some(sel) = cleaned_selector {
            if is_sensitive_selector_hint(sel) {
                return Err(BotBrowserError::Cdp(
                    "Refusing to type into password/OTP selector via browser_type; use vault_request_card or vault_fill so credentials stay zero-knowledge."
                        .to_string(),
                ));
            }
        }

        probe_and_focus_non_sensitive(&bridge, cleaned_selector).await?;
        bridge.insert_text(text).await?;

        if submit {
            if bridge.is_atomic_fill_active() {
                return Err(BotBrowserError::SessionLockedForSecretFill);
            }
            let pre_url = bridge.authoritative_main_frame_url().await.ok();
            bridge.dispatch_enter_key_guarded().await?;
            let (post_url, _) = backend
                .enforce_post_action_origin_policy("browser_type_submit")
                .await?;
            if pre_url.is_some() && post_url.is_some() && pre_url != post_url {
                backend.invalidate_page_refs("main");
            }
        }

        Ok(BrowserTypeResult {
            session_id: session_id.to_string(),
            chars_typed: text.chars().count(),
            submitted: submit,
        })
    }

    /// Captures a PNG screenshot of the session page (rejected during `AtomicFillGuard`).
    pub async fn browser_screenshot(
        &self,
        session_id: &str,
        full_page: bool,
    ) -> Result<Vec<u8>, BotBrowserError> {
        let bridge = self.ensure_session_bridge(session_id, None).await?;
        bridge.capture_screenshot_png(full_page).await
    }

    /// Captures a redacted DOM snapshot (all password/OTP fields forced to `"[REDACTED]"`),
    /// synchronized with `CdpBrowserBackend`'s monotonic `PageRefRegistry`.
    pub async fn tool_browser_snapshot(
        &self,
        session_id: &str,
        selector: Option<&str>,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, None).await?;
        let opts = crate::snapshot_v2::SnapshotCaptureOptions {
            scope: crate::types::SnapshotScope::Viewport,
            root_selector: selector.map(ToString::to_string),
            include_stable_locators: true,
            include_compact_tree: true,
            include_ax_tree: backend.bridge().transport().is_real_browser_transport(),
        };
        backend.snapshot_dom_with_options(&opts).await
    }

    /// Lists non-secret `CredentialMeta` records bound to the active page's true `origin`.
    pub async fn tool_vault_list(
        &self,
        session_id: &str,
    ) -> Result<VaultListResult, BotBrowserError> {
        let bridge = self.ensure_session_bridge(session_id, None).await?;
        let (origin, _, _) = bridge.inspect_true_origin(None).await?;
        let credentials = self.vault.list_for_origin(origin.as_str())?;
        Ok(VaultListResult {
            origin: origin.as_str().to_string(),
            credentials,
        })
    }

    /// Emits a local-only GPUI `VaultLogin` assist card and awaits user submission up to `card_wait_timeout`.
    /// On timeout, drops ONLY the waiter while leaving the card `TimedOutResumable` for late-fill wakeup.
    pub async fn tool_vault_request_card(
        &self,
        session_id: &str,
        task_id: &str,
        chat_id: Option<i64>,
        site_title: &str,
        selectors: LoginFormSelectors,
    ) -> Result<VaultRequestCardResult, BotBrowserError> {
        let bridge = self.ensure_session_bridge(session_id, None).await?;
        let (origin, frame_origin, target_url) = bridge
            .inspect_true_origin(Some(&selectors.password_selector))
            .await?;
        enforce_same_origin_frame(&origin, frame_origin.as_ref())?;

        let card_id = format!("card_{}", Uuid::new_v4().simple());
        let is_high_sensitivity = origin.is_high_sensitivity();
        let suggested_reuse_policy = ReusePolicy::default_for_origin(&origin);
        let created_at_ms = Utc::now().timestamp_millis();

        let payload = AssistCardPayload::VaultLogin {
            card_id: card_id.clone(),
            task_id: task_id.to_string(),
            session_id: session_id.to_string(),
            chat_id,
            origin: origin.as_str().to_string(),
            target_url,
            site_title: site_title.to_string(),
            suggested_reuse_policy,
            is_high_sensitivity,
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            saved_credential_id: None,
            saved_account_hint: None,
            created_at_ms,
        };

        let (tx, rx) = oneshot::channel();
        {
            let mut cards = self.cards.write();
            prune_cards_locked(&mut cards, created_at_ms, MAX_CACHED_CARDS);
            cards.insert(
                card_id.clone(),
                ActiveCardEntry {
                    payload: payload.clone(),
                    waiter: Some(CardWaiter::Login(tx)),
                    context: CardResumeContext::Login { selectors },
                },
            );
        }
        let _ = self.event_tx.send(BotBrowserEvent::UpsertCard(payload));

        match tokio::time::timeout(self.config.card_wait_timeout, rx).await {
            Ok(Ok(Ok(resolution))) => Ok(VaultRequestCardResult {
                status: "saved".to_string(),
                card_id,
                credential_id: Some(resolution.credential_id),
                account_hint: Some(resolution.account_hint),
                origin: origin.as_str().to_string(),
            }),
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_closed)) => Err(BotBrowserError::ApprovalDenied(
                "login assist card waiter closed".to_string(),
            )),
            Err(_elapsed) => {
                self.transition_card_timed_out_resumable(
                    &card_id,
                    chat_id,
                    TIMED_OUT_RESUMABLE_NOTE,
                );
                Ok(VaultRequestCardResult {
                    status: "timed_out_card_still_active".to_string(),
                    card_id,
                    credential_id: None,
                    account_hint: None,
                    origin: origin.as_str().to_string(),
                })
            }
        }
    }

    /// Local-only GPUI callback saving user-entered credentials into the encrypted Vault.
    /// If the originating AI turn already timed out (`TimedOutResumable`), automatically ensures
    /// the browser session is live, navigates back to `target_url`, fills atomically, and fires `TaskWakeupTriggered`.
    pub async fn submit_login_card(
        &self,
        submission: LocalLoginSubmission,
    ) -> Result<LoginSubmissionOutcome, BotBrowserError> {
        let card_id = submission.card_id.clone();
        let (session_id, task_id, chat_id, origin, target_url, selectors) = {
            let cards = self.cards.read();
            let entry = cards
                .get(&card_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(card_id.clone()))?;
            let (session_id, task_id, chat_id, origin, target_url, status) = match &entry.payload {
                AssistCardPayload::VaultLogin {
                    session_id,
                    task_id,
                    chat_id,
                    origin,
                    target_url,
                    status,
                    ..
                } => (
                    session_id.clone(),
                    task_id.clone(),
                    *chat_id,
                    origin.clone(),
                    target_url.clone(),
                    *status,
                ),
                _ => {
                    return Err(BotBrowserError::Cdp(format!(
                        "assist card '{card_id}' is not a VaultLogin card"
                    )));
                }
            };
            if !matches!(
                status,
                AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable
            ) {
                return Err(BotBrowserError::Cdp(format!(
                    "assist card '{card_id}' cannot be submitted in status {status:?}"
                )));
            }
            let selectors = match &entry.context {
                CardResumeContext::Login { selectors } => selectors.clone(),
                _ => {
                    return Err(BotBrowserError::Cdp(format!(
                        "assist card '{card_id}' missing login selectors context"
                    )));
                }
            };
            (session_id, task_id, chat_id, origin, target_url, selectors)
        };

        if submission.password.is_empty() {
            return Err(BotBrowserError::Crypto(
                "password cannot be empty".to_string(),
            ));
        }

        let reuse_policy = if submission.allow_auto_reuse {
            ReusePolicy::AutoReuse
        } else {
            ReusePolicy::ConfirmEveryTime
        };

        let meta = self.vault.store_credential(
            &origin,
            submission.username.as_str(),
            submission.password.as_str(),
            submission.totp_secret.as_deref().map(|s| s.as_str()),
            submission.account_hint.as_deref(),
            Some(reuse_policy),
        )?;
        // Drop Zeroizing submission immediately after Vault encryption.
        drop(submission);

        let active_waiter = {
            let mut cards = self.cards.write();
            let entry = cards
                .get_mut(&card_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(card_id.clone()))?;
            let waiter = entry.waiter.take();
            if waiter.is_some() {
                set_vault_login_saved(
                    &mut entry.payload,
                    AssistCardStatus::SavedAndLoggedIn,
                    None,
                    &meta.credential_id,
                    &meta.account_hint,
                );
            } else {
                set_vault_login_saved(
                    &mut entry.payload,
                    AssistCardStatus::ApprovedAndFilling,
                    Some("正在补填并自动登录…".to_string()),
                    &meta.credential_id,
                    &meta.account_hint,
                );
            }
            waiter
        };

        if let Some(CardWaiter::Login(tx)) = active_waiter {
            self.broadcast_card_status(
                &card_id,
                chat_id,
                AssistCardStatus::SavedAndLoggedIn,
                None,
                Some(meta.credential_id.clone()),
                Some(meta.account_hint.clone()),
                None,
            );
            let _ = tx.send(Ok(LoginWaitResolution {
                credential_id: meta.credential_id.clone(),
                account_hint: meta.account_hint.clone(),
            }));
            return Ok(LoginSubmissionOutcome {
                card_id,
                credential_id: meta.credential_id,
                account_hint: meta.account_hint,
                origin,
                resumed_timed_out_task: false,
                auto_filled: false,
                used_totp: false,
            });
        }

        // Decoupled late-fill auto-wakeup path (original waiter already timed out).
        self.broadcast_card_status(
            &card_id,
            chat_id,
            AssistCardStatus::ApprovedAndFilling,
            Some("正在补填并自动登录…".to_string()),
            Some(meta.credential_id.clone()),
            Some(meta.account_hint.clone()),
            None,
        );

        let parsed_origin = NormalizedOrigin::parse(&origin)?;
        let bridge = self
            .ensure_session_bridge(&session_id, Some(&parsed_origin))
            .await?;

        let fill_attempt: Result<FillSubmitResult, BotBrowserError> = async {
            bridge.navigate(&target_url).await?;
            self.execute_vault_fill_internal(&bridge, &meta.credential_id, &selectors)
                .await
        }
        .await;

        let fill_res = match fill_attempt {
            Ok(res) => res,
            Err(err) => {
                let err_note = format!("凭证已安全保存，但自动登录失败: {err}");
                {
                    let mut cards = self.cards.write();
                    if let Some(entry) = cards.get_mut(&card_id) {
                        set_vault_login_saved(
                            &mut entry.payload,
                            AssistCardStatus::TimedOutResumable,
                            Some(err_note.clone()),
                            &meta.credential_id,
                            &meta.account_hint,
                        );
                    }
                }
                self.broadcast_card_status(
                    &card_id,
                    chat_id,
                    AssistCardStatus::TimedOutResumable,
                    Some(err_note),
                    Some(meta.credential_id.clone()),
                    Some(meta.account_hint.clone()),
                    None,
                );
                return Err(err);
            }
        };

        {
            let mut cards = self.cards.write();
            if let Some(entry) = cards.get_mut(&card_id) {
                set_vault_login_saved(
                    &mut entry.payload,
                    AssistCardStatus::SavedAndLoggedIn,
                    None,
                    &meta.credential_id,
                    &meta.account_hint,
                );
            }
        }
        self.broadcast_card_status(
            &card_id,
            chat_id,
            AssistCardStatus::SavedAndLoggedIn,
            None,
            Some(meta.credential_id.clone()),
            Some(meta.account_hint.clone()),
            None,
        );

        let wakeup = TaskWakeup {
            task_id,
            session_id,
            chat_id,
            target_url,
            origin: origin.clone(),
            credential_id: meta.credential_id.clone(),
            triggered_at_ms: Utc::now().timestamp_millis(),
        };
        let _ = self.wakeup_tx.send(wakeup.clone());
        let _ = self
            .event_tx
            .send(BotBrowserEvent::TaskWakeupTriggered(wakeup));

        Ok(LoginSubmissionOutcome {
            card_id,
            credential_id: meta.credential_id,
            account_hint: meta.account_hint,
            origin,
            resumed_timed_out_task: true,
            auto_filled: true,
            used_totp: fill_res.used_totp,
        })
    }

    /// Atomically decrypts and fills Vault credentials (+ TOTP) after strict origin checks and
    /// `ReusePolicy` enforcement. Never exposes plaintext credentials in its return value.
    pub async fn tool_vault_fill(
        &self,
        session_id: &str,
        task_id: &str,
        chat_id: Option<i64>,
        credential_id: &str,
        selectors: LoginFormSelectors,
    ) -> Result<VaultFillResult, BotBrowserError> {
        let meta = self.vault.get_meta(credential_id)?;
        let bridge = self.ensure_session_bridge(session_id, None).await?;

        // Fail fast on cross-origin prompt injection before emitting any confirmation UI.
        let (page_origin, frame_origin, target_url) = bridge
            .inspect_true_origin(Some(&selectors.password_selector))
            .await?;
        verify_origin_against_meta(&meta.origin, &page_origin, frame_origin.as_ref())?;

        let mut reuse_card_id: Option<String> = None;
        if meta.reuse_policy == ReusePolicy::ConfirmEveryTime {
            let card_id = format!("card_{}", Uuid::new_v4().simple());
            reuse_card_id = Some(card_id.clone());
            let created_at_ms = Utc::now().timestamp_millis();

            let payload = AssistCardPayload::ReuseConfirm {
                card_id: card_id.clone(),
                task_id: task_id.to_string(),
                session_id: session_id.to_string(),
                chat_id,
                credential_id: meta.credential_id.clone(),
                origin: meta.origin.clone(),
                target_url,
                account_hint: meta.account_hint.clone(),
                has_totp: meta.has_totp,
                require_biometric_hint: true,
                status: AssistCardStatus::AwaitingUser,
                status_note: None,
                created_at_ms,
            };

            let (tx, rx) = oneshot::channel();
            {
                let mut cards = self.cards.write();
                prune_cards_locked(&mut cards, created_at_ms, MAX_CACHED_CARDS);
                cards.insert(
                    card_id.clone(),
                    ActiveCardEntry {
                        payload: payload.clone(),
                        waiter: Some(CardWaiter::Reuse(tx)),
                        context: CardResumeContext::Reuse {
                            selectors: selectors.clone(),
                        },
                    },
                );
            }
            let _ = self.event_tx.send(BotBrowserEvent::UpsertCard(payload));

            match tokio::time::timeout(self.config.card_wait_timeout, rx).await {
                Ok(Ok(Ok(true))) => {}
                Ok(Ok(Ok(false))) => {
                    return Err(BotBrowserError::ApprovalDenied(format!(
                        "user denied credential reuse on {}",
                        meta.origin
                    )));
                }
                Ok(Ok(Err(err))) => return Err(err),
                Ok(Err(_closed)) => {
                    return Err(BotBrowserError::ApprovalDenied(
                        "reuse confirmation waiter closed".to_string(),
                    ));
                }
                Err(_elapsed) => {
                    self.transition_card_timed_out_resumable(
                        &card_id,
                        chat_id,
                        REUSE_TIMED_OUT_NOTE,
                    );
                    return Ok(VaultFillResult {
                        status: "approval_timed_out_card_still_active".to_string(),
                        origin: meta.origin,
                        credential_id: meta.credential_id,
                        used_totp: false,
                        card_id: Some(card_id),
                    });
                }
            }
        }

        let fill_res = self
            .execute_vault_fill_internal(&bridge, credential_id, &selectors)
            .await?;

        if let Some(ref cid) = reuse_card_id {
            self.update_card_status(cid, chat_id, AssistCardStatus::Completed, None, None);
        }

        Ok(VaultFillResult {
            status: "filled_and_submitted".to_string(),
            origin: fill_res.origin,
            credential_id: credential_id.to_string(),
            used_totp: fill_res.used_totp,
            card_id: reuse_card_id,
        })
    }

    /// Local-only GPUI callback approving or denying a `ReuseConfirm` card.
    /// Supports both active waiter wakeup and `TimedOutResumable` late-approval auto-fill wakeup.
    pub async fn approve_reuse_card(
        &self,
        card_id: &str,
        approved: bool,
    ) -> Result<ReuseApprovalOutcome, BotBrowserError> {
        let (
            session_id,
            task_id,
            chat_id,
            credential_id,
            origin,
            target_url,
            selectors,
            waiter,
        ) = {
            let mut cards = self.cards.write();
            let entry = cards
                .get_mut(card_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(card_id.to_string()))?;

            let (session_id, task_id, chat_id, credential_id, origin, target_url, status) =
                match &entry.payload {
                    AssistCardPayload::ReuseConfirm {
                        session_id,
                        task_id,
                        chat_id,
                        credential_id,
                        origin,
                        target_url,
                        status,
                        ..
                    } => (
                        session_id.clone(),
                        task_id.clone(),
                        *chat_id,
                        credential_id.clone(),
                        origin.clone(),
                        target_url.clone(),
                        *status,
                    ),
                    _ => {
                        return Err(BotBrowserError::Cdp(format!(
                            "assist card '{card_id}' is not a ReuseConfirm card"
                        )));
                    }
                };

            if !matches!(
                status,
                AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable
            ) {
                return Err(BotBrowserError::Cdp(format!(
                    "assist card '{card_id}' cannot be decided in status {status:?}"
                )));
            }

            let selectors = match &entry.context {
                CardResumeContext::Reuse { selectors, .. } => selectors.clone(),
                _ => {
                    return Err(BotBrowserError::Cdp(format!(
                        "assist card '{card_id}' missing reuse selectors context"
                    )));
                }
            };

            let waiter = entry.waiter.take();
            if approved {
                entry
                    .payload
                    .set_status(AssistCardStatus::ApprovedAndFilling, None);
            } else {
                entry.payload.set_status(
                    AssistCardStatus::Denied,
                    Some("用户已拒绝本次登录".to_string()),
                );
            }

            (
                session_id,
                task_id,
                chat_id,
                credential_id,
                origin,
                target_url,
                selectors,
                waiter,
            )
        };

        if !approved {
            self.broadcast_card_status(
                card_id,
                chat_id,
                AssistCardStatus::Denied,
                Some("用户已拒绝本次登录".to_string()),
                None,
                None,
                None,
            );
            if let Some(CardWaiter::Reuse(tx)) = waiter {
                let _ = tx.send(Ok(false));
            }
            return Ok(ReuseApprovalOutcome {
                card_id: card_id.to_string(),
                credential_id,
                origin,
                approved: false,
                resumed_timed_out_task: false,
                auto_filled: false,
                used_totp: false,
            });
        }

        self.broadcast_card_status(
            card_id,
            chat_id,
            AssistCardStatus::ApprovedAndFilling,
            None,
            None,
            None,
            None,
        );

        if let Some(CardWaiter::Reuse(tx)) = waiter {
            let _ = tx.send(Ok(true));
            return Ok(ReuseApprovalOutcome {
                card_id: card_id.to_string(),
                credential_id,
                origin,
                approved: true,
                resumed_timed_out_task: false,
                auto_filled: false,
                used_totp: false,
            });
        }

        // Timed-out late approval wakeup path.
        let parsed_origin = NormalizedOrigin::parse(&origin)?;
        let bridge = self
            .ensure_session_bridge(&session_id, Some(&parsed_origin))
            .await?;
        let fill_attempt: Result<FillSubmitResult, BotBrowserError> = async {
            bridge.navigate(&target_url).await?;
            self.execute_vault_fill_internal(&bridge, &credential_id, &selectors)
                .await
        }
        .await;

        let fill_res = match fill_attempt {
            Ok(res) => res,
            Err(err) => {
                self.update_card_status(
                    card_id,
                    chat_id,
                    AssistCardStatus::TimedOutResumable,
                    Some(format!("自动登录失败: {err}")),
                    None,
                );
                return Err(err);
            }
        };

        self.update_card_status(card_id, chat_id, AssistCardStatus::Completed, None, None);

        let wakeup = TaskWakeup {
            task_id,
            session_id,
            chat_id,
            target_url,
            origin: origin.clone(),
            credential_id: credential_id.clone(),
            triggered_at_ms: Utc::now().timestamp_millis(),
        };
        let _ = self.wakeup_tx.send(wakeup.clone());
        let _ = self
            .event_tx
            .send(BotBrowserEvent::TaskWakeupTriggered(wakeup));

        Ok(ReuseApprovalOutcome {
            card_id: card_id.to_string(),
            credential_id,
            origin,
            approved: true,
            resumed_timed_out_task: true,
            auto_filled: true,
            used_totp: fill_res.used_totp,
        })
    }

    /// Crops a login QR code element, emits a GPUI `QrLogin` card, silently refreshes it at
    /// `qr_refresh_interval` (default 3s), and resolves immediately when URL redirects or auth cookies appear.
    ///
    /// Hardened against OAuth `?code=`/`token=` leakage (redacted before emitting events or results),
    /// post-login open-redirect/SSRF escapes (origin policy + DNS re-check + `about:blank` reset),
    /// cross-origin upload leakage (`sandbox.on_origin_changed`), and silent `inspect_true_origin`
    /// fallback masking.
    pub async fn tool_human_assist_qr(
        &self,
        session_id: &str,
        task_id: &str,
        chat_id: Option<i64>,
        qr_selector: &str,
        success_url_contains: Option<&str>,
        auth_cookie_names: Vec<String>,
    ) -> Result<QrAssistResult, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, None).await?;
        let bridge = Arc::clone(backend.bridge());
        let (origin, _, initial_url) = bridge.inspect_true_origin(None).await?;
        let initial_cookies = extract_cookie_map(&bridge.get_cookies().await.unwrap_or_default());
        let initial_png = capture_qr_png_with_fallback(&bridge, qr_selector).await?;
        let mut last_valid_png = initial_png.clone();

        let refresh_interval = self.config.qr_refresh_interval.max(Duration::from_millis(5));
        let max_wait = self.config.qr_max_wait.max(refresh_interval);
        let total_secs = max_wait.as_secs().max(1) as u32;
        let refresh_secs = refresh_interval.as_secs().max(1) as u32;

        let card_id = format!("card_{}", Uuid::new_v4().simple());
        let cancel_notify = Arc::new(Notify::new());
        let created_at_ms = Utc::now().timestamp_millis();

        let payload = AssistCardPayload::QrLogin {
            card_id: card_id.clone(),
            task_id: task_id.to_string(),
            session_id: session_id.to_string(),
            chat_id,
            origin: origin.as_str().to_string(),
            target_url: redact_sensitive_url(&initial_url),
            png_bytes: initial_png,
            countdown_secs: total_secs,
            refresh_interval_secs: refresh_secs,
            poll_attempt: 0,
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            redirected_url: None,
            created_at_ms,
        };

        {
            let mut cards = self.cards.write();
            prune_cards_locked(&mut cards, created_at_ms, MAX_CACHED_CARDS);
            cards.insert(
                card_id.clone(),
                ActiveCardEntry {
                    payload: payload.clone(),
                    waiter: None,
                    context: CardResumeContext::Qr {
                        cancel_notify: Arc::clone(&cancel_notify),
                    },
                },
            );
        }
        let _ = self.event_tx.send(BotBrowserEvent::UpsertCard(payload));

        let started = tokio::time::Instant::now();
        let mut poll_attempt = 0u32;
        let mut consecutive_origin_errors = 0u32;

        loop {
            tokio::select! {
                _ = tokio::time::sleep(refresh_interval) => {}
                _ = cancel_notify.notified() => {
                    return Err(BotBrowserError::ApprovalDenied(
                        "QR login cancelled by user".to_string(),
                    ));
                }
            }

            if self.get_card(&card_id).is_some_and(|c| c.status() == AssistCardStatus::Cancelled) {
                return Err(BotBrowserError::ApprovalDenied(
                    "QR login cancelled by user".to_string(),
                ));
            }

            let elapsed = started.elapsed();
            if elapsed >= max_wait {
                self.update_card_status(
                    &card_id,
                    chat_id,
                    AssistCardStatus::Expired,
                    Some("二维码已过期，请点击「打开预览」刷新二维码或重新发起扫码登录".to_string()),
                    None,
                );
                return Ok(QrAssistResult {
                    status: "expired".to_string(),
                    card_id,
                    redirected_url: None,
                    matched_cookie: None,
                    poll_attempts: poll_attempt,
                });
            }

            poll_attempt += 1;

            let current_cookies =
                extract_cookie_map(&bridge.get_cookies().await.unwrap_or_default());
            let matched_cookie =
                detect_new_auth_cookie(&initial_cookies, &current_cookies, &auth_cookie_names);

            // Never silently fall back to `initial_url` when authoritative origin inspection fails.
            let current_url_opt = match bridge.inspect_true_origin(None).await {
                Ok((_, _, url)) => {
                    consecutive_origin_errors = 0;
                    Some(url)
                }
                Err(origin_err) => {
                    consecutive_origin_errors = consecutive_origin_errors.saturating_add(1);
                    if matched_cookie.is_some()
                        || consecutive_origin_errors >= MAX_CONSECUTIVE_QR_ORIGIN_ERRORS
                    {
                        let _ = bridge.navigate_about_blank().await;
                        backend.clear_sandbox_uploads_and_record();
                        let deny = BotBrowserError::OriginDenied {
                            code: "authoritative_origin_unavailable".to_string(),
                            reason: format!(
                                "unable to verify authoritative origin during QR login polling: {origin_err}"
                            ),
                        };
                        backend.record_post_action_block_if_facts(
                            &initial_url,
                            "human_assist_qr",
                            &deny,
                        );
                        self.update_card_status(
                            &card_id,
                            chat_id,
                            AssistCardStatus::Cancelled,
                            Some("无法校验扫码跳转后的页面来源，已中止并重置空白页".to_string()),
                            None,
                        );
                        return Err(deny);
                    }
                    None
                }
            };

            if let Some(current_url) = current_url_opt {
                let url_matched = success_url_contains
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|needle| current_url.contains(needle));
                let url_redirected =
                    url_matched || url_host_or_path_changed(&initial_url, &current_url);

                if url_redirected || matched_cookie.is_some() {
                    let policy_opt = self.origin_policy();
                    let session_allows = self.session_allowed_origins(session_id);
                    let is_real_transport = bridge.transport().is_real_browser_transport();

                    if !current_url.trim().eq_ignore_ascii_case("about:blank") {
                        let policy_check: Result<(), BotBrowserError> =
                            match validate_and_canonicalize_navigation_url(
                                &current_url,
                                policy_opt.as_ref(),
                                &session_allows,
                            ) {
                                Ok((canon, _)) => {
                                    if is_real_transport {
                                        validate_navigation_dns_ips(&canon, policy_opt.as_ref())
                                            .await
                                    } else {
                                        Ok(())
                                    }
                                }
                                Err(err) => Err(err),
                            };
                        if let Err(err) = policy_check {
                            let _ = bridge.navigate_about_blank().await;
                            backend.clear_sandbox_uploads_and_record();
                            if let Some(sandbox) = self.session_sandbox(session_id) {
                                let _ = sandbox.on_origin_changed("about:blank");
                            }
                            backend.record_post_action_block_if_facts(
                                &current_url,
                                "human_assist_qr",
                                &err,
                            );
                            if let Some(facts) = self.host_facts(session_id) {
                                facts.update_current_page(
                                    "about:blank",
                                    Some("about:blank".to_string()),
                                    "",
                                );
                            }
                            self.update_card_status(
                                &card_id,
                                chat_id,
                                AssistCardStatus::Cancelled,
                                Some("扫码登录后落点违反源访问策略，已重置为空白页".to_string()),
                                None,
                            );
                            return Err(err);
                        }
                    }

                    let final_origin = if current_url.trim().eq_ignore_ascii_case("about:blank") {
                        "about:blank".to_string()
                    } else {
                        NormalizedOrigin::parse(&current_url)?.as_str().to_string()
                    };
                    if let Some(sandbox) = self.session_sandbox(session_id) {
                        if let Ok(report) = sandbox.on_origin_changed(&final_origin) {
                            if report.removed_files > 0 {
                                if let Some(facts) = self.host_facts(session_id) {
                                    facts.record_uploads_cleaned(report.removed_files);
                                }
                            }
                        }
                        backend.ingest_sandbox_downloads(Some(&final_origin));
                    }
                    if let Some(facts) = self.host_facts(session_id) {
                        facts.record_origin_observation(
                            "human_assist_qr",
                            &final_origin,
                            &current_url,
                        );
                    }

                    let redacted_url = redact_sensitive_url(&current_url);
                    self.update_card_status(
                        &card_id,
                        chat_id,
                        AssistCardStatus::Completed,
                        None,
                        Some(redacted_url.clone()),
                    );
                    return Ok(QrAssistResult {
                        status: "qr_login_succeeded".to_string(),
                        card_id,
                        redirected_url: Some(redacted_url),
                        matched_cookie,
                        poll_attempts: poll_attempt,
                    });
                }
            }

            let refreshed_png = match capture_qr_png_with_fallback(&bridge, qr_selector).await {
                Ok(png) if !png.is_empty() => {
                    last_valid_png = png.clone();
                    png
                }
                _ => last_valid_png.clone(),
            };
            let countdown_secs = max_wait.saturating_sub(elapsed).as_secs() as u32;
            {
                let mut cards = self.cards.write();
                if let Some(entry) = cards.get_mut(&card_id) {
                    if let AssistCardPayload::QrLogin {
                        ref mut png_bytes,
                        countdown_secs: ref mut cd,
                        poll_attempt: ref mut pa,
                        ..
                    } = entry.payload
                    {
                        *png_bytes = refreshed_png.clone();
                        *cd = countdown_secs;
                        *pa = poll_attempt;
                    }
                }
            }
            let _ = self.event_tx.send(BotBrowserEvent::RefreshQrImage {
                card_id: card_id.clone(),
                chat_id,
                png_bytes: refreshed_png,
                countdown_secs,
                poll_attempt,
            });
        }
    }

    /// Crops a verification/captcha target element, displays a GPUI `ClickCaptcha` card, awaits
    /// normalized `[0.0, 1.0]` clicks from `submit_click_captcha`, re-verifies the authoritative
    /// page origin/path right before dispatching clicks (TOCTOU / clickjacking guard), and enforces
    /// post-click origin policy + sandbox upload cleanup.
    pub async fn tool_human_assist_click(
        &self,
        session_id: &str,
        task_id: &str,
        chat_id: Option<i64>,
        target_selector: &str,
        instruction: &str,
        max_clicks: u8,
    ) -> Result<ClickAssistResult, BotBrowserError> {
        let backend = self.ensure_session_backend(session_id, None).await?;
        let bridge = Arc::clone(backend.bridge());
        let (initial_origin, _, initial_url) = bridge.inspect_true_origin(None).await?;
        let (png_bytes, element_rect) = bridge.capture_element_png(target_selector).await?;
        let max_clicks = max_clicks.max(1);

        let card_id = format!("card_{}", Uuid::new_v4().simple());
        let created_at_ms = Utc::now().timestamp_millis();
        let payload = AssistCardPayload::ClickCaptcha {
            card_id: card_id.clone(),
            task_id: task_id.to_string(),
            session_id: session_id.to_string(),
            chat_id,
            origin: initial_origin.as_str().to_string(),
            target_url: redact_sensitive_url(&initial_url),
            png_bytes,
            element_rect: element_rect.clone(),
            instruction: instruction.to_string(),
            max_clicks,
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            created_at_ms,
        };

        let (tx, rx) = oneshot::channel();
        {
            let mut cards = self.cards.write();
            prune_cards_locked(&mut cards, created_at_ms, MAX_CACHED_CARDS);
            cards.insert(
                card_id.clone(),
                ActiveCardEntry {
                    payload: payload.clone(),
                    waiter: Some(CardWaiter::Click(tx)),
                    context: CardResumeContext::Click,
                },
            );
        }
        let _ = self.event_tx.send(BotBrowserEvent::UpsertCard(payload));

        let points = match tokio::time::timeout(self.config.click_wait_timeout, rx).await {
            Ok(Ok(Ok(pts))) => pts,
            Ok(Ok(Err(err))) => return Err(err),
            Ok(Err(_closed)) => {
                return Err(BotBrowserError::ApprovalDenied(
                    "click captcha waiter closed".to_string(),
                ));
            }
            Err(_elapsed) => {
                self.update_card_status(
                    &card_id,
                    chat_id,
                    AssistCardStatus::Expired,
                    Some("点选验证已超时".to_string()),
                    None,
                );
                return Ok(ClickAssistResult {
                    status: "expired".to_string(),
                    card_id,
                    count: 0,
                    dispatched_points: Vec::new(),
                });
            }
        };

        // Pre-dispatch TOCTOU / Clickjacking guard: re-verify authoritative origin and URL path
        // immediately before dispatching any mouse clicks.
        let (current_origin, _, current_url) = match bridge.inspect_true_origin(None).await {
            Ok(tuple) => tuple,
            Err(err) => {
                self.update_card_status(
                    &card_id,
                    chat_id,
                    AssistCardStatus::Cancelled,
                    Some("点击前无法校验页面来源，已中止点击".to_string()),
                    None,
                );
                return Err(err);
            }
        };

        if current_origin != initial_origin || url_host_or_path_changed(&initial_url, &current_url)
        {
            self.update_card_status(
                &card_id,
                chat_id,
                AssistCardStatus::Cancelled,
                Some("页面在等待点选期间发生跳转，已中止点击以防点击劫持".to_string()),
                None,
            );
            let _ = backend
                .enforce_post_action_origin_policy("human_assist_click_precheck")
                .await;
            let (expected, actual) = if current_origin != initial_origin {
                (
                    initial_origin.as_str().to_string(),
                    current_origin.as_str().to_string(),
                )
            } else {
                (
                    redact_sensitive_url(&initial_url),
                    redact_sensitive_url(&current_url),
                )
            };
            return Err(BotBrowserError::OriginMismatch { expected, actual });
        }

        let mut dispatched = Vec::with_capacity(points.len().min(max_clicks as usize));
        for pt in points.into_iter().take(max_clicks as usize) {
            let coords = bridge
                .dispatch_element_relative_click(&element_rect, pt)
                .await?;
            dispatched.push(coords);
        }

        // Re-verify post-click navigation landing against Origin Policy and wipe `uploads/` on
        // cross-origin transitions.
        if let Err(err) = backend
            .enforce_post_action_origin_policy("human_assist_click")
            .await
        {
            self.update_card_status(
                &card_id,
                chat_id,
                AssistCardStatus::Cancelled,
                Some("点选后页面跳转到受限来源，已重置为空白页".to_string()),
                None,
            );
            return Err(err);
        }

        self.update_card_status(&card_id, chat_id, AssistCardStatus::Completed, None, None);

        Ok(ClickAssistResult {
            status: "clicks_dispatched".to_string(),
            card_id,
            count: dispatched.len(),
            dispatched_points: dispatched,
        })
    }

    /// Local-only GPUI callback submitting normalized `[0.0, 1.0]` click coordinates for `ClickCaptcha`.
    pub async fn submit_click_captcha(
        &self,
        card_id: &str,
        points: Vec<NormalizedClickPoint>,
    ) -> Result<usize, BotBrowserError> {
        if points.is_empty() {
            return Err(BotBrowserError::Cdp(
                "at least one click coordinate is required".to_string(),
            ));
        }
        for (idx, pt) in points.iter().enumerate() {
            if !pt.norm_x.is_finite() || !pt.norm_y.is_finite() {
                return Err(BotBrowserError::Cdp(format!(
                    "click coordinate [{idx}] must be finite values in [0.0, 1.0], got ({}, {})",
                    pt.norm_x, pt.norm_y
                )));
            }
        }

        let clamped: Vec<NormalizedClickPoint> = points.into_iter().map(|p| p.clamped()).collect();
        let count = clamped.len();

        let (waiter, chat_id) = {
            let mut cards = self.cards.write();
            let entry = cards
                .get_mut(card_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(card_id.to_string()))?;

            let (chat_id, status) = match &entry.payload {
                AssistCardPayload::ClickCaptcha {
                    chat_id, status, ..
                } => (*chat_id, *status),
                _ => {
                    return Err(BotBrowserError::Cdp(format!(
                        "assist card '{card_id}' is not a ClickCaptcha card"
                    )));
                }
            };
            if status != AssistCardStatus::AwaitingUser {
                return Err(BotBrowserError::Cdp(format!(
                    "assist card '{card_id}' is not awaiting clicks (status {status:?})"
                )));
            }
            entry
                .payload
                .set_status(AssistCardStatus::ApprovedAndFilling, None);
            (entry.waiter.take(), chat_id)
        };

        self.broadcast_card_status(
            card_id,
            chat_id,
            AssistCardStatus::ApprovedAndFilling,
            None,
            None,
            None,
            None,
        );

        if let Some(CardWaiter::Click(tx)) = waiter {
            let _ = tx.send(Ok(clamped));
            Ok(count)
        } else {
            Err(BotBrowserError::Cdp(format!(
                "assist card '{card_id}' has no active click waiter"
            )))
        }
    }

    /// Cancels an active or timed-out assist card and wakes any pending waiter with `ApprovalDenied`.
    pub async fn cancel_card(&self, card_id: &str) -> Result<(), BotBrowserError> {
        let (chat_id, waiter, qr_notify) = {
            let mut cards = self.cards.write();
            let entry = cards
                .get_mut(card_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(card_id.to_string()))?;
            let chat_id = entry.payload.chat_id();
            entry
                .payload
                .set_status(AssistCardStatus::Cancelled, Some("已取消".to_string()));
            let waiter = entry.waiter.take();
            let qr_notify = match &entry.context {
                CardResumeContext::Qr { cancel_notify } => Some(Arc::clone(cancel_notify)),
                _ => None,
            };
            (chat_id, waiter, qr_notify)
        };

        if let Some(waiter) = waiter {
            match waiter {
                CardWaiter::Login(tx) => {
                    let _ = tx.send(Err(BotBrowserError::ApprovalDenied(
                        "assist card cancelled by user".to_string(),
                    )));
                }
                CardWaiter::Reuse(tx) => {
                    let _ = tx.send(Err(BotBrowserError::ApprovalDenied(
                        "reuse confirmation cancelled by user".to_string(),
                    )));
                }
                CardWaiter::Click(tx) => {
                    let _ = tx.send(Err(BotBrowserError::ApprovalDenied(
                        "click captcha cancelled by user".to_string(),
                    )));
                }
            }
        }
        if let Some(notify) = qr_notify {
            notify.notify_waiters();
        }

        self.broadcast_card_status(
            card_id,
            chat_id,
            AssistCardStatus::Cancelled,
            Some("已取消".to_string()),
            None,
            None,
            None,
        );
        Ok(())
    }

    async fn execute_vault_fill_internal(
        &self,
        bridge: &Arc<CdpBridge>,
        credential_id: &str,
        selectors: &LoginFormSelectors,
    ) -> Result<FillSubmitResult, BotBrowserError> {
        let (page_origin, frame_origin, _href) = bridge
            .inspect_true_origin(Some(&selectors.password_selector))
            .await?;
        let secret = self.vault.decrypt_for_origin(
            credential_id,
            page_origin.as_str(),
            frame_origin.as_ref().map(|o| o.as_str()),
        )?;

        let totp_code = match secret.totp_secret.as_deref() {
            Some(raw) => Some(generate_totp_now(raw)?),
            None => None,
        };

        let res = bridge
            .atomic_fill_and_submit(&page_origin, &secret, totp_code.as_ref(), selectors)
            .await;

        drop(totp_code);
        drop(secret);
        res
    }

    fn transition_card_timed_out_resumable(
        &self,
        card_id: &str,
        chat_id: Option<i64>,
        note: &str,
    ) {
        {
            let mut cards = self.cards.write();
            if let Some(entry) = cards.get_mut(card_id) {
                entry.waiter = None;
                entry
                    .payload
                    .set_status(AssistCardStatus::TimedOutResumable, Some(note.to_string()));
            }
        }
        self.broadcast_card_status(
            card_id,
            chat_id,
            AssistCardStatus::TimedOutResumable,
            Some(note.to_string()),
            None,
            None,
            None,
        );
    }

    fn update_card_status(
        &self,
        card_id: &str,
        chat_id: Option<i64>,
        status: AssistCardStatus,
        note: Option<String>,
        redirected_url: Option<String>,
    ) {
        {
            let mut cards = self.cards.write();
            if let Some(entry) = cards.get_mut(card_id) {
                entry.payload.set_status(status, note.clone());
                if let AssistCardPayload::QrLogin {
                    redirected_url: ref mut redir,
                    ..
                } = entry.payload
                {
                    if redirected_url.is_some() {
                        *redir = redirected_url.clone();
                    }
                }
            }
        }
        self.broadcast_card_status(card_id, chat_id, status, note, None, None, redirected_url);
    }

    /// Upserts an assist card originating from an external/registered browser backend (e.g. WKWebView
    /// or BrowserWorkspace) through the unified `BotBrowserEvent` stream.
    pub fn upsert_external_card(&self, payload: AssistCardPayload) {
        let card_id = payload.card_id().to_string();
        let cancel_notify = Arc::new(Notify::new());
        {
            let mut cards = self.cards.write();
            prune_cards_locked(&mut cards, Utc::now().timestamp_millis(), MAX_CACHED_CARDS);
            cards.insert(
                card_id,
                ActiveCardEntry {
                    payload: payload.clone(),
                    waiter: None,
                    context: CardResumeContext::Qr { cancel_notify },
                },
            );
        }
        let _ = self.event_tx.send(BotBrowserEvent::UpsertCard(payload));
    }

    /// Emits (or deduplicates and updates in-place) an inline Connector reconnect/reauth card
    /// into the local chat transcript via `BotBrowserEvent::UpsertCard`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_connector_action_card(
        &self,
        session_id: impl Into<String>,
        chat_id: Option<i64>,
        app_id: impl Into<String>,
        connector_id: impl Into<String>,
        connector_name: impl Into<String>,
        account_label: Option<String>,
        issue_kind: crate::types::ConnectorIssueKind,
        error_code: Option<String>,
        reason: impl Into<String>,
    ) -> String {
        let app_id_s = app_id.into();
        let connector_id_s = connector_id.into();
        let slug: String = app_id_s
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let card_id = format!("conn_{}_{}", chat_id.unwrap_or(0), slug);
        let payload = AssistCardPayload::ConnectorAction {
            card_id: card_id.clone(),
            session_id: session_id.into(),
            chat_id,
            app_id: app_id_s,
            connector_id: connector_id_s,
            connector_name: connector_name.into(),
            account_label,
            issue_kind,
            error_code,
            reason: reason.into(),
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.upsert_external_card(payload);
        card_id
    }

    /// Marks any pending `ConnectorAction` cards for `app_id` (or matching `connector_id`) as
    /// resolved (e.g. `AssistCardStatus::Completed`) once the user reconnects or refreshes.
    pub fn resolve_connector_action_cards_for_app(
        &self,
        app_id: &str,
        status: AssistCardStatus,
        note: Option<String>,
    ) -> usize {
        let needle = app_id.trim();
        if needle.is_empty() {
            return 0;
        }
        let stripped = needle.strip_prefix("connector:").unwrap_or(needle);
        let connector_prefixed = format!("connector:{stripped}");
        let matches: Vec<(String, Option<i64>)> = {
            let mut cards = self.cards.write();
            let mut out = Vec::new();
            for (cid, entry) in cards.iter_mut() {
                let is_match = match &entry.payload {
                    AssistCardPayload::ConnectorAction {
                        app_id: card_app,
                        connector_id: card_conn,
                        status: cur_status,
                        ..
                    } => {
                        matches!(
                            cur_status,
                            AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable
                        ) && (card_app.eq_ignore_ascii_case(needle)
                            || card_app.eq_ignore_ascii_case(&connector_prefixed)
                            || card_conn.eq_ignore_ascii_case(stripped))
                    }
                    _ => false,
                };
                if is_match {
                    let chat_id = entry.payload.chat_id();
                    entry.payload.set_status(status, note.clone());
                    out.push((cid.clone(), chat_id));
                }
            }
            out
        };
        let count = matches.len();
        for (card_id, chat_id) in matches {
            self.broadcast_card_status(&card_id, chat_id, status, note.clone(), None, None, None);
        }
        count
    }

    /// Broadcasts a QR image refresh for a card managed by an external/registered backend.
    pub fn refresh_external_qr_image(
        &self,
        card_id: &str,
        chat_id: Option<i64>,
        png_bytes: Vec<u8>,
        countdown_secs: u32,
        poll_attempt: u32,
    ) {
        {
            let mut cards = self.cards.write();
            if let Some(entry) = cards.get_mut(card_id) {
                if let AssistCardPayload::QrLogin {
                    png_bytes: ref mut png,
                    countdown_secs: ref mut cd,
                    poll_attempt: ref mut pa,
                    ..
                } = entry.payload
                {
                    *png = png_bytes.clone();
                    *cd = countdown_secs;
                    *pa = poll_attempt;
                }
            }
        }
        let _ = self.event_tx.send(BotBrowserEvent::RefreshQrImage {
            card_id: card_id.to_string(),
            chat_id,
            png_bytes,
            countdown_secs,
            poll_attempt,
        });
    }

    /// Updates status for a card managed by an external/registered backend.
    pub fn update_external_card_status(
        &self,
        card_id: &str,
        chat_id: Option<i64>,
        status: AssistCardStatus,
        note: Option<String>,
        redirected_url: Option<String>,
    ) {
        self.update_card_status(card_id, chat_id, status, note, redirected_url);
    }

    #[allow(clippy::too_many_arguments)]
    fn broadcast_card_status(
        &self,
        card_id: &str,
        chat_id: Option<i64>,
        status: AssistCardStatus,
        status_note: Option<String>,
        saved_credential_id: Option<String>,
        saved_account_hint: Option<String>,
        redirected_url: Option<String>,
    ) {
        if status != AssistCardStatus::AwaitingUser {
            self.reaper_notify.notify_one();
        }
        let _ = self.event_tx.send(BotBrowserEvent::UpdateCardStatus {
            card_id: card_id.to_string(),
            chat_id,
            status,
            status_note,
            saved_credential_id,
            saved_account_hint,
            redirected_url,
        });
    }
}

impl Drop for BotBrowserOrchestrator {
    fn drop(&mut self) {
        self.code_runner_tracker.kill_all();
        self.reaper_notify.notify_waiters();
    }
}

async fn capture_qr_png_with_fallback(
    bridge: &CdpBridge,
    primary_selector: &str,
) -> Result<Vec<u8>, BotBrowserError> {
    if let Ok((png, _)) = bridge.capture_element_png(primary_selector).await {
        if !png.is_empty() {
            return Ok(png);
        }
    }

    const FALLBACK_QR_SELECTORS: &[&str] = &[
        "img[src*='qrcode']",
        "img[src*='qr']",
        "img[alt*='二维码']",
        "img[alt*='QR']",
        ".login__type__container__scan__qrcode",
        ".login_qrcode img",
        ".qrcode img",
        "[class*='qrcode'] img",
        "canvas[class*='qr']",
        ".qrcode",
        "[class*='qrcode']",
    ];
    for sel in FALLBACK_QR_SELECTORS {
        if *sel == primary_selector {
            continue;
        }
        if let Ok((png, _)) = bridge.capture_element_png(sel).await {
            if !png.is_empty() {
                return Ok(png);
            }
        }
    }

    // Final fallback: capture viewport screenshot so the user still gets a scannable login screen.
    bridge.capture_screenshot_png(false).await
}

fn enforce_same_origin_frame(
    page_origin: &NormalizedOrigin,
    frame_origin: Option<&NormalizedOrigin>,
) -> Result<(), BotBrowserError> {
    if let Some(frame) = frame_origin {
        if frame != page_origin {
            return Err(BotBrowserError::FrameOriginMismatch {
                expected: page_origin.as_str().to_string(),
                actual: frame.as_str().to_string(),
            });
        }
    }
    Ok(())
}

fn verify_origin_against_meta(
    expected_origin: &str,
    actual_page: &NormalizedOrigin,
    actual_frame: Option<&NormalizedOrigin>,
) -> Result<(), BotBrowserError> {
    if actual_page.as_str() != expected_origin {
        return Err(BotBrowserError::OriginMismatch {
            expected: expected_origin.to_string(),
            actual: actual_page.as_str().to_string(),
        });
    }
    if let Some(frame) = actual_frame {
        if frame.as_str() != expected_origin {
            return Err(BotBrowserError::FrameOriginMismatch {
                expected: expected_origin.to_string(),
                actual: frame.as_str().to_string(),
            });
        }
    }
    Ok(())
}

fn set_vault_login_saved(
    payload: &mut AssistCardPayload,
    new_status: AssistCardStatus,
    note: Option<String>,
    credential_id: &str,
    account_hint: &str,
) {
    if let AssistCardPayload::VaultLogin {
        status,
        status_note,
        saved_credential_id,
        saved_account_hint,
        ..
    } = payload
    {
        *status = new_status;
        *status_note = note;
        *saved_credential_id = Some(credential_id.to_string());
        *saved_account_hint = Some(account_hint.to_string());
    }
}

fn card_created_at_ms(payload: &AssistCardPayload) -> i64 {
    match payload {
        AssistCardPayload::VaultLogin { created_at_ms, .. }
        | AssistCardPayload::ReuseConfirm { created_at_ms, .. }
        | AssistCardPayload::QrLogin { created_at_ms, .. }
        | AssistCardPayload::ClickCaptcha { created_at_ms, .. }
        | AssistCardPayload::BrowserLivePreview { created_at_ms, .. }
        | AssistCardPayload::ConnectorAction { created_at_ms, .. } => *created_at_ms,
    }
}

fn is_terminal_card_status(status: AssistCardStatus) -> bool {
    matches!(
        status,
        AssistCardStatus::Completed
            | AssistCardStatus::Cancelled
            | AssistCardStatus::Expired
            | AssistCardStatus::SavedAndLoggedIn
    )
}

fn prune_cards_locked(
    cards: &mut HashMap<String, ActiveCardEntry>,
    now_ms: i64,
    max_cards: usize,
) -> usize {
    let before = cards.len();
    cards.retain(|_, entry| {
        if entry.waiter.is_some() {
            return true;
        }
        let age_ms = now_ms.saturating_sub(card_created_at_ms(&entry.payload));
        let status = entry.payload.status();
        if is_terminal_card_status(status) && age_ms > TERMINAL_CARD_TTL_MS {
            return false;
        }
        if status == AssistCardStatus::TimedOutResumable && age_ms > RESUMABLE_CARD_TTL_MS {
            return false;
        }
        true
    });

    if cards.len() > max_cards {
        let mut excess = cards.len() - max_cards;
        let mut candidates: Vec<(u8, i64, String)> = cards
            .iter()
            .filter(|(_, entry)| entry.waiter.is_none())
            .map(|(id, entry)| {
                let tier = if is_terminal_card_status(entry.payload.status()) {
                    0
                } else if entry.payload.status() == AssistCardStatus::TimedOutResumable {
                    1
                } else {
                    2
                };
                (tier, card_created_at_ms(&entry.payload), id.clone())
            })
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, _, id) in candidates {
            if excess == 0 {
                break;
            }
            if cards.remove(&id).is_some() {
                excess -= 1;
            }
        }
    }

    before.saturating_sub(cards.len())
}

fn is_sensitive_selector_hint(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    for marker in [
        "password",
        "passwd",
        "passcode",
        "pwd",
        "one-time-code",
        "totp",
    ] {
        if lower.contains(marker) {
            return true;
        }
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "otp")
}

async fn probe_and_focus_non_sensitive(
    bridge: &Arc<CdpBridge>,
    selector: Option<&str>,
) -> Result<(), BotBrowserError> {
    let sel_json = match selector {
        Some(sel) => serde_json::to_string(sel)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?,
        None => "null".to_string(),
    };
    let script = format!(
        r#"(() => {{
  const sel = {sel_json};
  function deepActiveElement(rootDoc) {{
    let el = rootDoc && rootDoc.activeElement;
    let guard = 0;
    while (el && guard < 16) {{
      guard++;
      if (el.shadowRoot && el.shadowRoot.activeElement) {{
        el = el.shadowRoot.activeElement;
        continue;
      }}
      if (String(el.tagName || "").toLowerCase() === "iframe") {{
        try {{
          const inner = el.contentDocument && el.contentDocument.activeElement;
          if (inner && inner !== el) {{ el = inner; continue; }}
        }} catch (_) {{}}
      }}
      break;
    }}
    return el;
  }}
  function deepQuery(css) {{
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 48) {{
      guard++;
      const root = queue.shift();
      try {{
        const hit = root.querySelector(css);
        if (hit) return hit;
      }} catch (_) {{}}
      let all = [];
      try {{ all = Array.from(root.querySelectorAll("*")); }} catch (_) {{}}
      for (const n of all) {{
        if (n.shadowRoot) queue.push(n.shadowRoot);
        if (String(n.tagName || "").toLowerCase() === "iframe") {{
          try {{ if (n.contentDocument) queue.push(n.contentDocument); }} catch (_) {{}}
        }}
      }}
    }}
    return null;
  }}
  function isEditableEl(el) {{
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const t = String((typeof el.getAttribute === "function" ? el.getAttribute("type") : "") || el.type || "").toLowerCase();
    if (tag === "textarea" || el.isContentEditable) return true;
    return tag === "input" && !["checkbox","radio","button","submit","reset","file","hidden","image","range","color"].includes(t);
  }}
  function unwrapEditable(el) {{
    if (!el || isEditableEl(el)) return el;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "label") {{
      if (el.control && isEditableEl(el.control)) return el.control;
      const forId = el.getAttribute && el.getAttribute("for");
      const doc = el.ownerDocument || document;
      if (forId && doc && doc.getElementById) {{
        const target = doc.getElementById(forId);
        if (target && isEditableEl(target)) return target;
      }}
    }}
    const editableSel = 'input:not([type="hidden"]):not([type="button"]):not([type="submit"]):not([type="reset"]):not([type="checkbox"]):not([type="radio"]), textarea, [contenteditable]:not([contenteditable="false"])';
    try {{
      const inner = (el.querySelector && el.querySelector(editableSel)) || (el.shadowRoot && el.shadowRoot.querySelector(editableSel));
      if (inner && isEditableEl(inner)) return inner;
    }} catch (_) {{}}
    return el;
  }}

  let el = null;
  if (sel) {{
    el = unwrapEditable(deepQuery(sel));
  }} else {{
    el = unwrapEditable(deepActiveElement(document));
    const atag = el ? String(el.tagName || "").toLowerCase() : "";
    if ((!el || atag === "body" || atag === "html") && window.__fabushiLastResolved && window.__fabushiLastResolved.isConnected) {{
      el = unwrapEditable(window.__fabushiLastResolved);
    }}
  }}
  if (sel && !el) return JSON.stringify({{ found: false, sensitive: false }});
  if (!el) return JSON.stringify({{ found: false, sensitive: false, not_editable: true }});
  const tag = String(el.tagName || "").toLowerCase();
  if (!sel && (tag === "body" || tag === "html" || !isEditableEl(el))) {{
    return JSON.stringify({{ found: true, sensitive: false, not_editable: true, active_tag: tag }});
  }}
  const t = String((typeof el.getAttribute === "function" ? el.getAttribute("type") : "") || el.type || "").toLowerCase();
  const ac = String((typeof el.getAttribute === "function" ? el.getAttribute("autocomplete") : "") || "").toLowerCase();
  const nm = String((typeof el.getAttribute === "function" ? el.getAttribute("name") : "") || "").toLowerCase();
  const eid = String((typeof el.getAttribute === "function" ? el.getAttribute("id") : "") || "").toLowerCase();
  const aria = String((typeof el.getAttribute === "function" ? el.getAttribute("aria-label") : "") || "").toLowerCase();
  const ph = String((typeof el.getAttribute === "function" ? el.getAttribute("placeholder") : "") || "").toLowerCase();
  const hay = [ac, nm, eid, aria, ph].join(" ");
  const sensitive = t === "password" || ac.includes("password") || ac === "one-time-code" || /\b(password|passwd|passcode|pwd|totp|otp)\b/.test(hay);
  const disabled = Boolean(el.disabled) || (el.getAttribute && el.getAttribute("aria-disabled") === "true");
  const readonly = Boolean(el.readOnly) || (el.getAttribute && el.getAttribute("aria-readonly") === "true");
  if (!sensitive && (disabled || readonly)) {{
    return JSON.stringify({{ found: true, sensitive: false, disabled, readonly }});
  }}
  if (!sensitive && typeof el.focus === "function") {{
    el.focus();
    window.__fabushiLastResolved = el;
    const doc = el.ownerDocument || document;
    const win = doc.defaultView || window;
    if (sel && (tag === "textarea" || tag === "input") && typeof el.value === "string" && el.value.length > 0) {{
      try {{
        const proto = tag === "textarea" ? win.HTMLTextAreaElement.prototype : win.HTMLInputElement.prototype;
        const desc = proto && Object.getOwnPropertyDescriptor(proto, "value");
        if (desc && typeof desc.set === "function") {{ desc.set.call(el, ""); }} else {{ el.value = ""; }}
        el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
      }} catch (_) {{}}
    }} else if (sel && el.isContentEditable && String(el.textContent || "").length > 0) {{
      try {{
        el.textContent = "";
        el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
      }} catch (_) {{}}
    }}
  }}
  return JSON.stringify({{ found: true, sensitive }});
}})()"#
    );

    let eval_res = bridge.evaluate_script(&script).await?;
    let val = eval_res
        .get("result")
        .and_then(|r| r.get("value"))
        .or_else(|| eval_res.get("value"));
    let parsed_obj: Option<Value> = match val {
        Some(Value::String(s)) => serde_json::from_str(s).ok(),
        Some(v @ Value::Object(_)) => Some(v.clone()),
        _ => None,
    };

    if let Some(obj) = parsed_obj {
        if obj.get("sensitive").and_then(|v| v.as_bool()) == Some(true) {
            return Err(BotBrowserError::Cdp(
                "Refusing to type into password/OTP field via browser_type; use vault_request_card or vault_fill."
                    .to_string(),
            ));
        }
        if selector.is_some() && obj.get("found").and_then(|v| v.as_bool()) == Some(false) {
            return Err(BotBrowserError::Cdp(format!(
                "element not found for selector '{}'",
                selector.unwrap_or_default()
            )));
        }
        if obj.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
            return Err(BotBrowserError::Cdp(
                "Refusing to type into disabled element via browser_type".to_string(),
            ));
        }
        if obj.get("readonly").and_then(|v| v.as_bool()) == Some(true) {
            return Err(BotBrowserError::Cdp(
                "Refusing to type into read-only element via browser_type".to_string(),
            ));
        }
        if obj.get("not_editable").and_then(|v| v.as_bool()) == Some(true) {
            let active_tag = obj
                .get("active_tag")
                .and_then(|v| v.as_str())
                .unwrap_or("none");
            return Err(BotBrowserError::Cdp(format!(
                "No editable element is focused for browser_type (active element: <{active_tag}>); pass a selector or focus an input first."
            )));
        }
    }

    Ok(())
}

fn extract_cookie_map(cookies: &[Value]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for cookie in cookies {
        if let Some(name) = cookie.get("name").and_then(|v| v.as_str()) {
            let val = cookie
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            map.insert(name.to_string(), val);
        }
    }
    map
}

fn detect_new_auth_cookie(
    initial: &HashMap<String, String>,
    current: &HashMap<String, String>,
    auth_cookie_names: &[String],
) -> Option<String> {
    if !auth_cookie_names.is_empty() {
        for name in auth_cookie_names {
            if let Some(cur_val) = current.get(name) {
                if cur_val.is_empty() {
                    continue;
                }
                let changed = match initial.get(name) {
                    None => true,
                    Some(prev) => prev != cur_val,
                };
                if changed {
                    return Some(name.clone());
                }
            }
        }
        return None;
    }

    for (name, cur_val) in current {
        if !cur_val.is_empty() && !initial.contains_key(name) {
            return Some(name.clone());
        }
    }
    None
}

fn url_host_or_path_changed(initial_url: &str, current_url: &str) -> bool {
    if initial_url == current_url {
        return false;
    }
    match (Url::parse(initial_url), Url::parse(current_url)) {
        (Ok(a), Ok(b)) => {
            (
                a.scheme(),
                a.host_str(),
                a.port_or_known_default(),
                a.path(),
            ) != (
                b.scheme(),
                b.host_str(),
                b.port_or_known_default(),
                b.path(),
            )
        }
        _ => initial_url != current_url,
    }
}

struct SessionInitLockPruneGuard<'a> {
    locks: &'a RwLock<HashMap<String, Arc<Mutex<()>>>>,
    session_id: &'a str,
    held_lock: &'a Arc<Mutex<()>>,
    armed: bool,
}

impl Drop for SessionInitLockPruneGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            BotBrowserOrchestrator::prune_init_lock_in_map(
                self.locks,
                self.session_id,
                self.held_lock,
            );
        }
    }
}

#[derive(Debug, Clone)]
struct OrchPageEntry {
    label: String,
    session_id: String,
    opened_by: PageOrigin,
    created_in_task: bool,
}

#[derive(Debug, Clone)]
struct OrchSpaceEntry {
    space_id: u64,
    name: String,
    ownership: String,
    state: RoundSpaceState,
    created_by_user: bool,
    next_page_num: u64,
    pages: Vec<OrchPageEntry>,
}

struct OrchestratorCodeHost<'a> {
    orchestrator: &'a BotBrowserOrchestrator,
    root_session_id: String,
    sandbox: Option<Arc<SessionSandbox>>,
    host_facts: Arc<HostFactsCollector>,
    spaces: parking_lot::Mutex<BTreeMap<u64, OrchSpaceEntry>>,
    next_space_id: parking_lot::Mutex<u64>,
    closed_secondary_sessions: parking_lot::Mutex<Vec<String>>,
}

impl<'a> OrchestratorCodeHost<'a> {
    fn new(
        orchestrator: &'a BotBrowserOrchestrator,
        root_session_id: &str,
        sandbox: Option<Arc<SessionSandbox>>,
        host_facts: Arc<HostFactsCollector>,
    ) -> Self {
        let mut spaces = BTreeMap::new();
        spaces.insert(
            1,
            OrchSpaceEntry {
                space_id: 1,
                name: root_session_id.to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                next_page_num: 2,
                pages: vec![OrchPageEntry {
                    label: "p1".to_string(),
                    session_id: root_session_id.to_string(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            },
        );
        Self {
            orchestrator,
            root_session_id: root_session_id.to_string(),
            sandbox,
            host_facts,
            spaces: parking_lot::Mutex::new(spaces),
            next_space_id: parking_lot::Mutex::new(2),
            closed_secondary_sessions: parking_lot::Mutex::new(Vec::new()),
        }
    }

    async fn cleanup_closed_secondary_sessions(&self) {
        let to_close: Vec<String> = {
            let mut guard = self.closed_secondary_sessions.lock();
            std::mem::take(&mut *guard)
        };
        for sid in to_close {
            if sid != self.root_session_id {
                let _ = self.orchestrator.close_session(&sid).await;
            }
        }
    }

    async fn build_space_info(&self, entry: &OrchSpaceEntry) -> CodeRunnerTaskSpaceInfo {
        let mut pages = Vec::with_capacity(entry.pages.len());
        for p in &entry.pages {
            let title = match self.orchestrator.ensure_session_backend(&p.session_id, None).await {
                Ok(b) => b.page_title().await.unwrap_or_default(),
                Err(_) => String::new(),
            };
            pages.push(RoundStatusPage {
                label: p.label.clone(),
                title,
                target_id: p.session_id.clone(),
                opened_by: p.opened_by,
                created_in_task: p.created_in_task,
            });
        }
        CodeRunnerTaskSpaceInfo {
            space_id: entry.space_id,
            name: entry.name.clone(),
            ownership: entry.ownership.clone(),
            state: entry.state,
            created_by_user: entry.created_by_user,
            pages,
        }
    }

    fn find_space_id(spaces: &BTreeMap<u64, OrchSpaceEntry>, key: &Value) -> Option<u64> {
        if let Some(id) = key.as_u64() {
            return spaces.contains_key(&id).then_some(id);
        }
        if let Some(s) = key.as_str() {
            let trimmed = s.trim();
            if let Ok(id) = trimmed.parse::<u64>() {
                if spaces.contains_key(&id) {
                    return Some(id);
                }
            }
            return spaces
                .values()
                .find(|sp| sp.name.eq_ignore_ascii_case(trimmed))
                .map(|sp| sp.space_id);
        }
        None
    }
}

#[async_trait]
impl BrowserCodeHost for OrchestratorCodeHost<'_> {
    async fn default_space(
        &self,
        preferred_space_id: Option<u64>,
        preferred_space_name: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let snapshot = {
            let mut spaces = self.spaces.lock();
            let id = preferred_space_id.unwrap_or(1);
            let entry = spaces.entry(id).or_insert_with(|| OrchSpaceEntry {
                space_id: id,
                name: preferred_space_name
                    .unwrap_or(&self.root_session_id)
                    .to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                next_page_num: 2,
                pages: vec![OrchPageEntry {
                    label: "p1".to_string(),
                    session_id: self.root_session_id.clone(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            });
            if let Some(name) = preferred_space_name.filter(|s| !s.trim().is_empty()) {
                entry.name = name.trim().to_string();
            }
            entry.clone()
        };
        Ok(self.build_space_info(&snapshot).await)
    }

    async fn list_task_spaces(&self) -> Result<Vec<CodeRunnerTaskSpaceInfo>, BotBrowserError> {
        let entries: Vec<OrchSpaceEntry> = self.spaces.lock().values().cloned().collect();
        let mut out = Vec::with_capacity(entries.len());
        for entry in &entries {
            out.push(self.build_space_info(entry).await);
        }
        Ok(out)
    }

    async fn create_task_space(
        &self,
        name: &str,
        _profile_id: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "createTaskSpace requires a non-empty name".to_string(),
            ));
        }
        let created = {
            let mut spaces = self.spaces.lock();
            if spaces
                .values()
                .any(|s| s.name.eq_ignore_ascii_case(trimmed) && s.state != RoundSpaceState::Closed)
            {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "task space '{trimmed}' already exists"
                )));
            }
            let mut next_id = self.next_space_id.lock();
            let space_id = *next_id;
            *next_id += 1;
            let page_sid = format!("{}::s{space_id}::p1", self.root_session_id);
            let entry = OrchSpaceEntry {
                space_id,
                name: trimmed.to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                next_page_num: 2,
                pages: vec![OrchPageEntry {
                    label: "p1".to_string(),
                    session_id: page_sid,
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            };
            spaces.insert(space_id, entry.clone());
            entry
        };
        let first_sid = created.pages[0].session_id.clone();
        let _ = self.orchestrator.ensure_session_backend(&first_sid, None).await?;
        Ok(self.build_space_info(&created).await)
    }

    async fn use_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let entry = {
            let spaces = self.spaces.lock();
            let Some(id) = Self::find_space_id(&spaces, name_or_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "task space not found: {name_or_id}"
                )));
            };
            let sp = &spaces[&id];
            if sp.state != RoundSpaceState::Ready {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "task space '{}' ({id}) is '{}'",
                    sp.name,
                    sp.state.as_str()
                )));
            }
            sp.clone()
        };
        Ok(self.build_space_info(&entry).await)
    }

    async fn claim_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let entry = {
            let mut spaces = self.spaces.lock();
            let Some(id) = Self::find_space_id(&spaces, name_or_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "task space not found: {name_or_id}"
                )));
            };
            let sp = spaces.get_mut(&id).expect("exists");
            sp.ownership = "agent".to_string();
            sp.state = RoundSpaceState::Ready;
            sp.clone()
        };
        Ok(self.build_space_info(&entry).await)
    }

    async fn take_over_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        self.claim_task_space(name_or_id).await
    }

    async fn list_pages(&self, space_id: u64) -> Result<Vec<CodeRunnerTabSummary>, BotBrowserError> {
        let pages = {
            let spaces = self.spaces.lock();
            let Some(sp) = spaces.get(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            sp.pages.clone()
        };
        let mut out = Vec::with_capacity(pages.len());
        for (i, p) in pages.into_iter().enumerate() {
            let (url, title) = match self.orchestrator.ensure_session_backend(&p.session_id, None).await {
                Ok(b) => (
                    b.current_url().await.unwrap_or_default(),
                    b.page_title().await.unwrap_or_default(),
                ),
                Err(_) => (String::new(), String::new()),
            };
            out.push(CodeRunnerTabSummary {
                label: p.label,
                title,
                target_id: p.session_id,
                opened_by: p.opened_by,
                url,
                active: i == 0,
                created_in_task: p.created_in_task,
            });
        }
        Ok(out)
    }

    async fn new_page(
        &self,
        space_id: u64,
        initial_url: Option<&str>,
    ) -> Result<CodeRunnerTabSummary, BotBrowserError> {
        let page = {
            let mut spaces = self.spaces.lock();
            let Some(sp) = spaces.get_mut(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            let n = sp.next_page_num;
            sp.next_page_num += 1;
            let label = format!("p{n}");
            let session_id = format!("{}::s{space_id}::{label}", self.root_session_id);
            let entry = OrchPageEntry {
                label,
                session_id,
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            };
            sp.pages.push(entry.clone());
            entry
        };
        let backend = self
            .orchestrator
            .ensure_session_backend(&page.session_id, None)
            .await?;
        if let Some(sb) = self.sandbox.as_ref() {
            backend.set_sandbox(Some(Arc::clone(sb)));
        }
        backend.set_host_facts(Some(Arc::clone(&self.host_facts)));
        if let Some(u) = initial_url.filter(|s| !s.trim().is_empty()) {
            let _ = backend.navigate(u).await?;
        }
        let url = backend.current_url().await.unwrap_or_default();
        let title = backend.page_title().await.unwrap_or_default();
        Ok(CodeRunnerTabSummary {
            label: page.label,
            title,
            target_id: page.session_id,
            opened_by: PageOrigin::Agent,
            url,
            active: true,
            created_in_task: true,
        })
    }

    async fn close_page(&self, space_id: u64, label: &str) -> Result<(), BotBrowserError> {
        let removed_sid = {
            let mut spaces = self.spaces.lock();
            let Some(sp) = spaces.get_mut(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            let pos = sp.pages.iter().position(|p| p.label == label).ok_or_else(|| {
                BotBrowserError::ScriptReplay(format!("page '{label}' not found in space {space_id}"))
            })?;
            sp.pages.remove(pos).session_id
        };
        if removed_sid != self.root_session_id {
            let _ = self.orchestrator.close_session(&removed_sid).await;
        }
        Ok(())
    }

    async fn hand_off_space(
        &self,
        space_id: u64,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let entry = {
            let mut spaces = self.spaces.lock();
            let Some(sp) = spaces.get_mut(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            sp.ownership = "user".to_string();
            sp.state = RoundSpaceState::UserControl;
            sp.clone()
        };
        Ok(CodeRunnerTaskSpaceInfo {
            space_id: entry.space_id,
            name: entry.name,
            ownership: entry.ownership,
            state: entry.state,
            created_by_user: entry.created_by_user,
            pages: Vec::new(),
        })
    }

    async fn finish_space(
        &self,
        space_id: u64,
        keep: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let keep_all = keep.as_str().is_some_and(|s| s.eq_ignore_ascii_case("all"));
        let keep_set: std::collections::HashSet<String> = keep
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let (entry, to_close) = {
            let mut spaces = self.spaces.lock();
            let Some(sp) = spaces.get_mut(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            let mut closed = Vec::new();
            if !keep_all {
                sp.pages.retain(|p| {
                    let retain = p.opened_by != PageOrigin::Agent || keep_set.contains(&p.label);
                    if !retain {
                        closed.push(p.session_id.clone());
                    }
                    retain
                });
            }
            if sp.pages.is_empty() {
                sp.state = RoundSpaceState::Closed;
                sp.ownership = "closed".to_string();
            } else {
                sp.state = RoundSpaceState::Finished;
                sp.ownership = "user".to_string();
            }
            (sp.clone(), closed)
        };
        {
            let mut queue = self.closed_secondary_sessions.lock();
            queue.extend(to_close);
        }
        Ok(self.build_space_info(&entry).await)
    }

    async fn resolve_page_backend(
        &self,
        space_id: u64,
        label: &str,
    ) -> Result<Arc<dyn BrowserSessionBackend>, BotBrowserError> {
        let session_id = {
            let spaces = self.spaces.lock();
            let Some(sp) = spaces.get(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown space {space_id}"
                )));
            };
            sp.pages
                .iter()
                .find(|p| p.label == label)
                .map(|p| p.session_id.clone())
                .ok_or_else(|| {
                    BotBrowserError::ScriptReplay(format!(
                        "page '{label}' not found in space {space_id}"
                    ))
                })?
        };
        let backend = self
            .orchestrator
            .ensure_session_backend(&session_id, None)
            .await?;
        Ok(backend as Arc<dyn BrowserSessionBackend>)
    }

    fn sandbox_for_page(&self, _space_id: u64, _label: &str) -> Option<Arc<SessionSandbox>> {
        self.sandbox.clone()
    }

    fn host_facts(&self) -> Option<Arc<HostFactsCollector>> {
        Some(Arc::clone(&self.host_facts))
    }
}

#[cfg(test)]
mod session_init_concurrency_tests {
    use super::*;
    use crate::vault::MemoryMasterKeyStore;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct NoopTransport;

    #[async_trait]
    impl CdpTransport for NoopTransport {
        async fn send_command(
            &self,
            _method: &str,
            _params: Value,
        ) -> Result<Value, BotBrowserError> {
            Ok(serde_json::json!({}))
        }

        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("ws://127.0.0.1:9222/devtools/page/noop".to_string())
        }
    }

    struct GatedFactory {
        create_started: Arc<Notify>,
        create_release: Arc<Notify>,
        gate_session_id: String,
        fail_session_id: String,
        created_count: Arc<AtomicUsize>,
        closed_count: Arc<AtomicUsize>,
        live_count: Arc<AtomicUsize>,
        max_concurrent_live: Arc<AtomicUsize>,
        gate_armed: Arc<AtomicBool>,
    }

    #[async_trait]
    impl SessionTransportFactory for GatedFactory {
        async fn create_transport(
            &self,
            session_id: &str,
            _data_dir: &Path,
            _origin_hint: Option<&NormalizedOrigin>,
            _events: &broadcast::Sender<BotBrowserEvent>,
        ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
            if session_id == self.fail_session_id {
                return Err(BotBrowserError::SidecarStartFailed(
                    "simulated spawn error".to_string(),
                ));
            }
            if session_id == self.gate_session_id
                && self.gate_armed.swap(false, Ordering::AcqRel)
            {
                self.create_started.notify_waiters();
                self.create_release.notified().await;
            }
            self.created_count.fetch_add(1, Ordering::AcqRel);
            let live = self.live_count.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_concurrent_live.fetch_max(live, Ordering::AcqRel);
            Ok(Arc::new(NoopTransport))
        }

        async fn close_transport(
            &self,
            _session_id: &str,
            _transport: Arc<dyn CdpTransport>,
        ) -> Result<(), BotBrowserError> {
            self.live_count.fetch_sub(1, Ordering::AcqRel);
            self.closed_count.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
    }

    #[tokio::test]
    async fn hardening_close_session_serializes_with_inflight_init_and_prunes_locks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = Arc::new(
            CredentialVault::open_in_memory(&MemoryMasterKeyStore::new()).expect("vault"),
        );
        let create_started = Arc::new(Notify::new());
        let create_release = Arc::new(Notify::new());
        let created_count = Arc::new(AtomicUsize::new(0));
        let closed_count = Arc::new(AtomicUsize::new(0));
        let live_count = Arc::new(AtomicUsize::new(0));
        let max_concurrent_live = Arc::new(AtomicUsize::new(0));

        let factory = Arc::new(GatedFactory {
            create_started: Arc::clone(&create_started),
            create_release: Arc::clone(&create_release),
            gate_session_id: "sess-race".to_string(),
            fail_session_id: "sess-fail".to_string(),
            created_count: Arc::clone(&created_count),
            closed_count: Arc::clone(&closed_count),
            live_count: Arc::clone(&live_count),
            max_concurrent_live: Arc::clone(&max_concurrent_live),
            gate_armed: Arc::new(AtomicBool::new(true)),
        });

        let orch = Arc::new(BotBrowserOrchestrator::with_transport_factory(
            OrchestratorConfig {
                data_dir: dir.path().to_path_buf(),
                idle_session_ttl: Duration::ZERO,
                ..Default::default()
            },
            vault,
            factory,
        ));

        // 1. Failed session init must immediately prune `session_init_locks` (zero leak).
        assert!(orch.ensure_session_backend("sess-fail", None).await.is_err());
        assert!(
            orch.session_init_locks.read().is_empty(),
            "failed create_transport must prune session_init_locks"
        );

        // 2. Start slow in-flight init for `sess-race`, then race `close_session("sess-race")`
        //    AND an unrelated `ensure_session_backend("sess-other")` simultaneously.
        let started_fut = create_started.notified();
        let orch_init = Arc::clone(&orch);
        let init_task = tokio::spawn(async move {
            orch_init.ensure_session_backend("sess-race", None).await
        });
        started_fut.await;

        // Unrelated session MUST NOT be blocked behind `sess-race`'s slow spawn!
        let other = tokio::time::timeout(
            Duration::from_millis(250),
            orch.ensure_session_backend("sess-other", None),
        )
        .await
        .expect("unrelated session must not block on slow session spawn")
        .expect("sess-other init");
        assert!(other.bridge().transport().current_endpoint().await.is_ok());

        // Start `close_session("sess-race")` while `init_task` is STILL inside `create_transport`.
        let orch_close = Arc::clone(&orch);
        let close_task = tokio::spawn(async move { orch_close.close_session("sess-race").await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !close_task.is_finished(),
            "close_session must serialize behind in-flight ensure_session_backend"
        );

        // Release `create_transport`; init completes, then `close_session` immediately tears it down.
        create_release.notify_waiters();
        let _ = init_task.await.expect("init task join").expect("init ok");
        close_task.await.expect("close task join").expect("close ok");

        // Closed session MUST NOT be resurrected in `sessions`, `session_backends`, or `session_init_locks`.
        assert!(
            !orch.active_session_ids().await.contains(&"sess-race".to_string()),
            "closed session must never be resurrected by racing init"
        );
        assert!(
            !orch.session_backends.read().contains_key("sess-race"),
            "session_backends must not retain closed session"
        );
        assert!(
            !orch.session_init_locks.read().contains_key("sess-race"),
            "session_init_locks must be pruned after uncontended close"
        );
        assert_eq!(created_count.load(Ordering::Acquire), 2); // sess-other + sess-race
        assert_eq!(closed_count.load(Ordering::Acquire), 1); // sess-race closed cleanly
        assert_eq!(live_count.load(Ordering::Acquire), 1); // only sess-other alive

        // Clean up remaining session via close_all_sessions.
        assert_eq!(orch.close_all_sessions().await, 1);
        assert_eq!(live_count.load(Ordering::Acquire), 0);
        assert!(orch.session_init_locks.read().is_empty());
    }

    #[tokio::test]
    async fn run_workflow_script_app_restores_persists_cookies_and_resumes_after_auth_checkpoint() {
        use crate::script_app::{
            SCRIPT_APP_SCHEMA_VERSION, ScriptStep, WorkflowBrowserScriptStatus,
        };
        use crate::types::BrowserCookie;
        use serde_json::json;

        struct WorkflowCookieTransport {
            current_url: parking_lot::Mutex<String>,
            cookies: parking_lot::Mutex<Vec<Value>>,
            auth_wall: Arc<AtomicBool>,
        }

        #[async_trait]
        impl CdpTransport for WorkflowCookieTransport {
            async fn send_command(
                &self,
                method: &str,
                params: Value,
            ) -> Result<Value, BotBrowserError> {
                match method {
                    "Page.navigate" => {
                        if let Some(u) = params.get("url").and_then(Value::as_str) {
                            *self.current_url.lock() = u.to_string();
                        }
                        let mut jar = self.cookies.lock();
                        if !jar
                            .iter()
                            .any(|c| c.get("name").and_then(Value::as_str) == Some("etax_csrf"))
                        {
                            jar.push(json!({
                                "name": "etax_csrf",
                                "value": "csrf-token-99",
                                "domain": "etax.example.com",
                                "path": "/",
                                "secure": true,
                                "httpOnly": true,
                                "sameSite": "Lax"
                            }));
                        }
                        Ok(json!({ "frameId": "main" }))
                    }
                    "Page.getFrameTree" => {
                        let cur = self.current_url.lock().clone();
                        Ok(json!({ "frameTree": { "frame": { "url": cur } } }))
                    }
                    "Network.setCookies" => {
                        if let Some(arr) = params.get("cookies").and_then(Value::as_array) {
                            let mut jar = self.cookies.lock();
                            for item in arr {
                                jar.push(item.clone());
                            }
                        }
                        Ok(json!({}))
                    }
                    "Network.getCookies" => {
                        Ok(json!({ "cookies": self.cookies.lock().clone() }))
                    }
                    "Page.captureScreenshot" => {
                        // Minimal PNG magic header base64
                        Ok(json!({ "data": "iVBORw0KGgo=" }))
                    }
                    "Runtime.evaluate" => {
                        let expr = params
                            .get("expression")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if expr.contains("document.readyState") {
                            return Ok(json!({ "result": { "value": "complete" } }));
                        }
                        if expr.contains("has_password_input") {
                            let cur = self.current_url.lock().clone();
                            let auth = self.auth_wall.load(Ordering::Acquire);
                            return Ok(json!({
                                "result": {
                                    "value": {
                                        "url": cur,
                                        "origin": "https://etax.example.com",
                                        "title": if auth { "Tax Login" } else { "Tax Dashboard" },
                                        "visible_text_excerpt": if auth { "Please log in" } else { "Ready to declare" },
                                        "has_password_input": auth,
                                        "has_otp_input": false,
                                        "has_card_input": false,
                                        "iframe_origins": []
                                    }
                                }
                            }));
                        }
                        if expr.contains("window.location.href") {
                            let cur = self.current_url.lock().clone();
                            return Ok(json!({ "result": { "value": cur } }));
                        }
                        Ok(json!({
                            "result": {
                                "value": { "filed": true, "period": "2026-12" }
                            }
                        }))
                    }
                    _ => Ok(json!({})),
                }
            }

            async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
                Ok("mock://workflow-cookie".to_string())
            }
        }

        struct SingleTransportFactory(Arc<WorkflowCookieTransport>);

        #[async_trait]
        impl SessionTransportFactory for SingleTransportFactory {
            async fn create_transport(
                &self,
                _session_id: &str,
                _data_dir: &Path,
                _origin_hint: Option<&NormalizedOrigin>,
                _events: &broadcast::Sender<BotBrowserEvent>,
            ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
                Ok(Arc::clone(&self.0) as Arc<dyn CdpTransport>)
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let shot_dir = dir.path().join("shots");
        let vault = Arc::new(
            CredentialVault::open_in_memory(&MemoryMasterKeyStore::new()).expect("memory vault"),
        );
        let auth_wall = Arc::new(AtomicBool::new(true));
        let transport = Arc::new(WorkflowCookieTransport {
            current_url: parking_lot::Mutex::new("about:blank".to_string()),
            cookies: parking_lot::Mutex::new(Vec::new()),
            auth_wall: Arc::clone(&auth_wall),
        });
        let orch = BotBrowserOrchestrator::with_transport_factory(
            OrchestratorConfig {
                data_dir: dir.path().to_path_buf(),
                idle_session_ttl: Duration::ZERO,
                ..Default::default()
            },
            vault,
            Arc::new(SingleTransportFactory(Arc::clone(&transport))),
        );

        // Pre-seed a saved cookie for namespace `tax_company_a` so run_workflow_script_app restores it.
        let seed_cookie = BrowserCookie::new("etax_session", "seed-abc", "etax.example.com");
        orch.profile_store()
            .save_cookies("tax_company_a", None, &[seed_cookie])
            .expect("seed cookies");

        let app = AutomationScriptApp {
            schema_version: SCRIPT_APP_SCHEMA_VERSION,
            app_id: "wf_tax_browser".to_string(),
            slug: "wf-tax-browser".to_string(),
            name: "Monthly Tax Browser Script".to_string(),
            version: "1.0.0".to_string(),
            description: "Zero-LLM browser tax check".to_string(),
            category: "finance".to_string(),
            target_domains: vec!["etax.example.com".to_string()],
            parameters: Vec::new(),
            steps: vec![
                ScriptStep::Navigate {
                    url_template: "https://etax.example.com/declare".to_string(),
                },
                ScriptStep::EvalJs {
                    expression: "(() => ({ filed: true, period: '2026-12' }))()".to_string(),
                    save_as: Some("filing_result".to_string()),
                },
            ],
            required_capabilities: Vec::new(),
            author_id: None,
            source_trace_summary: None,
        };

        // 1. First run restores seed cookie, hits AuthRequired wall, persists updated cookies, and pauses.
        let first_opts = ScriptRunOptions {
            session_namespace: Some("tax_company_a".to_string()),
            screenshot_dir: Some(shot_dir.clone()),
            ..ScriptRunOptions::workflow_default()
        };
        let paused = orch
            .run_workflow_script_app("sess-tax-1", &app, first_opts)
            .await
            .expect("first run pauses cleanly");
        assert_eq!(paused.status, WorkflowBrowserScriptStatus::HumanCheckpoint);
        assert!(paused.is_human_checkpoint());
        assert!(!paused.completed);
        assert!(!paused.used_llm);
        assert_eq!(paused.cookies_restored, 1);
        assert!(paused.cookies_persisted >= 2);
        assert_eq!(paused.resume_step_index, Some(1));
        assert!(paused.screenshot_path.as_ref().is_some_and(|p| p.is_file()));
        assert!(paused.host_facts.is_some());

        // Verify refreshed cookie (`etax_csrf`) was persisted to disk even on checkpoint pause!
        let persisted = orch
            .profile_store()
            .load_cookies("tax_company_a", None)
            .expect("load persisted cookies");
        assert!(
            persisted.iter().any(|c| c.name == "etax_csrf"),
            "refreshed cookies must survive checkpoint pause"
        );

        // 2. Simulate user completing login, then resume from `paused.resume_step_index`.
        auth_wall.store(false, Ordering::Release);
        let resume_opts = ScriptRunOptions {
            session_namespace: Some("tax_company_a".to_string()),
            start_step_index: paused.resume_step_index.unwrap(),
            screenshot_dir: Some(shot_dir),
            ..ScriptRunOptions::workflow_default()
        };
        let done = orch
            .run_workflow_script_app("sess-tax-1", &app, resume_opts)
            .await
            .expect("resumed run completes");
        assert_eq!(done.status, WorkflowBrowserScriptStatus::Completed);
        assert!(done.is_completed());
        assert!(!done.used_llm);
        assert_eq!(
            done.extracted.get("filing_result"),
            Some(&json!({ "filed": true, "period": "2026-12" }))
        );
    }
}
