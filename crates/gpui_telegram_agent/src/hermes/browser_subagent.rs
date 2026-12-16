//! Stateful, privilege-locked browser subagent orchestrator and transport boundary.
//!
//! Architecture:
//! - Main agent delegates web workflows through the high-level `browser_subagent` /
//!   `browser_subagent_close` tools.
//! - Each `bsub_<uuid>` session binds a persistent Hermes sub-session history, a fixed browser
//!   tab session (`browser_session_id`), a role-segregated [`SessionSandbox`], a host-owned
//!   [`HostFactsCollector`], and per-session `AllowOnce` origin approvals.
//! - Subagent turns execute inside an immutable [`LockedToolPolicy::for_browser_subagent`] and
//!   isolated [`SecurityEngine::for_browser_subagent`] (`ApprovalMode::Strict`, `references/`
//!   read-only, `uploads/` explicitly denied).
//! - Idle sessions hold zero running LLM tasks (zero token consumption) and are reaped after
//!   `idle_ttl` unless pinned by active execution, human takeover, or pending domain approval.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use bot_browser::{
    BrowserControlMode, BrowserHostFacts, HostFactsCollector, NormalizedOrigin, SessionSandbox,
    TakeoverReason, is_chrome_tab_id, only_requester, wrap_untrusted_browser_payload,
};
use crate::sync_lock::{Mutex as SyncMutex, RwLock as SyncRwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::browser_session::{BrowserSessionRegistry, MergedBrowserTabEntry};
use super::context::build_browser_subagent_tier1_prompt;
use super::security::SecurityEngine;
use super::toolsets::{HermesToolArtifact, LockedToolPolicy};
use super::{HermesEngine, HermesEngineInner, HermesEvent, HermesTurnRequest};

pub const DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS: usize = 24;
pub const MAX_BROWSER_SUBAGENT_MAX_ITERATIONS: usize = 60;
pub const DEFAULT_BROWSER_SUBAGENT_IDLE_TTL_SECS: u64 = 900;

/// Completion status of a single `browser_subagent` delegation round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSubagentStatus {
    Completed,
    NeedsUserInput,
    Blocked,
    MaxStepsReached,
    Failed,
}

/// Request envelope crossing the main-agent -> browser-subagent boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSubagentRequest {
    pub task: String,
    /// When `None`, allocates a new `bsub_<uuid>` session and dedicated tab.
    /// When `Some(id)`, resumes the existing subagent conversation and bound browser tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_session_id: Option<String>,
    /// Optional initial URL (always enforced by host origin policy and SSRF checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    /// Optional target tab ID (`chrome:<member_hash8>:<device_hash6>:<tab_id>` or built-in CEF tab).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tab_id: Option<String>,
    /// Optional persistent Fingerprint Profile ID (`fp_...`) binding this subagent's CEF tab
    /// to an isolated hardware/OS fingerprint, cookie jar, and vault-sealed proxy bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// Participating requester member IDs for `only_requester` isolation in group chats.
    /// Empty defaults to `[parent_ctx.user_id]` when available.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requesters: Vec<String>,
    /// Host-authorized upload filenames (or source paths) to project into `uploads/`.
    #[serde(default)]
    pub staged_uploads: Vec<String>,
    /// Host-authorized read-only reference filenames (or source paths) to project into `references/`.
    #[serde(default)]
    pub reference_files: Vec<String>,
    /// Per-call iteration cap (defaults to `browser_subagent_max_iterations`, clamped to 1..=60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<usize>,
    /// If true, closes the session and cleans up its temporary sandbox immediately after the turn.
    #[serde(default)]
    pub close_after_turn: bool,
}

/// Resolves the effective requester list for `only_requester` Chrome tab isolation.
pub fn effective_requesters(
    req: &BrowserSubagentRequest,
    parent_ctx: &BrowserSubagentCallContext,
) -> Vec<String> {
    if !req.requesters.is_empty() {
        return req.requesters.clone();
    }
    parent_ctx
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_string()])
        .unwrap_or_default()
}

/// Dynamically wraps untrusted Chrome webpage prose with a fresh random nonce fence.
pub fn fence_chrome_extension_webpage_text(text: &str) -> String {
    wrap_untrusted_browser_payload("chrome_extension_webpage", text)
}

/// Dual-channel response returned by a browser subagent transport:
/// - `untrusted_summary` is prose from the subagent LLM and MUST be dynamically fenced before
///   entering the main agent's context.
/// - `host_facts` is collected directly by the host browser layer and injected out-of-band.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSubagentResponse {
    pub subagent_session_id: String,
    pub browser_session_id: String,
    pub status: BrowserSubagentStatus,
    pub untrusted_summary: String,
    pub host_facts: BrowserHostFacts,
    pub iterations_used: usize,
    #[serde(default)]
    pub artifacts: Vec<HermesToolArtifact>,
}

/// Host call metadata passed alongside a [`BrowserSubagentRequest`].
#[derive(Clone)]
pub struct BrowserSubagentCallContext {
    pub parent_session_id: String,
    pub chat_id: Option<i64>,
    pub bot_id: Option<String>,
    pub user_id: Option<String>,
    pub workspace_root: PathBuf,
    pub active_model: Option<String>,
    pub caller_depth: usize,
    pub cancellation: Arc<AtomicBool>,
    pub parent_event_tx: Option<mpsc::Sender<HermesEvent>>,
    /// Parent session's `SecurityEngine` used to enforce `TirPolicy` before projecting any
    /// host file into the subagent sandbox. When `None`, a strict workspace-confined
    /// `SecurityEngine::new(&workspace_root)` is constructed as a fail-closed fallback.
    pub parent_security: Option<Arc<RwLock<SecurityEngine>>>,
}

/// In-process runtime binding attached to a browser subagent's `HermesTurnRequest` (`#[serde(skip)]`).
#[derive(Clone)]
pub struct BrowserSubagentRuntimeBinding {
    pub subagent_session_id: String,
    pub browser_session_id: String,
    pub sandbox: Arc<SessionSandbox>,
    pub host_facts: Arc<HostFactsCollector>,
    pub session_allowed_origins: Arc<RwLock<HashSet<String>>>,
    pub parent_event_tx: Option<mpsc::Sender<HermesEvent>>,
}

impl std::fmt::Debug for BrowserSubagentRuntimeBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserSubagentRuntimeBinding")
            .field("subagent_session_id", &self.subagent_session_id)
            .field("browser_session_id", &self.browser_session_id)
            .field("sandbox_root", &self.sandbox.root_dir())
            .finish()
    }
}

/// Cloud/desktop extension boundary trait for executing browser subagent tasks.
/// Phase 1 implements [`LocalBrowserSubagentTransport`]; future server deployments may inject
/// a WebSocket-backed reverse-control transport without altering main-agent tool contracts.
pub trait BrowserSubagentTransport: Send + Sync {
    fn run_task<'a>(
        &'a self,
        req: BrowserSubagentRequest,
        parent_ctx: BrowserSubagentCallContext,
    ) -> Pin<Box<dyn Future<Output = Result<BrowserSubagentResponse, String>> + Send + 'a>>;

    fn close_session<'a>(
        &'a self,
        subagent_session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// Stateful per-session record owned by [`BrowserSubagentManager`].
pub struct ManagedBrowserSubagentSession {
    pub subagent_session_id: String,
    pub browser_session_id: String,
    pub owns_browser_tab: bool,
    pub sandbox: Arc<SessionSandbox>,
    pub host_facts: Arc<HostFactsCollector>,
    pub session_allowed_origins: Arc<RwLock<HashSet<String>>>,
    /// Serializes concurrent `browser_subagent` turns targeting the same `subagent_session_id`
    /// so `host_facts`, `uploads/`, and the bound browser tab are never raced.
    turn_lock: Arc<tokio::sync::Mutex<()>>,
    last_active_at: SyncMutex<Instant>,
    pinned_count: AtomicUsize,
}

impl ManagedBrowserSubagentSession {
    pub fn touch(&self) {
        *self.last_active_at.lock() = Instant::now();
    }

    pub fn idle_elapsed(&self) -> Duration {
        self.last_active_at.lock().elapsed()
    }

    pub fn pin(&self) {
        self.pinned_count.fetch_add(1, Ordering::SeqCst);
    }

    pub fn unpin(&self) {
        let mut cur = self.pinned_count.load(Ordering::SeqCst);
        while cur > 0 {
            match self.pinned_count.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned_count.load(Ordering::SeqCst) > 0
    }
}

struct SubagentActivityGuard {
    session: Arc<ManagedBrowserSubagentSession>,
}

impl SubagentActivityGuard {
    fn acquire(session: Arc<ManagedBrowserSubagentSession>) -> Self {
        session.pin();
        session.touch();
        Self { session }
    }
}

impl Drop for SubagentActivityGuard {
    fn drop(&mut self) {
        self.session.touch();
        self.session.unpin();
    }
}

/// RAII guard guaranteeing `uploads/` is wiped even if staging fails mid-way, a task panics,
/// or the parent turn is cancelled/dropped.
struct UploadsCleanupGuard {
    sandbox: Arc<SessionSandbox>,
    host_facts: Arc<HostFactsCollector>,
    active: bool,
}

impl UploadsCleanupGuard {
    fn new(sandbox: Arc<SessionSandbox>, host_facts: Arc<HostFactsCollector>) -> Self {
        Self {
            sandbox,
            host_facts,
            active: true,
        }
    }

    fn cleanup_now(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Ok(cleanup) = self.sandbox.clear_uploads() {
            if cleanup.removed_files > 0 {
                self.host_facts
                    .record_uploads_cleaned(cleanup.removed_files);
            }
        }
    }
}

impl Drop for UploadsCleanupGuard {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

/// Aborts an owned `tokio::task::JoinHandle` if dropped before completion.
struct AbortJoinOnDrop<T> {
    handle: Option<tokio::task::JoinHandle<T>>,
}

impl<T> AbortJoinOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn abort(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }

    fn take(&mut self) -> Option<tokio::task::JoinHandle<T>> {
        self.handle.take()
    }
}

impl<T> Drop for AbortJoinOnDrop<T> {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Releases any blocked human-takeover or domain-approval gates if the subagent turn future
/// is dropped/cancelled mid-flight.
struct SubagentGateCancelOnDrop {
    registry: Arc<BrowserSessionRegistry>,
    browser_session_id: String,
    armed: bool,
}

impl SubagentGateCancelOnDrop {
    fn new(registry: Arc<BrowserSessionRegistry>, browser_session_id: String) -> Self {
        Self {
            registry,
            browser_session_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn trigger_cancel(&self) {
        self.registry
            .origin_approval_gate()
            .cancel_for_session(&self.browser_session_id);
        if let Some(bs) = self.registry.get_session(&self.browser_session_id) {
            bs.user_cancel_ai();
        }
    }
}

impl Drop for SubagentGateCancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.trigger_cancel();
        }
    }
}

/// Manages stateful `bsub_<uuid>` browser subagent sessions, model tiering, iteration budget,
/// idle TTL reaping, and pluggable [`BrowserSubagentTransport`] dispatch.
pub struct BrowserSubagentManager {
    sandbox_base_dir: PathBuf,
    sessions: SyncRwLock<HashMap<String, Arc<ManagedBrowserSubagentSession>>>,
    model_override: SyncRwLock<Option<String>>,
    max_iterations: AtomicUsize,
    idle_ttl: SyncRwLock<Duration>,
    transport: SyncRwLock<Option<Arc<dyn BrowserSubagentTransport>>>,
}

impl BrowserSubagentManager {
    pub fn new(
        sandbox_base_dir: impl Into<PathBuf>,
        model_override: Option<String>,
        max_iterations: usize,
    ) -> Self {
        let clean_model = model_override
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let clamped_iters = if max_iterations == 0 {
            DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS
        } else {
            max_iterations.clamp(1, MAX_BROWSER_SUBAGENT_MAX_ITERATIONS)
        };
        Self {
            sandbox_base_dir: sandbox_base_dir.into(),
            sessions: SyncRwLock::new(HashMap::new()),
            model_override: SyncRwLock::new(clean_model),
            max_iterations: AtomicUsize::new(clamped_iters),
            idle_ttl: SyncRwLock::new(Duration::from_secs(DEFAULT_BROWSER_SUBAGENT_IDLE_TTL_SECS)),
            transport: SyncRwLock::new(None),
        }
    }

    pub fn sandbox_base_dir(&self) -> &Path {
        &self.sandbox_base_dir
    }

    pub fn set_transport(&self, transport: Arc<dyn BrowserSubagentTransport>) {
        *self.transport.write() = Some(transport);
    }

    pub fn transport(&self) -> Option<Arc<dyn BrowserSubagentTransport>> {
        self.transport.read().clone()
    }

    pub fn set_model(&self, model: Option<String>) {
        let clean = model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        *self.model_override.write() = clean;
    }

    pub fn model(&self) -> Option<String> {
        self.model_override.read().clone()
    }

    pub fn set_max_iterations(&self, max_iterations: usize) {
        let clamped = if max_iterations == 0 {
            DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS
        } else {
            max_iterations.clamp(1, MAX_BROWSER_SUBAGENT_MAX_ITERATIONS)
        };
        self.max_iterations.store(clamped, Ordering::SeqCst);
    }

    pub fn max_iterations(&self) -> usize {
        self.max_iterations.load(Ordering::SeqCst)
    }

    pub fn idle_ttl(&self) -> Duration {
        *self.idle_ttl.read()
    }

    pub fn get_session(
        &self,
        subagent_session_id: &str,
    ) -> Option<Arc<ManagedBrowserSubagentSession>> {
        self.sessions.read().get(subagent_session_id).cloned()
    }

    pub fn list_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.sessions.read().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Resolves an existing stateful session or allocates a fresh `bsub_<uuid>` session bound to
    /// an isolated [`SessionSandbox`] and [`HostFactsCollector`].
    pub fn get_or_create_session(
        &self,
        requested_id: Option<&str>,
        registry: Option<&BrowserSessionRegistry>,
    ) -> Result<Arc<ManagedBrowserSubagentSession>, String> {
        self.get_or_create_session_for_chat(requested_id, None, registry)
    }

    /// Chat-isolated variant of [`Self::get_or_create_session`]: never reuses another chat's tab
    /// or an unshared user right-sidebar tab, and tags newly allocated `btab_*` sessions with
    /// `(caller_chat_id, bot_visible = true)` so desktop UI routes them strictly to that bot's sidebar.
    pub fn get_or_create_session_for_chat(
        &self,
        requested_id: Option<&str>,
        caller_chat_id: Option<i64>,
        registry: Option<&BrowserSessionRegistry>,
    ) -> Result<Arc<ManagedBrowserSubagentSession>, String> {
        let cleaned_id = requested_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if let Some(ref existing_id) = cleaned_id {
            if let Some(existing) = self.get_session(existing_id) {
                if !existing.browser_session_id.starts_with("chrome:") {
                    if let Some(reg) = registry {
                        if !reg.can_chat_access_tab(&existing.browser_session_id, caller_chat_id) {
                            return Err(format!(
                                "Browser tab '{}' is isolated from this bot. Drag the tab into this bot first to grant access.",
                                existing.browser_session_id
                            ));
                        }
                    }
                }
                existing.touch();
                return Ok(existing);
            }
        }

        let subagent_session_id = cleaned_id
            .filter(|id| id.starts_with("bsub_"))
            .unwrap_or_else(|| format!("bsub_{}", Uuid::new_v4().simple()));

        // Determine browser_session_id:
        // - If an orchestrator is attached (or a native WKWebView factory is attached), allocate a
        //   dedicated tab session id per subagent so each bot gets its own isolated tab.
        // - Otherwise, if a registered in-app/test backend exists in the registry AND is accessible
        //   to `caller_chat_id`, reuse it.
        let (browser_session_id, owns_browser_tab) = match registry {
            Some(reg) if reg.orchestrator().is_some() || reg.has_native_backend_factory() => (
                format!("btab_{}", subagent_session_id.trim_start_matches("bsub_")),
                true,
            ),
            Some(reg) => {
                if let Some(active_id) = reg.active_session_id_for_chat(caller_chat_id) {
                    if reg.get_session(&active_id).is_some() {
                        (active_id, false)
                    } else {
                        (
                            format!("btab_{}", subagent_session_id.trim_start_matches("bsub_")),
                            true,
                        )
                    }
                } else if let Some(first_id) = reg
                    .list_session_ids()
                    .into_iter()
                    .find(|id| !id.starts_with("chrome:") && reg.can_chat_access_tab(id, caller_chat_id))
                {
                    (first_id, false)
                } else {
                    (
                        format!("btab_{}", subagent_session_id.trim_start_matches("bsub_")),
                        true,
                    )
                }
            }
            None => (
                format!("btab_{}", subagent_session_id.trim_start_matches("bsub_")),
                true,
            ),
        };

        let sandbox = Arc::new(
            SessionSandbox::new(&self.sandbox_base_dir, &subagent_session_id)
                .map_err(|e| format!("Failed creating browser subagent sandbox: {e}"))?,
        );
        let host_facts = Arc::new(HostFactsCollector::new(
            &subagent_session_id,
            &browser_session_id,
        ));

        if let Some(reg) = registry {
            if owns_browser_tab && caller_chat_id.is_some() {
                reg.set_tab_visibility(browser_session_id.clone(), caller_chat_id, true);
            }
            if let Some(orch) = reg.orchestrator() {
                orch.bind_session_sandbox(&browser_session_id, Arc::clone(&sandbox));
            }
        }

        let managed = Arc::new(ManagedBrowserSubagentSession {
            subagent_session_id: subagent_session_id.clone(),
            browser_session_id,
            owns_browser_tab,
            sandbox,
            host_facts,
            session_allowed_origins: Arc::new(RwLock::new(HashSet::new())),
            turn_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_active_at: SyncMutex::new(Instant::now()),
            pinned_count: AtomicUsize::new(0),
        });

        let mut guard = self.sessions.write();
        if let Some(race_existing) = guard.get(&subagent_session_id) {
            return Ok(Arc::clone(race_existing));
        }
        guard.insert(subagent_session_id, Arc::clone(&managed));
        Ok(managed)
    }

    /// Lists built-in CEF tabs merged with the requester's shared personal Chrome tabs,
    /// enforcing `only_requester` isolation (multi-requester group chats never see Chrome tabs).
    pub fn list_visible_tabs_for_requesters(
        &self,
        registry: &BrowserSessionRegistry,
        requesters: &[String],
    ) -> Vec<MergedBrowserTabEntry> {
        registry.list_merged_tabs_for_requesters(requesters)
    }

    /// Lists built-in tabs authorized for `caller_chat_id` merged with requester-eligible Chrome tabs.
    pub fn list_visible_tabs_for_chat(
        &self,
        registry: &BrowserSessionRegistry,
        requesters: &[String],
        caller_chat_id: Option<i64>,
    ) -> Vec<MergedBrowserTabEntry> {
        registry.list_merged_tabs_for_chat(requesters, caller_chat_id)
    }

    /// Resolves or creates a [`ManagedBrowserSubagentSession`] with dual-engine routing:
    /// - When targeting a `chrome:<member_hash8>:<device_hash6>:<tab_id>` tab (or resuming one),
    ///   strictly enforces `only_requester` isolation, binds [`bot_browser::ExtensionBridgeBackend`]
    ///   with this session's authoritative [`HostFactsCollector`], and keeps `owns_browser_tab = false`
    ///   so closing the subagent never closes the user's personal Chrome tab.
    /// - Otherwise falls back cleanly to built-in CEF / registered session allocation.
    pub fn get_or_create_session_for_request(
        &self,
        req: &BrowserSubagentRequest,
        requesters: &[String],
        registry: Option<&BrowserSessionRegistry>,
    ) -> Result<Arc<ManagedBrowserSubagentSession>, String> {
        self.get_or_create_session_for_request_with_chat(req, requesters, None, registry)
    }

    /// Chat-isolated variant of [`Self::get_or_create_session_for_request`]:
    /// - Enforces per-chat visibility on BOTH resumed sessions and explicit built-in `target_tab_id`.
    /// - When `target_tab_id` targets an authorized built-in tab (e.g. a floating browser tab
    ///   dragged into `caller_chat_id`), binds directly to that tab with `owns_browser_tab = false`.
    pub fn get_or_create_session_for_request_with_chat(
        &self,
        req: &BrowserSubagentRequest,
        requesters: &[String],
        caller_chat_id: Option<i64>,
        registry: Option<&BrowserSessionRegistry>,
    ) -> Result<Arc<ManagedBrowserSubagentSession>, String> {
        let cleaned_sub_id = req
            .subagent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let requested_target_tab = req
            .target_tab_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let requested_profile_id = req
            .profile_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if requested_profile_id.is_some()
            && requested_target_tab.is_some_and(|t| t.starts_with("chrome:"))
        {
            return Err(
                "Fingerprint profiles run exclusively inside isolated built-in CEF hosts and cannot be combined with a personal Chrome extension tab."
                    .to_string(),
            );
        }

        if let Some(pid) = requested_profile_id {
            if let Some(reg) = registry {
                let mgr = reg
                    .fingerprint_profile_manager()
                    .or_else(|| reg.orchestrator().and_then(|o| o.fingerprint_profile_manager()));
                if let Some(mgr) = mgr {
                    let rec = mgr
                        .get_profile(pid)
                        .map_err(|e| format!("Fingerprint profile '{pid}' not found: {e}"))?;
                    if !rec.spec.bot_accessible {
                        return Err(format!(
                            "Fingerprint profile '{pid}' has bot_accessible=false and cannot be bound by browser_subagent."
                        ));
                    }
                }
            }
        }

        if let Some(existing_id) = cleaned_sub_id {
            if let Some(existing) = self.get_session(existing_id) {
                if existing.browser_session_id.starts_with("chrome:") {
                    if requested_profile_id.is_some() {
                        return Err(
                            "Cannot bind a fingerprint profile to a Chrome extension subagent session."
                                .to_string(),
                        );
                    }
                    let reg = registry.ok_or_else(|| {
                        "BrowserSessionRegistry required to resume Chrome extension subagent session"
                            .to_string()
                    })?;
                    reg.resolve_chrome_extension_session(
                        requesters,
                        &existing.browser_session_id,
                        Some(Arc::clone(&existing.host_facts)),
                    )
                    .map_err(|e| e.to_string())?;
                } else if let Some(reg) = registry {
                    if !reg.can_chat_access_tab(&existing.browser_session_id, caller_chat_id) {
                        return Err(format!(
                            "Browser tab '{}' is isolated from this bot. Drag the tab into this bot first to grant access.",
                            existing.browser_session_id
                        ));
                    }
                    if let Some(pid) = requested_profile_id {
                        if let Some(existing_sess) = reg.get_session(&existing.browser_session_id) {
                            if existing_sess.backend().backend_kind()
                                == bot_browser::BrowserBackendKind::WkWebView
                            {
                                return Err(format!(
                                    "Subagent tab '{}' is running on WKWebView and cannot bind fingerprint profile '{pid}'.",
                                    existing.browser_session_id
                                ));
                            }
                        }
                        if let Some(existing_pid) =
                            reg.effective_tab_profile_id(&existing.browser_session_id, None)
                        {
                            if existing_pid != pid {
                                return Err(format!(
                                    "Subagent tab '{}' is already bound to fingerprint profile '{existing_pid}' and cannot switch to '{pid}'.",
                                    existing.browser_session_id
                                ));
                            }
                        }
                        reg.set_tab_profile(&existing.browser_session_id, pid);
                        if let Some(orch) = reg.orchestrator() {
                            orch.bind_session_profile(&existing.browser_session_id, pid)
                                .map_err(|e| e.to_string())?;
                        } else if reg.has_native_backend_factory() {
                            return Err(format!(
                                "Fingerprint profile '{pid}' requires an attached BotBrowserOrchestrator (CEF 156 or isolated Chromium CDP); refusing fail-open fallback to WKWebView."
                            ));
                        }
                    }
                }
                existing.touch();
                return Ok(existing);
            }
        }

        let Some(target_tab) = requested_target_tab else {
            let managed =
                self.get_or_create_session_for_chat(cleaned_sub_id, caller_chat_id, registry)?;
            if let (Some(pid), Some(reg)) = (requested_profile_id, registry) {
                if let Some(existing_sess) = reg.get_session(&managed.browser_session_id) {
                    if existing_sess.backend().backend_kind()
                        == bot_browser::BrowserBackendKind::WkWebView
                    {
                        return Err(format!(
                            "Subagent tab '{}' is running on WKWebView and cannot bind fingerprint profile '{pid}'.",
                            managed.browser_session_id
                        ));
                    }
                }
                reg.set_tab_profile(&managed.browser_session_id, pid);
                if let Some(orch) = reg.orchestrator() {
                    orch.bind_session_profile(&managed.browser_session_id, pid)
                        .map_err(|e| e.to_string())?;
                } else if reg.has_native_backend_factory() {
                    return Err(format!(
                        "Fingerprint profile '{pid}' requires an attached BotBrowserOrchestrator (CEF 156 or isolated Chromium CDP); refusing fail-open fallback to WKWebView."
                    ));
                }
            }
            return Ok(managed);
        };

        if !target_tab.starts_with("chrome:") {
            if let Some(reg) = registry {
                if !reg.can_chat_access_tab(target_tab, caller_chat_id) {
                    return Err(format!(
                        "Browser tab '{target_tab}' is isolated from this bot. Drag the tab into this bot first to grant access."
                    ));
                }
            }
            let subagent_session_id = cleaned_sub_id
                .filter(|id| id.starts_with("bsub_"))
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("bsub_{}", Uuid::new_v4().simple()));
            let sandbox = Arc::new(
                SessionSandbox::new(&self.sandbox_base_dir, &subagent_session_id)
                    .map_err(|e| format!("Failed creating browser subagent sandbox: {e}"))?,
            );
            let host_facts = Arc::new(HostFactsCollector::new(&subagent_session_id, target_tab));
            if let Some(reg) = registry {
                if let Some(pid) = requested_profile_id {
                    if let Some(existing_sess) = reg.get_session(target_tab) {
                        if existing_sess.backend().backend_kind()
                            == bot_browser::BrowserBackendKind::WkWebView
                        {
                            return Err(format!(
                                "Browser tab '{target_tab}' is running on WKWebView and cannot bind fingerprint profile '{pid}'."
                            ));
                        }
                    }
                    reg.set_tab_profile(target_tab, pid);
                }
                if let Some(orch) = reg.orchestrator() {
                    orch.bind_session_sandbox(target_tab, Arc::clone(&sandbox));
                    if let Some(pid) = requested_profile_id {
                        orch.bind_session_profile(target_tab, pid)
                            .map_err(|e| e.to_string())?;
                    }
                } else if let Some(pid) = requested_profile_id {
                    if reg.has_native_backend_factory() {
                        return Err(format!(
                            "Fingerprint profile '{pid}' requires an attached BotBrowserOrchestrator (CEF 156 or isolated Chromium CDP); refusing fail-open fallback to WKWebView."
                        ));
                    }
                }
            }
            let managed = Arc::new(ManagedBrowserSubagentSession {
                subagent_session_id: subagent_session_id.clone(),
                browser_session_id: target_tab.to_string(),
                owns_browser_tab: false,
                sandbox,
                host_facts,
                session_allowed_origins: Arc::new(RwLock::new(HashSet::new())),
                turn_lock: Arc::new(tokio::sync::Mutex::new(())),
                last_active_at: SyncMutex::new(Instant::now()),
                pinned_count: AtomicUsize::new(0),
            });
            let mut guard = self.sessions.write();
            if let Some(race_existing) = guard.get(&subagent_session_id) {
                return Ok(Arc::clone(race_existing));
            }
            guard.insert(subagent_session_id, Arc::clone(&managed));
            return Ok(managed);
        }

        if !is_chrome_tab_id(target_tab) {
            return Err(format!(
                "Invalid Chrome extension tab ID '{target_tab}' (expected chrome:<member_hash8>:<device_hash6>:<tab_id>)"
            ));
        }
        if only_requester(requesters).is_none() {
            return Err(
                "Personal Chrome extension tabs are hidden and inaccessible in multi-requester group chats."
                    .to_string(),
            );
        }
        let reg = registry.ok_or_else(|| {
            "BrowserSessionRegistry is not attached for Chrome extension routing".to_string()
        })?;

        let subagent_session_id = cleaned_sub_id
            .filter(|id| id.starts_with("bsub_"))
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("bsub_{}", Uuid::new_v4().simple()));
        let sandbox = Arc::new(
            SessionSandbox::new(&self.sandbox_base_dir, &subagent_session_id)
                .map_err(|e| format!("Failed creating browser subagent sandbox: {e}"))?,
        );
        let host_facts = Arc::new(HostFactsCollector::new(&subagent_session_id, target_tab));

        reg.resolve_chrome_extension_session(
            requesters,
            target_tab,
            Some(Arc::clone(&host_facts)),
        )
        .map_err(|e| e.to_string())?;

        let managed = Arc::new(ManagedBrowserSubagentSession {
            subagent_session_id: subagent_session_id.clone(),
            browser_session_id: target_tab.to_string(),
            owns_browser_tab: false,
            sandbox,
            host_facts,
            session_allowed_origins: Arc::new(RwLock::new(HashSet::new())),
            turn_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_active_at: SyncMutex::new(Instant::now()),
            pinned_count: AtomicUsize::new(0),
        });

        let mut guard = self.sessions.write();
        if let Some(race_existing) = guard.get(&subagent_session_id) {
            return Ok(Arc::clone(race_existing));
        }
        guard.insert(subagent_session_id, Arc::clone(&managed));
        Ok(managed)
    }

    /// Host-side helper to stage raw bytes into a session's `uploads/` directory.
    pub fn stage_upload_bytes(
        &self,
        subagent_session_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        let sess = self
            .get_session(subagent_session_id)
            .ok_or_else(|| format!("Browser subagent session '{subagent_session_id}' not found"))?;
        sess.sandbox
            .stage_upload_bytes(filename, bytes)
            .map_err(|e| e.to_string())
    }

    /// Host-side helper to stage raw bytes into a session's read-only `references/` directory.
    pub fn stage_reference_bytes(
        &self,
        subagent_session_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        let sess = self
            .get_session(subagent_session_id)
            .ok_or_else(|| format!("Browser subagent session '{subagent_session_id}' not found"))?;
        sess.sandbox
            .stage_reference_bytes(filename, bytes)
            .map_err(|e| e.to_string())
    }

    /// Closes a browser subagent session, cleaning up all temporary sandbox directories and
    /// releasing any owned browser tab registration.
    pub fn close_session(
        &self,
        subagent_session_id: &str,
        registry: Option<&BrowserSessionRegistry>,
    ) -> Result<(), String> {
        let Some(removed) = self.sessions.write().remove(subagent_session_id) else {
            return Ok(());
        };
        let _ = removed.sandbox.cleanup_all();
        if let Some(reg) = registry {
            reg.origin_approval_gate()
                .cancel_for_session(&removed.browser_session_id);
            if removed.owns_browser_tab {
                let _ = reg.unregister_backend(&removed.browser_session_id);
                if let Some(orch) = reg.orchestrator() {
                    let _ = orch.close_session(&removed.browser_session_id);
                }
            }
        }
        Ok(())
    }

    /// Reaps idle sessions whose inactivity exceeds `idle_ttl` and are not pinned by an active
    /// run, human takeover, or pending domain approval prompt.
    pub fn reap_idle_sessions(&self, registry: Option<&BrowserSessionRegistry>) -> usize {
        let ttl = self.idle_ttl();
        let candidates: Vec<String> = {
            let guard = self.sessions.read();
            guard
                .values()
                .filter(|sess| {
                    if sess.is_pinned() || sess.idle_elapsed() < ttl {
                        return false;
                    }
                    if let Some(reg) = registry {
                        if reg
                            .origin_approval_gate()
                            .has_pending_for_subagent_session(&sess.subagent_session_id)
                            || reg
                                .origin_approval_gate()
                                .has_pending_for_browser_session(&sess.browser_session_id)
                        {
                            return false;
                        }
                        if let Some(bs) = reg.get_session(&sess.browser_session_id) {
                            if matches!(
                                bs.control_mode(),
                                BrowserControlMode::WaitingForTakeover { .. }
                                    | BrowserControlMode::UserTakeover { .. }
                            ) {
                                return false;
                            }
                        }
                    }
                    true
                })
                .map(|s| s.subagent_session_id.clone())
                .collect()
        };

        let mut reaped = 0usize;
        for sid in candidates {
            if self.close_session(&sid, registry).is_ok() {
                reaped += 1;
            }
        }
        reaped
    }
}

/// Default local transport executing the browser subagent inside the host `HermesEngine` with
/// immutable tool locking and isolated `SecurityEngine`.
pub struct LocalBrowserSubagentTransport {
    engine: Weak<HermesEngineInner>,
    manager: Arc<BrowserSubagentManager>,
}

impl LocalBrowserSubagentTransport {
    pub(crate) fn new(
        engine: Weak<HermesEngineInner>,
        manager: Arc<BrowserSubagentManager>,
    ) -> Self {
        Self { engine, manager }
    }
}

fn validate_host_projection_source(
    workspace_root: &Path,
    parent_security: Option<&Arc<RwLock<SecurityEngine>>>,
    raw_entry: &str,
) -> Result<PathBuf, String> {
    let raw_path = Path::new(raw_entry);

    // 1. Validate against parent session's TirPolicy (or strict workspace-confined fallback).
    let validated = if let Some(sec_lock) = parent_security {
        let sec = sec_lock
            .read()
            .map_err(|_| "Parent SecurityEngine lock poisoned".to_string())?;
        sec.validate_path(raw_path)?
    } else {
        SecurityEngine::new(workspace_root).validate_path(raw_path)?
    };

    // 2. Reject symlink sources (and any relative component traversing a symlink) before copying.
    let expanded = gpui_telegram_core::shell_env::expand_leading_tilde(raw_entry);
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        workspace_root.join(&expanded)
    };
    let cand_meta = std::fs::symlink_metadata(&candidate)
        .map_err(|e| format!("Cannot inspect host source file '{raw_entry}': {e}"))?;
    if cand_meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing to project symlink '{raw_entry}' into browser subagent sandbox"
        ));
    }
    if !cand_meta.is_file() {
        return Err(format!("Host source '{raw_entry}' is not a regular file"));
    }

    // For relative paths inside workspace_root, also verify no intermediate path component is a symlink.
    if !Path::new(raw_entry).is_absolute() && !raw_entry.starts_with('~') {
        let mut probe = workspace_root.to_path_buf();
        for comp in Path::new(raw_entry).components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    return Err(format!(
                        "Refusing relative parent traversal '..' in sandbox projection '{raw_entry}'"
                    ));
                }
                std::path::Component::Normal(seg) => {
                    probe.push(seg);
                    let meta = std::fs::symlink_metadata(&probe).map_err(|e| {
                        format!("Cannot inspect path component '{}': {e}", probe.display())
                    })?;
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "Refusing to traverse symlink component '{}' while projecting '{raw_entry}'",
                            probe.display()
                        ));
                    }
                }
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {}
            }
        }
    }

    // 3. Re-validate the canonicalized file path against TirPolicy to catch any symlinked ancestors.
    let canon = std::fs::canonicalize(&validated)
        .map_err(|e| format!("Cannot canonicalize host source file '{raw_entry}': {e}"))?;
    let canon_meta = std::fs::symlink_metadata(&canon)
        .map_err(|e| format!("Cannot inspect canonical host source '{raw_entry}': {e}"))?;
    if !canon_meta.is_file() {
        return Err(format!("Host source '{raw_entry}' is not a regular file"));
    }
    if let Some(sec_lock) = parent_security {
        let sec = sec_lock
            .read()
            .map_err(|_| "Parent SecurityEngine lock poisoned".to_string())?;
        sec.validate_path(&canon)?;
    } else {
        SecurityEngine::new(workspace_root).validate_path(&canon)?;
    }

    Ok(canon)
}

fn project_host_file_into_sandbox(
    sandbox: &SessionSandbox,
    workspace_root: &Path,
    parent_security: Option<&Arc<RwLock<SecurityEngine>>>,
    entry: &str,
    for_upload: bool,
) -> Result<String, String> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err("Empty filename in sandbox staging list".into());
    }
    // 1. Already staged inside the role directory as a single-segment filename.
    if !trimmed.contains('/') && !trimmed.contains('\\') {
        let existing = if for_upload {
            sandbox.resolve_upload_file(trimmed)
        } else {
            sandbox.resolve_reference_file(trimmed)
        };
        if existing.is_ok() {
            return Ok(trimmed.to_string());
        }
    }

    // 2. Project an existing host file ONLY after passing parent TirPolicy + no-symlink checks.
    let src_path = validate_host_projection_source(workspace_root, parent_security, trimmed)?;
    let staged_path = if for_upload {
        sandbox
            .stage_upload_from_path(&src_path, None)
            .map_err(|e| format!("Failed staging upload '{trimmed}': {e}"))?
    } else {
        sandbox
            .stage_reference_from_path(&src_path, None)
            .map_err(|e| format!("Failed staging reference '{trimmed}': {e}"))?
    };
    staged_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(ToString::to_string)
        .ok_or_else(|| format!("Staged file '{trimmed}' has invalid UTF-8 filename"))
}

fn extract_step_target(tool_name: &str, arguments: &Value) -> Option<String> {
    let obj = arguments.as_object()?;
    for key in [
        "url",
        "filename",
        "path",
        "selector",
        "ref_id",
        "root_ref",
        "text_anchor",
        "aria_label",
        "reason",
        "key",
        "space_name",
        "space_id",
        "tab_id",
        "action",
    ] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.chars().take(160).collect());
            }
        }
    }
    if tool_name == "browser_code" {
        if let Some(code) = obj
            .get("code")
            .or_else(|| obj.get("script"))
            .and_then(Value::as_str)
        {
            let lines = code.lines().count().max(1);
            return Some(format!("JS script ({lines} lines)"));
        }
    }
    if tool_name == "browser_evaluate" {
        if let Some(expr) = obj
            .get("expression")
            .or_else(|| obj.get("script"))
            .and_then(Value::as_str)
        {
            let trimmed = expr.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.chars().take(120).collect());
            }
        }
    }
    if tool_name == "browser_run" {
        if let Some(steps) = obj.get("steps").and_then(Value::as_array) {
            return Some(format!("{} step(s)", steps.len()));
        }
    }
    if tool_name == "browser_dialog" {
        if let Some(accept) = obj.get("accept").and_then(Value::as_bool) {
            return Some(if accept { "accept" } else { "dismiss" }.to_string());
        }
    }
    if tool_name == "browser_upload_file" {
        if let Some(arr) = obj.get("files").and_then(Value::as_array) {
            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if !joined.is_empty() {
                return Some(joined.join(", "));
            }
        }
    }
    None
}

impl BrowserSubagentTransport for LocalBrowserSubagentTransport {
    fn run_task<'a>(
        &'a self,
        req: BrowserSubagentRequest,
        parent_ctx: BrowserSubagentCallContext,
    ) -> Pin<Box<dyn Future<Output = Result<BrowserSubagentResponse, String>> + Send + 'a>> {
        Box::pin(async move {
        let Some(inner) = self.engine.upgrade() else {
            return Err("HermesEngine dropped before browser subagent execution".into());
        };
        let engine = HermesEngine { inner };
        let registry = engine.browser_registry();

        // Opportunistically reap expired idle sessions before creating or resuming.
        let _ = self.manager.reap_idle_sessions(Some(&registry));

        let requesters = effective_requesters(&req, &parent_ctx);
        let managed = self
            .manager
            .get_or_create_session_for_request_with_chat(
                &req,
                &requesters,
                parent_ctx.chat_id,
                Some(&registry),
            )?;
        let is_chrome_tab = managed.browser_session_id.starts_with("chrome:");
        let _activity_guard = SubagentActivityGuard::acquire(Arc::clone(&managed));
        // Serialize concurrent calls targeting the same `subagent_session_id` while remaining
        // immediately responsive to parent turn cancellation via event-driven Notify, bounded by
        // a 15s safety deadline so a wedged prior turn can never deadlock follow-up turns forever.
        let _turn_lock_guard = {
            let cancel_ref = &parent_ctx.cancellation;
            let lock_fut = managed.turn_lock.lock();
            tokio::pin!(lock_fut);
            let lock_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                let cancel_notified = super::cancel_signal_notify().notified();
                tokio::pin!(cancel_notified);
                cancel_notified.as_mut().enable();
                if cancel_ref.load(Ordering::SeqCst) {
                    return Err("CANCELLED: parent turn cancelled while waiting for browser subagent session lock".into());
                }
                if tokio::time::Instant::now() >= lock_deadline {
                    return Err("BUSY: previous browser subagent turn did not release its session lock within 15s; please retry or stop the active browser task".into());
                }
                tokio::select! {
                    biased;
                    guard = &mut lock_fut => break guard,
                    _ = &mut cancel_notified => {}
                    _ = tokio::time::sleep_until(lock_deadline) => {
                        return Err("BUSY: previous browser subagent turn did not release its session lock within 15s; please retry or stop the active browser task".into());
                    }
                }
            }
        };

        // Reset per-turn host facts while retaining session identity and current page state.
        managed.host_facts.reset_turn_events();

        // When attaching to an already-open user tab (`!owns_browser_tab`), seed `session_allowed_origins`
        // with the tab's currently loaded public http(s) origin ONLY when `evaluate_origin_policy`
        // yields `NeedsApproval` (strictly NEVER overriding `Deny`, blocklists, or SSRF/loopback rules).
        if !managed.owns_browser_tab {
            if let Some(bs) = registry.get_session(&managed.browser_session_id) {
                if let Ok(Ok(cur_url)) =
                    tokio::time::timeout(Duration::from_secs(2), bs.backend().current_url()).await
                {
                    let trimmed_url = cur_url.trim();
                    if !trimmed_url.is_empty() && !trimmed_url.eq_ignore_ascii_case("about:blank") {
                        let policy = registry.origin_policy();
                        let existing_allows: Vec<String> = managed
                            .session_allowed_origins
                            .read()
                            .map(|g| g.iter().cloned().collect())
                            .unwrap_or_default();
                        if let browser_policy::OriginDecision::NeedsApproval { origin, .. } =
                            browser_policy::evaluate_origin_policy(
                                trimmed_url,
                                &policy,
                                &existing_allows,
                            )
                        {
                            if let Ok(mut guard) = managed.session_allowed_origins.write() {
                                guard.insert(origin.clone());
                            }
                            bs.allow_session_origin(&origin);
                        }
                    }
                }
            }
        }

        // Arm RAII uploads cleanup BEFORE projecting any files so partial staging failures,
        // panics, or cancellation can NEVER leave sensitive files stranded in `uploads/`.
        let mut uploads_cleanup_guard = UploadsCleanupGuard::new(
            Arc::clone(&managed.sandbox),
            Arc::clone(&managed.host_facts),
        );

        // Project any host-authorized upload files and read-only reference files into the sandbox.
        let mut staged_upload_names: Vec<String> = Vec::new();
        for item in &req.staged_uploads {
            let clean_name = project_host_file_into_sandbox(
                &managed.sandbox,
                &parent_ctx.workspace_root,
                parent_ctx.parent_security.as_ref(),
                item,
                true,
            )?;
            staged_upload_names.push(clean_name);
        }
        // Also surface any files previously staged directly on the sandbox for this turn.
        if let Ok(existing_uploads) = managed.sandbox.list_uploads() {
            for name in existing_uploads {
                if !staged_upload_names.contains(&name) {
                    staged_upload_names.push(name);
                }
            }
        }

        let mut reference_names: Vec<String> = Vec::new();
        for item in &req.reference_files {
            let clean_name = project_host_file_into_sandbox(
                &managed.sandbox,
                &parent_ctx.workspace_root,
                parent_ctx.parent_security.as_ref(),
                item,
                false,
            )?;
            reference_names.push(clean_name);
        }
        if let Ok(existing_refs) = managed.sandbox.list_references() {
            for name in existing_refs {
                if !reference_names.contains(&name) {
                    reference_names.push(name);
                }
            }
        }

        // Emit initial lifecycle step so desktop UI can slide open SidePanelPaneKind::Browser immediately.
        if let Some(ref parent_tx) = parent_ctx.parent_event_tx {
            let _ = parent_tx
                .send(HermesEvent::BrowserSubagentStep {
                    subagent_session_id: managed.subagent_session_id.clone(),
                    browser_session_id: managed.browser_session_id.clone(),
                    step_index: 0,
                    operation: "browser_subagent_start".to_string(),
                    target: req.start_url.clone(),
                    status: "started".to_string(),
                    screenshot_path: None,
                })
                .await;
        }

        // Build isolated strict SecurityEngine & immutable LockedToolPolicy.
        let scoped_security = Arc::new(SecurityEngine::for_browser_subagent(
            managed.sandbox.references_dir(),
            managed.sandbox.uploads_dir(),
        ));
        let locked_policy = LockedToolPolicy::for_browser_subagent();

        // Model tiering: explicit browser_subagent_model overrides parent model; None inherits parent.
        let effective_model = self.manager.model().or_else(|| {
            parent_ctx
                .active_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });

        let max_iters = req
            .max_iterations
            .unwrap_or_else(|| self.manager.max_iterations())
            .clamp(1, MAX_BROWSER_SUBAGENT_MAX_ITERATIONS);

        let subagent_system_prompt = build_browser_subagent_tier1_prompt(
            &managed.browser_session_id,
            &staged_upload_names,
            &reference_names,
        );

        let mut prompt_lines = vec![req.task.trim().to_string()];
        if let Some(ref start_url) = req.start_url {
            let trimmed = start_url.trim();
            if !trimmed.is_empty() {
                prompt_lines.push(format!("Starting URL: {trimmed}"));
            }
        }
        if is_chrome_tab {
            prompt_lines.push(
                "Bound to user's shared Chrome extension tab: password/secret autofill and Vault secret submission are strictly disabled. If sign-in is required, pause and instruct the user to enter credentials directly in Chrome."
                    .to_string(),
            );
        } else {
            let chrome_tabs: Vec<String> = self
                .manager
                .list_visible_tabs_for_chat(&registry, &requesters, parent_ctx.chat_id)
                .into_iter()
                .filter(|t| t.is_chrome_extension)
                .take(12)
                .map(|t| {
                    format!(
                        "{} ({})",
                        t.tab_id,
                        t.url.as_deref().unwrap_or("about:blank")
                    )
                })
                .collect();
            if !chrome_tabs.is_empty() {
                prompt_lines.push(format!(
                    "Requester's shared Chrome tabs available (single-requester only): {}",
                    chrome_tabs.join(", ")
                ));
            }
        }
        if !staged_upload_names.is_empty() {
            prompt_lines.push(format!(
                "Host-staged upload filenames available for `browser_upload_file` ONLY (DO NOT attempt to read them): {}",
                staged_upload_names.join(", ")
            ));
        }
        if !reference_names.is_empty() {
            prompt_lines.push(format!(
                "Read-only reference files available via `read_reference_file`: {}",
                reference_names.join(", ")
            ));
        }
        let subagent_prompt = prompt_lines.join("\n");

        let runtime_binding = BrowserSubagentRuntimeBinding {
            subagent_session_id: managed.subagent_session_id.clone(),
            browser_session_id: managed.browser_session_id.clone(),
            sandbox: Arc::clone(&managed.sandbox),
            host_facts: Arc::clone(&managed.host_facts),
            session_allowed_origins: Arc::clone(&managed.session_allowed_origins),
            parent_event_tx: parent_ctx.parent_event_tx.clone(),
        };

        let child_cancel_flag = Arc::new(AtomicBool::new(
            parent_ctx.cancellation.load(Ordering::SeqCst),
        ));
        let child_req = HermesTurnRequest {
            session_id: Some(managed.subagent_session_id.clone()),
            chat_id: parent_ctx.chat_id,
            bot_id: parent_ctx.bot_id.clone(),
            bot_name: None,
            user_id: parent_ctx.user_id.clone(),
            source: "browser_subagent".to_string(),
            prompt: subagent_prompt,
            model: effective_model,
            system_prompt: Some(subagent_system_prompt),
            thinking_budget_tokens: None,
            preset: None,
            adaptive_toolsets: None,
            max_iterations: Some(max_iters),
            max_tokens: None,
            temperature: None,
            skip_slash_commands: true,
            caller_depth: parent_ctx.caller_depth.saturating_add(1),
            caller_allowed_chat_ids: None,
            caller_is_admin: false,
            caller_owns_bot: Some(false),
            images: Vec::new(),
            bound_miniapps: Vec::new(),
            structured_context_sections: Vec::new(),
            scoped_security: Some(scoped_security),
            locked_tool_policy: Some(locked_policy),
            browser_subagent_runtime: Some(runtime_binding),
            parent_cancel_flags: vec![Arc::clone(&parent_ctx.cancellation)],
            external_cancel_flag: Some(Arc::clone(&child_cancel_flag)),
            ..Default::default()
        };

        let parent_tx_opt = parent_ctx.parent_event_tx.clone();
        let sub_sid_for_task = managed.subagent_session_id.clone();
        let browser_sid_for_task = managed.browser_session_id.clone();
        let host_facts_for_task = Arc::clone(&managed.host_facts);
        let parent_cancel = Arc::clone(&parent_ctx.cancellation);
        let child_cancel_for_task = Arc::clone(&child_cancel_flag);
        let registry_for_task = Arc::clone(&registry);

        let mut gate_cancel_guard = SubagentGateCancelOnDrop::new(
            Arc::clone(&registry),
            managed.browser_session_id.clone(),
        );

        // Spawn on tokio to break mutual async recursion between HermesEngine::run_agent_loop and tools.
        let mut spawned_guard = AbortJoinOnDrop::new(tokio::spawn(async move {
            if parent_cancel.load(Ordering::SeqCst) {
                child_cancel_for_task.store(true, Ordering::SeqCst);
                super::broadcast_cancel_signal();
                registry_for_task
                    .origin_approval_gate()
                    .cancel_for_session(&browser_sid_for_task);
                if let Some(bs) = registry_for_task.get_session(&browser_sid_for_task) {
                    bs.user_cancel_ai();
                }
                return Ok::<(String, usize, Option<String>), String>((
                    String::new(),
                    0,
                    Some("CANCELLED: parent turn cancelled".into()),
                ));
            }

            let (mut rx, turn_handle) = engine
                .run_turn_stream_with_handle(child_req)
                .await
                .map_err(|e| e.to_string())?;
            let mut turn_guard = AbortJoinOnDrop::new(turn_handle);

            let mut step_counter = 0usize;
            let mut active_step_by_call: HashMap<String, (usize, String, Option<String>)> =
                HashMap::new();
            let mut final_text = String::new();
            let mut iterations_used = 0usize;
            let mut error_msg: Option<String> = None;

            loop {
                let cancel_notified = super::cancel_signal_notify().notified();
                tokio::pin!(cancel_notified);
                cancel_notified.as_mut().enable();

                if parent_cancel.load(Ordering::SeqCst) {
                    child_cancel_for_task.store(true, Ordering::SeqCst);
                    super::broadcast_cancel_signal();
                    turn_guard.abort();
                    registry_for_task
                        .origin_approval_gate()
                        .cancel_for_session(&browser_sid_for_task);
                    if let Some(bs) = registry_for_task.get_session(&browser_sid_for_task) {
                        bs.user_cancel_ai();
                    }
                    error_msg = Some("CANCELLED: parent turn cancelled".into());
                    break;
                }

                let ev_opt = tokio::select! {
                    biased;
                    maybe_ev = rx.recv() => maybe_ev,
                    _ = &mut cancel_notified => continue,
                };

                let Some(ev) = ev_opt else {
                    break;
                };
                match ev {
                    HermesEvent::ToolStart {
                        tool_call_id,
                        tool_name,
                        arguments,
                    } => {
                        step_counter += 1;
                        let target = extract_step_target(&tool_name, &arguments);
                        active_step_by_call.insert(
                            tool_call_id,
                            (step_counter, tool_name.clone(), target.clone()),
                        );
                        if let Some(ref ptx) = parent_tx_opt {
                            let _ = ptx
                                .send(HermesEvent::BrowserSubagentStep {
                                    subagent_session_id: sub_sid_for_task.clone(),
                                    browser_session_id: browser_sid_for_task.clone(),
                                    step_index: step_counter,
                                    operation: tool_name,
                                    target,
                                    status: "running".to_string(),
                                    screenshot_path: None,
                                })
                                .await;
                        }
                    }
                    HermesEvent::ToolResult {
                        tool_call_id,
                        tool_name,
                        success,
                        ..
                    } => {
                        let (step_idx, op, target) = active_step_by_call
                            .remove(&tool_call_id)
                            .unwrap_or_else(|| (step_counter, tool_name.clone(), None));
                        let latest_shot = host_facts_for_task
                            .snapshot()
                            .latest_screenshot_path
                            .map(|p| p.to_string_lossy().into_owned());
                        if let Some(ref ptx) = parent_tx_opt {
                            let _ = ptx
                                .send(HermesEvent::BrowserSubagentStep {
                                    subagent_session_id: sub_sid_for_task.clone(),
                                    browser_session_id: browser_sid_for_task.clone(),
                                    step_index: step_idx,
                                    operation: op,
                                    target,
                                    status: if success { "completed" } else { "failed" }
                                        .to_string(),
                                    screenshot_path: if tool_name == "browser_screenshot" {
                                        latest_shot
                                    } else {
                                        None
                                    },
                                })
                                .await;
                        }
                    }
                    HermesEvent::Done {
                        response_text,
                        iterations,
                        ..
                    } => {
                        final_text = response_text;
                        iterations_used = iterations;
                    }
                    HermesEvent::Error { code, message } => {
                        error_msg = Some(format!("{code}: {message}"));
                    }
                    _ => {}
                }
            }

            if parent_cancel.load(Ordering::SeqCst) {
                child_cancel_for_task.store(true, Ordering::SeqCst);
                super::broadcast_cancel_signal();
                turn_guard.abort();
                registry_for_task
                    .origin_approval_gate()
                    .cancel_for_session(&browser_sid_for_task);
                if let Some(bs) = registry_for_task.get_session(&browser_sid_for_task) {
                    bs.user_cancel_ai();
                }
                if error_msg.is_none() {
                    error_msg = Some("CANCELLED: parent turn cancelled".into());
                }
            }

            if let Some(h) = turn_guard.take() {
                if error_msg.is_some() {
                    h.abort();
                } else {
                    let _ = h.await;
                }
            }

            Ok::<(String, usize, Option<String>), String>((final_text, iterations_used, error_msg))
        }));

        let exec_outcome = if let Some(handle) = spawned_guard.take() {
            // Keep aborting if this future itself is dropped mid-await.
            struct AbortHandleGuard(tokio::task::AbortHandle, bool);
            impl Drop for AbortHandleGuard {
                fn drop(&mut self) {
                    if self.1 {
                        self.0.abort();
                    }
                }
            }
            let mut ah_guard = AbortHandleGuard(handle.abort_handle(), true);
            let res = handle
                .await
                .map_err(|e| format!("Browser subagent task panicked or cancelled: {e}"))?;
            ah_guard.1 = false;
            res
        } else {
            return Err("Browser subagent task handle unexpectedly missing".into());
        };
        gate_cancel_guard.disarm();

        // Always refresh authoritative page facts from host backend and wipe `uploads/` at end of turn.
        if let Some(bs) = registry.get_session(&managed.browser_session_id) {
            let backend = bs.backend();
            let live_url = tokio::time::timeout(Duration::from_secs(3), backend.current_url())
                .await
                .ok()
                .and_then(Result::ok);
            let live_title = tokio::time::timeout(Duration::from_secs(3), backend.page_title())
                .await
                .ok()
                .and_then(Result::ok);
            if let Some(u) = live_url {
                if !u.trim().is_empty() {
                    let origin = NormalizedOrigin::parse(&u)
                        .ok()
                        .map(|o| o.as_str().to_string());
                    managed.host_facts.update_current_page(
                        u,
                        origin,
                        live_title.unwrap_or_default(),
                    );
                }
            }
        }

        uploads_cleanup_guard.cleanup_now();
        let sandbox_downloads = managed.sandbox.downloads();
        if is_chrome_tab {
            for dl in sandbox_downloads {
                managed.host_facts.record_download(dl);
            }
        } else {
            managed.host_facts.sync_downloads(sandbox_downloads);
        }

        let host_facts = managed.host_facts.snapshot();

        // Collect host-verified screenshot and isolated download artifacts.
        let mut artifacts: Vec<HermesToolArtifact> = Vec::new();
        if let Some(ref shot_path) = host_facts.latest_screenshot_path {
            let name = shot_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("screenshot.png")
                .to_string();
            artifacts.push(HermesToolArtifact {
                kind: "image".to_string(),
                name,
                mime_type: "image/png".to_string(),
                path: Some(shot_path.to_string_lossy().into_owned()),
                data_base64: None,
                metadata: json!({
                    "subagent_session_id": managed.subagent_session_id,
                    "browser_session_id": managed.browser_session_id,
                }),
            });
        }
        for dl in &host_facts.downloads {
            artifacts.push(HermesToolArtifact {
                kind: "file".to_string(),
                name: dl.file_name.clone(),
                mime_type: "application/octet-stream".to_string(),
                path: Some(dl.sandbox_path.to_string_lossy().into_owned()),
                data_base64: None,
                metadata: json!({
                    "size_bytes": dl.size_bytes,
                    "sha256": dl.sha256,
                    "source_origin": dl.source_origin,
                }),
            });
        }

        let (summary_text, iterations_used, err_opt) = exec_outcome?;

        let has_user_takeover = host_facts.takeovers_triggered.iter().any(|r| {
            matches!(
                r,
                TakeoverReason::Login { .. }
                    | TakeoverReason::Payment { .. }
                    | TakeoverReason::Captcha { .. }
                    | TakeoverReason::SensitiveAction { .. }
                    | TakeoverReason::UserAssist { .. }
            )
        });
        let status = if err_opt.is_some() {
            BrowserSubagentStatus::Failed
        } else if iterations_used >= max_iters && summary_text.contains("step ceiling") {
            BrowserSubagentStatus::MaxStepsReached
        } else if !host_facts.user_denied_origins.is_empty()
            || (!host_facts.blocked_origins.is_empty() && host_facts.visited_origins.is_empty())
        {
            BrowserSubagentStatus::Blocked
        } else if has_user_takeover {
            BrowserSubagentStatus::NeedsUserInput
        } else {
            BrowserSubagentStatus::Completed
        };

        let raw_summary = match err_opt {
            Some(err) if summary_text.trim().is_empty() => format!("Browser subagent error: {err}"),
            Some(err) => format!("{summary_text}\n[error: {err}]"),
            None => summary_text,
        };
        let untrusted_summary = if is_chrome_tab && !raw_summary.trim().is_empty() {
            fence_chrome_extension_webpage_text(&raw_summary)
        } else {
            raw_summary
        };

        let subagent_session_id = managed.subagent_session_id.clone();
        let browser_session_id = managed.browser_session_id.clone();

        if let Some(ref parent_tx) = parent_ctx.parent_event_tx {
            let _ = parent_tx
                .send(HermesEvent::BrowserSubagentStep {
                    subagent_session_id: subagent_session_id.clone(),
                    browser_session_id: browser_session_id.clone(),
                    step_index: iterations_used,
                    operation: "browser_subagent_finish".to_string(),
                    target: host_facts.current_origin.clone(),
                    status: format!("{status:?}").to_ascii_lowercase(),
                    screenshot_path: host_facts
                        .latest_screenshot_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                })
                .await;
        }

        if req.close_after_turn {
            let _ = self
                .manager
                .close_session(&subagent_session_id, Some(&registry));
        }

        Ok(BrowserSubagentResponse {
            subagent_session_id,
            browser_session_id,
            status,
            untrusted_summary,
            host_facts,
            iterations_used,
            artifacts,
        })
        })
    }

    fn close_session<'a>(
        &'a self,
        subagent_session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let registry = self
                .engine
                .upgrade()
                .map(|inner| HermesEngine { inner }.browser_registry());
            self.manager
                .close_session(subagent_session_id, registry.as_deref())
        })
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;
    use async_trait::async_trait;
    use bot_browser::{
        ActionOutcome, BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSessionBackend,
        BrowserSnapshot, KeyInputEvent, NavigationResult, PointerInputEvent, SemanticLocator,
    };

    struct StubTabBackend;

    impl StubTabBackend {
        fn ok_outcome(op: &str) -> ActionOutcome {
            ActionOutcome {
                ok: true,
                operation: op.to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            }
        }
    }

    #[async_trait]
    impl BrowserSessionBackend for StubTabBackend {
        fn backend_kind(&self) -> BrowserBackendKind {
            BrowserBackendKind::WkWebView
        }
        async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
            Ok(NavigationResult {
                url: url.to_string(),
                origin: url.to_string(),
                title: "Stub".to_string(),
                duration_ms: 1,
                backend: BrowserBackendKind::WkWebView,
            })
        }
        async fn go_back(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn go_forward(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn reload(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn current_url(&self) -> Result<String, BotBrowserError> {
            Ok("https://docs.example.com".to_string())
        }
        async fn page_title(&self) -> Result<String, BotBrowserError> {
            Ok("Docs".to_string())
        }
        async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
            Ok(BrowserSnapshot::default())
        }
        async fn eval_js(&self, _script: &str) -> Result<serde_json::Value, BotBrowserError> {
            Ok(serde_json::Value::Null)
        }
        async fn click_locator(
            &self,
            _locator: &SemanticLocator,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("click"))
        }
        async fn fill_locator(
            &self,
            _locator: &SemanticLocator,
            _value: &str,
            _is_secret: bool,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("fill"))
        }
        async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("press_key"))
        }
        async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("scroll"))
        }
        async fn wait_for_locator(
            &self,
            _locator: &SemanticLocator,
            _timeout_ms: u64,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("wait"))
        }
        async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
            Ok(Vec::new())
        }
        async fn export_cookies(
            &self,
            _domain_filter: Option<&str>,
        ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
            Ok(Vec::new())
        }
        async fn import_cookies(
            &self,
            _cookies: &[BrowserCookie],
        ) -> Result<usize, BotBrowserError> {
            Ok(0)
        }
        async fn dispatch_pointer_event(
            &self,
            _event: PointerInputEvent,
        ) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn close(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn browser_subagent_target_tab_id_enforces_per_chat_drag_visibility() {
        let reg = BrowserSessionRegistry::new();
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubTabBackend);
        let _sess = reg.register_backend("tab_sidebar_docs", backend);
        // Docked in Bot A (chat 101)'s right sidebar, NOT dragged into chat yet.
        reg.set_tab_visibility("tab_sidebar_docs", Some(101), false);

        let tmp_dir = std::env::temp_dir().join(format!(
            "fabushi_bsub_iso_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let manager = BrowserSubagentManager::new(&tmp_dir, None, 12);
        let req = BrowserSubagentRequest {
            task: "Inspect docs".to_string(),
            subagent_session_id: None,
            start_url: None,
            target_tab_id: Some("tab_sidebar_docs".to_string()),
            profile_id: None,
            requesters: Vec::new(),
            staged_uploads: Vec::new(),
            reference_files: Vec::new(),
            max_iterations: None,
            close_after_turn: false,
        };
        let reqs: Vec<String> = Vec::new();

        // 1. Undragged right-sidebar tab is denied to Bot A and Bot B.
        assert!(
            manager
                .get_or_create_session_for_request_with_chat(&req, &reqs, Some(101), Some(&reg))
                .is_err(),
            "Bot A must not bind an undragged sidebar tab"
        );
        assert!(
            manager
                .get_or_create_session_for_request_with_chat(&req, &reqs, Some(202), Some(&reg))
                .is_err(),
            "Bot B must not bind an undragged sidebar tab"
        );
        assert!(
            manager
                .list_visible_tabs_for_chat(&reg, &reqs, Some(101))
                .is_empty()
        );

        // 2. Drag tab into Bot A (chat 101) -> Bot A binds it directly (owns_browser_tab = false).
        reg.set_tab_visibility("tab_sidebar_docs", Some(101), true);
        let bound_a = manager
            .get_or_create_session_for_request_with_chat(&req, &reqs, Some(101), Some(&reg))
            .expect("Bot A should bind dragged floating tab");
        assert_eq!(bound_a.browser_session_id, "tab_sidebar_docs");
        assert!(
            !bound_a.owns_browser_tab,
            "binding a user's dragged tab must not mark owns_browser_tab = true"
        );
        let visible_a = manager.list_visible_tabs_for_chat(&reg, &reqs, Some(101));
        assert!(visible_a.iter().any(|t| t.tab_id == "tab_sidebar_docs"));

        // Bot B still denied.
        assert!(
            manager
                .get_or_create_session_for_request_with_chat(&req, &reqs, Some(202), Some(&reg))
                .is_err(),
            "Bot B must remain denied while tab is dragged into Bot A"
        );
        assert!(
            manager
                .list_visible_tabs_for_chat(&reg, &reqs, Some(202))
                .is_empty()
        );

        // 3. Rebind floating window to Bot B (chat 202) -> Bot A's existing subagent session is denied on resume!
        reg.set_tab_visibility("tab_sidebar_docs", Some(202), true);
        let resume_a = BrowserSubagentRequest {
            task: "Continue inspecting".to_string(),
            subagent_session_id: Some(bound_a.subagent_session_id.clone()),
            start_url: None,
            target_tab_id: None,
            profile_id: None,
            requesters: Vec::new(),
            staged_uploads: Vec::new(),
            reference_files: Vec::new(),
            max_iterations: None,
            close_after_turn: false,
        };
        assert!(
            manager
                .get_or_create_session_for_request_with_chat(&resume_a, &reqs, Some(101), Some(&reg))
                .is_err(),
            "Bot A must lose access on resume after floating tab is moved to Bot B"
        );

        let bound_b = manager
            .get_or_create_session_for_request_with_chat(&req, &reqs, Some(202), Some(&reg))
            .expect("Bot B should bind tab after move");
        assert_eq!(bound_b.browser_session_id, "tab_sidebar_docs");
        assert!(!bound_b.owns_browser_tab);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
