use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bot_browser::backend::{BrowserHealthReport, BrowserSessionBackend, CdpBrowserBackend};
use bot_browser::extension_backend::ExtensionBridgeBackend;
use bot_browser::extension_hub::{ExtensionHub, only_requester};
use bot_browser::extension_protocol::is_chrome_tab_id;
use bot_browser::host_facts::{HostFactsCollector, wrap_untrusted_browser_payload};
use bot_browser::observer::FABUSHI_OBSERVER_BOOT_JS;
use bot_browser::orchestrator::{BotBrowserOrchestrator, QrAssistResult};
use bot_browser::page_ledger::{
    FinishPlan, ManagedPage, PageLedger, PageLedgerStore, PageOrigin,
};
use bot_browser::script_app::{
    AutomationScriptApp, BrowserActionTrace, BrowserControlGate, BrowserControlMode,
    CredentialVaultSecretResolver, DeterministicScriptRunner, RecordedActionKind,
    ScriptAppMetadata, ScriptCompiler, ScriptReplayReport, ScriptStep, VaultSecretResolver,
};
use bot_browser::types::{
    BotBrowserError, BrowserBackendKind, BrowserSnapshot, BrowserTransientEvent, NormalizedOrigin,
    SemanticLocator, TakeoverReason,
};
use browser_policy::{OriginPolicyConfig, normalize_origin_rule};
use crate::sync_lock::{Mutex as SyncMutex, RwLock as SyncRwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, broadcast, mpsc};
use uuid::Uuid;

use std::path::PathBuf;

use super::HermesEvent;
use super::trajectory::SecretRedactor;
pub use crate::opencode::browser_policy::{
    AllowedUrl, BrowserGrant, BrowserPolicy, BrowserPolicy as BrowserSafetyPolicy, Refusal,
    is_cdp_method_allowed, sanitize_download_filename,
};

fn default_browser_safety_policy() -> BrowserPolicy {
    let ws = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    BrowserPolicy::new(ws, home)
}

pub const DEFAULT_MAX_STEPS_PER_RUN: usize = 80;
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSessionConfig {
    pub max_steps_per_run: usize,
    pub auto_pause_on_sensitive_origin: bool,
    pub event_channel_capacity: usize,
}

impl Default for BrowserSessionConfig {
    fn default() -> Self {
        Self {
            max_steps_per_run: DEFAULT_MAX_STEPS_PER_RUN,
            auto_pause_on_sensitive_origin: false,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserAutomationEvent {
    StepStarted {
        session_id: String,
        step_index: usize,
        operation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locator: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    StepCompleted {
        session_id: String,
        step_index: usize,
        operation: String,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locator: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    StepFailed {
        session_id: String,
        step_index: usize,
        operation: String,
        duration_ms: u64,
        error: String,
    },
    TakeoverRequested {
        session_id: String,
        reason: String,
        paused_at_step: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        takeover_reason: Option<TakeoverReason>,
    },
    DomainApprovalRequested {
        approval_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_session_id: Option<String>,
        session_id: String,
        origin: String,
        host: String,
        is_loopback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_warning: Option<String>,
    },
    DomainApprovalResolved {
        approval_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_session_id: Option<String>,
        session_id: String,
        origin: String,
        host: String,
        decision: OriginApprovalDecision,
        #[serde(default)]
        timed_out: bool,
        #[serde(default)]
        cancelled: bool,
    },
    ControlModeChanged {
        session_id: String,
        mode: BrowserControlMode,
    },
    TraceCompleted {
        session_id: String,
        trace: BrowserActionTrace,
    },
    ScriptDistilled {
        session_id: String,
        app: AutomationScriptApp,
    },
    FrameUpdated {
        session_id: String,
        url: String,
        title: String,
        png_bytes: Vec<u8>,
        status_label: String,
        needs_takeover: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        takeover_reason: Option<String>,
    },
    ActionStatusUpdated {
        session_id: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
    },
    TaskSpaceUpdated {
        space_id: String,
        name: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_session_id: Option<String>,
        tab_session_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_label: Option<String>,
    },
    TabFocused {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
}

/// Summary of a live CEF popup/child tab discovered and adopted into [`BrowserSessionRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedPopupTabInfo {
    pub session_id: String,
    pub opener_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cef_tab_id: Option<u64>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub newly_registered: bool,
}

/// User decision returned for a suspended first-visit domain approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum OriginApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// Metadata describing an in-flight domain approval prompt waiting on `OriginApprovalGate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOriginApproval {
    pub approval_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_session_id: Option<String>,
    pub browser_session_id: String,
    pub origin: String,
    pub host: String,
    pub is_loopback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_warning: Option<String>,
}

/// Host persistence callback invoked when the user chooses `OriginApprovalDecision::AllowAlways`.
/// Receives the normalized allowlist rule (typically the canonical origin or host).
pub type OriginAllowAlwaysCallback = Arc<dyn Fn(&str) + Send + Sync>;

struct PendingOriginEntry {
    meta: PendingOriginApproval,
    notify: Arc<Notify>,
    decision: SyncMutex<Option<OriginApprovalDecision>>,
    cancelled: AtomicBool,
}

struct OriginApprovalPinGuard {
    orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    browser_session_id: String,
}

impl Drop for OriginApprovalPinGuard {
    fn drop(&mut self) {
        if let Some(ref orch) = self.orchestrator {
            orch.unpin_session(&self.browser_session_id);
        }
    }
}

struct PendingOriginCleanupGuard<'a> {
    gate: &'a OriginApprovalGate,
    session: &'a BrowserAutomationSession,
    meta: PendingOriginApproval,
    emitted_resolved: bool,
}

impl PendingOriginCleanupGuard<'_> {
    fn mark_resolved_and_emit(
        &mut self,
        decision: OriginApprovalDecision,
        timed_out: bool,
        cancelled: bool,
    ) {
        if self.emitted_resolved {
            return;
        }
        self.emitted_resolved = true;
        self.gate.pending.lock().remove(&self.meta.approval_id);
        self.session
            .emit_event(BrowserAutomationEvent::DomainApprovalResolved {
                approval_id: self.meta.approval_id.clone(),
                subagent_session_id: self.meta.subagent_session_id.clone(),
                session_id: self.meta.browser_session_id.clone(),
                origin: self.meta.origin.clone(),
                host: self.meta.host.clone(),
                decision,
                timed_out,
                cancelled,
            });
    }
}

impl Drop for PendingOriginCleanupGuard<'_> {
    fn drop(&mut self) {
        self.gate.pending.lock().remove(&self.meta.approval_id);
        if !self.emitted_resolved {
            self.emitted_resolved = true;
            self.session
                .emit_event(BrowserAutomationEvent::DomainApprovalResolved {
                    approval_id: self.meta.approval_id.clone(),
                    subagent_session_id: self.meta.subagent_session_id.clone(),
                    session_id: self.meta.browser_session_id.clone(),
                    origin: self.meta.origin.clone(),
                    host: self.meta.host.clone(),
                    decision: OriginApprovalDecision::Deny {
                        note: Some("Origin approval cancelled".into()),
                    },
                    timed_out: false,
                    cancelled: true,
                });
        }
    }
}

/// RAII guard incrementing an `Arc<AtomicUsize>` counter while an interactive human approval or
/// browser takeover gate is actively waiting on user input, allowing outer tool-execution timeouts
/// to pause instead of prematurely cancelling the prompt.
pub(crate) struct HumanWaitGuard {
    counter: Arc<AtomicUsize>,
}

impl HumanWaitGuard {
    pub(crate) fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for HumanWaitGuard {
    fn drop(&mut self) {
        let mut cur = self.counter.load(Ordering::SeqCst);
        while cur > 0 {
            match self.counter.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

/// Unified `tokio::sync::Notify`-based suspend/resume gate for first-visit browser domain approval.
pub struct OriginApprovalGate {
    pending: SyncMutex<HashMap<String, Arc<PendingOriginEntry>>>,
    allow_always_callbacks: SyncRwLock<Vec<OriginAllowAlwaysCallback>>,
    active_human_waits: Arc<AtomicUsize>,
}

impl Default for OriginApprovalGate {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginApprovalGate {
    pub fn new() -> Self {
        Self::new_with_wait_counter(Arc::new(AtomicUsize::new(0)))
    }

    pub(crate) fn new_with_wait_counter(active_human_waits: Arc<AtomicUsize>) -> Self {
        Self {
            pending: SyncMutex::new(HashMap::new()),
            allow_always_callbacks: SyncRwLock::new(Vec::new()),
            active_human_waits,
        }
    }

    pub fn active_human_waits(&self) -> usize {
        self.active_human_waits.load(Ordering::SeqCst)
    }

    pub fn register_allow_always_callback(&self, cb: OriginAllowAlwaysCallback) {
        self.allow_always_callbacks.write().push(cb);
    }

    pub fn list_pending(&self) -> Vec<PendingOriginApproval> {
        let mut out: Vec<PendingOriginApproval> = self
            .pending
            .lock()
            .values()
            .map(|entry| entry.meta.clone())
            .collect();
        out.sort_by(|a, b| a.approval_id.cmp(&b.approval_id));
        out
    }

    pub fn has_pending_for_browser_session(&self, browser_session_id: &str) -> bool {
        self.pending
            .lock()
            .values()
            .any(|e| e.meta.browser_session_id == browser_session_id)
    }

    pub fn has_pending_for_subagent_session(&self, subagent_session_id: &str) -> bool {
        self.pending
            .lock()
            .values()
            .any(|e| e.meta.subagent_session_id.as_deref() == Some(subagent_session_id))
    }

    /// Suspends the caller on `tokio::sync::Notify` until the user responds via `resolve()`,
    /// the turn is cancelled, or the browser session closes — never expiring on an arbitrary
    /// wall-clock deadline while awaiting human review. Pins the underlying browser session to
    /// protect it from idle reaping while waiting.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_and_wait(
        &self,
        session: &BrowserAutomationSession,
        subagent_session_id: Option<String>,
        origin: String,
        host: String,
        is_loopback: bool,
        display_warning: Option<String>,
        orchestrator: Option<Arc<BotBrowserOrchestrator>>,
        parent_event_tx: Option<&mpsc::Sender<HermesEvent>>,
        cancellation: Option<&Arc<AtomicBool>>,
    ) -> Result<(String, OriginApprovalDecision), BotBrowserError> {
        if cancellation.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(BotBrowserError::ControlCancelled(
                "Origin approval cancelled before prompt".into(),
            ));
        }

        let _human_wait_guard = HumanWaitGuard::enter(Arc::clone(&self.active_human_waits));

        let approval_id = format!("orig_{}", Uuid::new_v4().simple());
        let browser_session_id = session.session_id().to_string();
        let meta = PendingOriginApproval {
            approval_id: approval_id.clone(),
            subagent_session_id: subagent_session_id.clone(),
            browser_session_id: browser_session_id.clone(),
            origin: origin.clone(),
            host: host.clone(),
            is_loopback,
            display_warning: display_warning.clone(),
        };
        let entry = Arc::new(PendingOriginEntry {
            meta: meta.clone(),
            notify: Arc::new(Notify::new()),
            decision: SyncMutex::new(None),
            cancelled: AtomicBool::new(false),
        });

        self.pending
            .lock()
            .insert(approval_id.clone(), Arc::clone(&entry));
        let mut cleanup = PendingOriginCleanupGuard {
            gate: self,
            session,
            meta,
            emitted_resolved: false,
        };

        if let Some(ref orch) = orchestrator {
            orch.pin_session(&browser_session_id);
        }
        let _pin_guard = OriginApprovalPinGuard {
            orchestrator,
            browser_session_id: browser_session_id.clone(),
        };

        // Emit events to both BrowserAutomationEvent bus and parent HermesEvent stream.
        session.emit_event(BrowserAutomationEvent::DomainApprovalRequested {
            approval_id: approval_id.clone(),
            subagent_session_id: subagent_session_id.clone(),
            session_id: browser_session_id.clone(),
            origin: origin.clone(),
            host: host.clone(),
            is_loopback,
            display_warning: display_warning.clone(),
        });
        if let Some(tx) = parent_event_tx {
            let _ = tx
                .send(HermesEvent::BrowserDomainApprovalRequired {
                    approval_id: approval_id.clone(),
                    subagent_session_id,
                    browser_session_id,
                    origin,
                    host,
                    is_loopback,
                    display_warning,
                })
                .await;
        }

        loop {
            // Register both Notify waiters BEFORE inspecting decision/cancellation so concurrent
            // `resolve()`, `cancel_for_session()`, or turn cancellation can never be lost between
            // check and await.
            let notified = entry.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let cancel_notified = super::cancel_signal_notify().notified();
            tokio::pin!(cancel_notified);
            cancel_notified.as_mut().enable();

            if let Some(dec) = entry.decision.lock().clone() {
                cleanup.mark_resolved_and_emit(dec.clone(), false, false);
                return Ok((approval_id, dec));
            }
            if entry.cancelled.load(Ordering::SeqCst) {
                cleanup.mark_resolved_and_emit(
                    OriginApprovalDecision::Deny {
                        note: Some("Session closed before origin approval completed".into()),
                    },
                    false,
                    true,
                );
                return Err(BotBrowserError::ControlCancelled(format!(
                    "Origin approval '{approval_id}' cancelled because browser session closed"
                )));
            }
            if cancellation.is_some_and(|c| c.load(Ordering::SeqCst)) {
                cleanup.mark_resolved_and_emit(
                    OriginApprovalDecision::Deny {
                        note: Some("Origin approval cancelled".into()),
                    },
                    false,
                    true,
                );
                return Err(BotBrowserError::ControlCancelled(format!(
                    "Origin approval '{approval_id}' cancelled"
                )));
            }
            if cancellation.is_some() {
                tokio::select! {
                    biased;
                    _ = notified => {}
                    _ = cancel_notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            } else {
                notified.await;
            }
        }
    }

    /// Resolves a pending origin approval and immediately wakes the waiting coroutine.
    pub fn resolve(
        &self,
        approval_id: &str,
        decision: OriginApprovalDecision,
    ) -> Result<PendingOriginApproval, String> {
        self.resolve_with_allow_always_hook(approval_id, decision, |_| {})
    }

    /// Atomically resolves a pending origin approval; if and only if this call wins the decision
    /// slot with [`OriginApprovalDecision::AllowAlways`], runs `on_allow_always` and registered
    /// callbacks BEFORE waking waiters so permanent allowlist updates are both atomic and visible
    /// immediately upon wakeup, and also auto-resolves any other concurrently pending approvals
    /// targeting the exact same canonical allowlist rule.
    pub fn resolve_with_allow_always_hook<F>(
        &self,
        approval_id: &str,
        decision: OriginApprovalDecision,
        on_allow_always: F,
    ) -> Result<PendingOriginApproval, String>
    where
        F: FnOnce(&str),
    {
        let entry = self
            .pending
            .lock()
            .get(approval_id)
            .cloned()
            .ok_or_else(|| format!("Pending origin approval '{approval_id}' not found"))?;
        let meta = entry.meta.clone();
        let is_allow_always = matches!(decision, OriginApprovalDecision::AllowAlways);
        {
            let mut dec_guard = entry.decision.lock();
            if entry.cancelled.load(Ordering::SeqCst) {
                return Err(format!("Origin approval '{approval_id}' was cancelled"));
            }
            if dec_guard.is_some() {
                return Err(format!("Origin approval '{approval_id}' already resolved"));
            }
            *dec_guard = Some(decision);
        }
        let mut sibling_entries_to_wake: Vec<Arc<PendingOriginEntry>> = Vec::new();
        if is_allow_always {
            let rule = canonical_allow_always_rule(&meta);
            on_allow_always(&rule);
            let callbacks: Vec<OriginAllowAlwaysCallback> =
                self.allow_always_callbacks.read().clone();
            for cb in callbacks {
                cb(&rule);
            }
            let candidates: Vec<Arc<PendingOriginEntry>> = self
                .pending
                .lock()
                .values()
                .filter(|other| {
                    other.meta.approval_id != approval_id
                        && canonical_allow_always_rule(&other.meta) == rule
                })
                .cloned()
                .collect();
            for sibling in candidates {
                let mut sib_dec = sibling.decision.lock();
                if sib_dec.is_none() && !sibling.cancelled.load(Ordering::SeqCst) {
                    *sib_dec = Some(OriginApprovalDecision::AllowAlways);
                    sibling_entries_to_wake.push(Arc::clone(&sibling));
                }
            }
        }
        entry.notify.notify_waiters();
        for sibling in sibling_entries_to_wake {
            sibling.notify.notify_waiters();
        }
        Ok(meta)
    }

    pub fn cancel_for_session(&self, browser_session_id: &str) {
        let entries: Vec<Arc<PendingOriginEntry>> = self
            .pending
            .lock()
            .values()
            .filter(|e| e.meta.browser_session_id == browser_session_id)
            .cloned()
            .collect();
        for entry in entries {
            {
                let dec = entry.decision.lock();
                if dec.is_none() {
                    entry.cancelled.store(true, Ordering::SeqCst);
                }
            }
            entry.notify.notify_waiters();
        }
    }
}

/// Computes the single canonical allowlist rule persisted on `AllowAlways`:
/// - Loopback origins (`http://127.0.0.1:3000`, `http://localhost:5173`) preserve scheme + port
///   as an exact origin so other local dev ports remain gated.
/// - Public web hosts (`https://mp.weixin.qq.com`) normalize to the exact host (`mp.weixin.qq.com`)
///   so Desktop preferences, `OriginApprovalGate`, and `BrowserSessionRegistry` never drift or
///   persist duplicate `https://host` + `host` entries.
pub fn canonical_allow_always_rule_for(origin: &str, host: &str, is_loopback: bool) -> String {
    if is_loopback {
        normalize_origin_rule(origin).unwrap_or_else(|_| origin.trim().to_string())
    } else {
        normalize_origin_rule(host)
            .or_else(|_| normalize_origin_rule(origin))
            .unwrap_or_else(|_| host.trim().to_string())
    }
}

fn canonical_allow_always_rule(meta: &PendingOriginApproval) -> String {
    canonical_allow_always_rule_for(&meta.origin, &meta.host, meta.is_loopback)
}

/// Forwards events from a `broadcast::Receiver<BrowserAutomationEvent>` into a `tokio::sync::mpsc::Sender`.
pub fn forward_events_to_mpsc(
    mut rx: broadcast::Receiver<BrowserAutomationEvent>,
    tx: mpsc::Sender<BrowserAutomationEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakeoverOutcome {
    pub session_id: String,
    pub resumed: bool,
    pub reason: String,
    pub paused_at_step: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<BrowserSnapshot>,
}

#[derive(Debug, Clone)]
pub struct StepGateInfo {
    pub step_index: usize,
    pub resumed_from_takeover: bool,
    pub refreshed_url: Option<String>,
    pub refreshed_title: Option<String>,
    pub refreshed_snapshot: Option<BrowserSnapshot>,
}

#[derive(Clone)]
pub enum SessionBackendSource {
    Registered(Arc<dyn BrowserSessionBackend>),
    Orchestrator {
        orchestrator: Arc<BotBrowserOrchestrator>,
        backend: Arc<CdpBrowserBackend>,
    },
}

impl SessionBackendSource {
    pub fn as_backend(&self) -> Arc<dyn BrowserSessionBackend> {
        match self {
            Self::Registered(b) => Arc::clone(b),
            Self::Orchestrator { backend, .. } => {
                Arc::clone(backend) as Arc<dyn BrowserSessionBackend>
            }
        }
    }

    pub fn orchestrator(&self) -> Option<&Arc<BotBrowserOrchestrator>> {
        match self {
            Self::Registered(_) => None,
            Self::Orchestrator { orchestrator, .. } => Some(orchestrator),
        }
    }

    pub fn is_registered(&self) -> bool {
        matches!(self, Self::Registered(_))
    }
}

/// RAII guard owning the per-session AI concurrency lock for an AI browser run.
/// Dropping the guard completes AI control mode, finalizes any active trace (when configured),
/// and releases the session lock so subsequent AI runs can proceed.
pub struct AiTurnGuard {
    session: Arc<BrowserAutomationSession>,
    _lock_guard: Option<OwnedMutexGuard<()>>,
    finalize_trace_on_drop: bool,
    finished: bool,
}

impl AiTurnGuard {
    pub fn session(&self) -> &Arc<BrowserAutomationSession> {
        &self.session
    }

    pub fn session_id(&self) -> &str {
        self.session.session_id()
    }

    pub fn finish(&mut self) {
        if !self.finished {
            self.finished = true;
            self.session
                .finish_ai_turn_internal(self.finalize_trace_on_drop);
        }
    }
}

impl Drop for AiTurnGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            self.session
                .finish_ai_turn_internal(self.finalize_trace_on_drop);
        }
    }
}

/// Per-turn container tracking active `AiTurnGuard`s acquired within a single `HermesEngine` turn.
/// Allows sequential intra-turn tool calls on the same `session_id` without self-rejection while
/// rejecting overlapping concurrent AI turns on the same session.
pub type TurnBrowserGuardMap = Arc<AsyncMutex<HashMap<String, AiTurnGuard>>>;

pub struct BrowserAutomationSession {
    session_id: String,
    source: SyncRwLock<SessionBackendSource>,
    registry_orchestrator: Option<Arc<SyncRwLock<Option<Arc<BotBrowserOrchestrator>>>>>,
    takeover_pinned_orch: SyncMutex<Option<Arc<BotBrowserOrchestrator>>>,
    control_gate: Arc<BrowserControlGate>,
    turn_cancel_flag: SyncMutex<Option<Arc<AtomicBool>>>,
    ai_lock: Arc<AsyncMutex<()>>,
    steps_used: AtomicUsize,
    max_steps_per_run: AtomicUsize,
    auto_pause_on_sensitive_origin: AtomicBool,
    pause_checkpoint_recorded: AtomicBool,
    trace_finalized: AtomicBool,
    trace: SyncMutex<BrowserActionTrace>,
    last_completed_trace: SyncMutex<Option<BrowserActionTrace>>,
    last_distilled_app: SyncMutex<Option<AutomationScriptApp>>,
    last_emitted_mode: Arc<SyncMutex<BrowserControlMode>>,
    safety_policy: SyncRwLock<BrowserPolicy>,
    browser_grant: SyncRwLock<BrowserGrant>,
    session_allowed_origins: SyncRwLock<Vec<String>>,
    active_human_waits: Arc<AtomicUsize>,
    event_tx: broadcast::Sender<BrowserAutomationEvent>,
    registry_event_tx: Option<broadcast::Sender<BrowserAutomationEvent>>,
}

impl Drop for BrowserAutomationSession {
    fn drop(&mut self) {
        if let Some(orch) = self.takeover_pinned_orch.get_mut().take() {
            orch.unpin_session(&self.session_id);
        }
    }
}

struct WaitPauseGuard<'a> {
    session: &'a BrowserAutomationSession,
    armed: bool,
}

impl<'a> WaitPauseGuard<'a> {
    fn new(session: &'a BrowserAutomationSession) -> Self {
        Self {
            session,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaitPauseGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.session.control_gate.complete_ai();
            self.session
                .pause_checkpoint_recorded
                .store(false, Ordering::SeqCst);
            self.session.emit_mode_if_changed();
        }
    }
}

fn emit_mode_transition(
    session_id: &str,
    mode: BrowserControlMode,
    last_emitted_mode: &SyncMutex<BrowserControlMode>,
    event_tx: &broadcast::Sender<BrowserAutomationEvent>,
    registry_event_tx: Option<&broadcast::Sender<BrowserAutomationEvent>>,
) {
    let mut last = last_emitted_mode.lock();
    if *last != mode {
        *last = mode.clone();
        drop(last);
        let ev = BrowserAutomationEvent::ControlModeChanged {
            session_id: session_id.to_string(),
            mode,
        };
        let _ = event_tx.send(ev.clone());
        if let Some(reg_tx) = registry_event_tx {
            let _ = reg_tx.send(ev);
        }
    }
}

impl BrowserAutomationSession {
    pub fn new(
        session_id: impl Into<String>,
        source: SessionBackendSource,
        config: BrowserSessionConfig,
    ) -> Arc<Self> {
        Self::new_with_registry_tx(session_id, source, config, None, None, None, None)
    }

    pub(crate) fn new_with_registry_tx(
        session_id: impl Into<String>,
        source: SessionBackendSource,
        config: BrowserSessionConfig,
        registry_event_tx: Option<broadcast::Sender<BrowserAutomationEvent>>,
        registry_orchestrator: Option<Arc<SyncRwLock<Option<Arc<BotBrowserOrchestrator>>>>>,
        safety_policy: Option<BrowserPolicy>,
        active_human_waits: Option<Arc<AtomicUsize>>,
    ) -> Arc<Self> {
        let sid = session_id.into();
        let cap = config.event_channel_capacity.max(16);
        let (event_tx, _) = broadcast::channel(cap);
        let max_steps = config.max_steps_per_run.max(1);
        Arc::new(Self {
            trace: SyncMutex::new(BrowserActionTrace::new(&sid)),
            session_id: sid,
            source: SyncRwLock::new(source),
            registry_orchestrator,
            takeover_pinned_orch: SyncMutex::new(None),
            control_gate: Arc::new(BrowserControlGate::new()),
            turn_cancel_flag: SyncMutex::new(None),
            ai_lock: Arc::new(AsyncMutex::new(())),
            steps_used: AtomicUsize::new(0),
            max_steps_per_run: AtomicUsize::new(max_steps),
            auto_pause_on_sensitive_origin: AtomicBool::new(config.auto_pause_on_sensitive_origin),
            pause_checkpoint_recorded: AtomicBool::new(false),
            trace_finalized: AtomicBool::new(false),
            last_completed_trace: SyncMutex::new(None),
            last_distilled_app: SyncMutex::new(None),
            last_emitted_mode: Arc::new(SyncMutex::new(BrowserControlMode::Idle)),
            safety_policy: SyncRwLock::new(
                safety_policy.unwrap_or_else(default_browser_safety_policy),
            ),
            browser_grant: SyncRwLock::new(BrowserGrant::None),
            session_allowed_origins: SyncRwLock::new(Vec::new()),
            active_human_waits: active_human_waits
                .unwrap_or_else(|| Arc::new(AtomicUsize::new(0))),
            event_tx,
            registry_event_tx,
        })
    }

    pub fn allow_session_origin(&self, origin: &str) {
        let trimmed = origin.trim();
        if trimmed.is_empty() {
            return;
        }
        let norm = bot_browser::NormalizedOrigin::parse(trimmed)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| trimmed.to_string());
        {
            let mut guard = self.session_allowed_origins.write();
            if !guard.iter().any(|existing| existing.eq_ignore_ascii_case(&norm)) {
                guard.push(norm.clone());
            }
        }
        self.backend().grant_session_allowed_origin(&norm);
    }

    pub fn session_allowed_origins(&self) -> Vec<String> {
        self.session_allowed_origins.read().clone()
    }

    pub fn safety_policy(&self) -> BrowserPolicy {
        self.safety_policy.read().clone()
    }

    pub fn set_safety_policy(&self, policy: BrowserPolicy) {
        *self.safety_policy.write() = policy;
    }

    /// Validates a navigation or preview URL against the session's active [`BrowserPolicy`]
    /// (blocking raw `file://`, embedded credentials, path traversal, DOS devices, and non-loopback HTTP).
    pub fn check_navigation_url(&self, raw_url: &str) -> Result<AllowedUrl, Refusal> {
        self.safety_policy.read().check_url(raw_url)
    }

    /// Sanitizes a download filename through [`BrowserPolicy`] confinement rules.
    pub fn sanitize_download_name(&self, raw_name: &str) -> String {
        sanitize_download_filename(raw_name)
    }

    pub fn grant_browser_access(&self, grant: BrowserGrant) {
        *self.browser_grant.write() = grant;
    }

    pub fn revoke_browser_access(&self, reason: impl Into<String>) {
        *self.browser_grant.write() = BrowserGrant::Revoked {
            reason: reason.into(),
        };
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn backend(&self) -> Arc<dyn BrowserSessionBackend> {
        self.source.read().as_backend()
    }

    pub fn source(&self) -> SessionBackendSource {
        self.source.read().clone()
    }

    pub fn set_registered_backend(&self, backend: Arc<dyn BrowserSessionBackend>) {
        *self.source.write() = SessionBackendSource::Registered(backend);
    }

    pub fn control_gate(&self) -> &Arc<BrowserControlGate> {
        &self.control_gate
    }

    pub fn control_mode(&self) -> BrowserControlMode {
        self.control_gate.mode()
    }

    pub fn max_steps_per_run(&self) -> usize {
        self.max_steps_per_run.load(Ordering::SeqCst)
    }

    pub fn steps_used(&self) -> usize {
        self.steps_used.load(Ordering::SeqCst)
    }

    pub fn auto_pause_on_sensitive_origin(&self) -> bool {
        self.auto_pause_on_sensitive_origin.load(Ordering::SeqCst)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BrowserAutomationEvent> {
        self.event_tx.subscribe()
    }

    pub fn subscribe_mpsc(
        &self,
        capacity: usize,
    ) -> (
        mpsc::Receiver<BrowserAutomationEvent>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel(capacity.max(16));
        let handle = forward_events_to_mpsc(self.subscribe(), tx);
        (rx, handle)
    }

    pub(crate) fn emit_event(&self, ev: BrowserAutomationEvent) {
        let _ = self.event_tx.send(ev.clone());
        if let Some(ref reg_tx) = self.registry_event_tx {
            let _ = reg_tx.send(ev);
        }
    }

    fn sync_takeover_pin(&self, mode: &BrowserControlMode) {
        let wants_pin = matches!(
            mode,
            BrowserControlMode::WaitingForTakeover { .. } | BrowserControlMode::UserTakeover { .. }
        );
        if wants_pin {
            let mut pin_guard = self.takeover_pinned_orch.lock();
            if pin_guard.is_none() {
                let orch_opt = self.source.read().orchestrator().cloned().or_else(|| {
                    self.registry_orchestrator
                        .as_ref()
                        .and_then(|o| o.read().clone())
                });
                if let Some(orch) = orch_opt {
                    orch.pin_session(&self.session_id);
                    *pin_guard = Some(orch);
                }
            }
        } else if let Some(orch) = self.takeover_pinned_orch.lock().take() {
            orch.unpin_session(&self.session_id);
        }
    }

    pub(crate) fn emit_mode_if_changed(&self) {
        let mode = self.control_gate.mode();
        self.sync_takeover_pin(&mode);
        emit_mode_transition(
            &self.session_id,
            mode,
            &self.last_emitted_mode,
            &self.event_tx,
            self.registry_event_tx.as_ref(),
        );
    }

    pub fn register_takeover_waiter(&self) -> bot_browser::BrowserControlWaiterGuard<'_> {
        self.control_gate.register_waiter()
    }

    pub fn user_take_over(&self) {
        self.control_gate.user_take_over();
        self.emit_mode_if_changed();
    }

    /// Resumes AI control from a takeover pause and returns `true` iff a live suspended
    /// automation waiter was woken by this call.
    pub fn user_resume_ai_checked(&self) -> bool {
        let woke_waiter = self.control_gate.user_resume_ai_checked();
        self.emit_mode_if_changed();
        woke_waiter
    }

    pub fn user_resume_ai(&self) {
        let _ = self.user_resume_ai_checked();
    }

    pub fn user_cancel_ai(&self) {
        self.control_gate.user_cancel_ai();
        self.emit_mode_if_changed();
    }

    /// Acquires the per-session AI concurrency lock for a full AI turn (`try_lock_owned`).
    /// Rejects overlapping AI runs on the same locked session without blocking.
    pub fn try_begin_ai_turn(self: &Arc<Self>) -> Result<AiTurnGuard, BotBrowserError> {
        let lock_guard = self.ai_lock.clone().try_lock_owned().map_err(|_| {
            BotBrowserError::Cdp(format!(
                "Browser session '{}' is currently locked by another active AI run",
                self.session_id
            ))
        })?;
        self.control_gate.reset();
        self.steps_used.store(0, Ordering::SeqCst);
        self.pause_checkpoint_recorded
            .store(false, Ordering::SeqCst);
        self.trace_finalized.store(false, Ordering::SeqCst);
        *self.trace.lock() = BrowserActionTrace::new(&self.session_id);
        self.control_gate.start_ai("AI browser automation active");
        self.emit_mode_if_changed();
        Ok(AiTurnGuard {
            session: Arc::clone(self),
            _lock_guard: Some(lock_guard),
            finalize_trace_on_drop: true,
            finished: false,
        })
    }

    /// Acquires the per-session AI concurrency lock for a single standalone tool call
    /// (outside `HermesEngine::run_agent_loop`) without wiping the accumulated trace or
    /// clearing an active cancellation flag.
    pub fn try_begin_standalone_step(self: &Arc<Self>) -> Result<AiTurnGuard, BotBrowserError> {
        let lock_guard = self.ai_lock.clone().try_lock_owned().map_err(|_| {
            BotBrowserError::Cdp(format!(
                "Browser session '{}' is currently locked by another active AI run",
                self.session_id
            ))
        })?;
        if !self.control_gate.is_cancelled()
            && matches!(self.control_gate.mode(), BrowserControlMode::Idle)
        {
            self.control_gate.start_ai("AI browser step active");
            self.emit_mode_if_changed();
        }
        Ok(AiTurnGuard {
            session: Arc::clone(self),
            _lock_guard: Some(lock_guard),
            finalize_trace_on_drop: false,
            finished: false,
        })
    }

    /// Binds the active Hermes turn's cancellation flag so any `BrowserControlGate` pause wait
    /// inside this session exits immediately when the turn is cancelled or superseded.
    pub fn set_turn_cancel_flag(&self, flag: Option<Arc<AtomicBool>>) {
        *self.turn_cancel_flag.lock() = flag;
    }

    fn finish_ai_turn_internal(&self, finalize_trace: bool) {
        *self.turn_cancel_flag.lock() = None;
        if matches!(
            self.control_gate.mode(),
            BrowserControlMode::AiControlling { .. }
        ) {
            self.control_gate.complete_ai();
            self.emit_mode_if_changed();
        }
        if finalize_trace {
            let _ = self.finalize_trace();
        }
    }

    /// Marks the active `BrowserActionTrace` as completed (if non-empty and not yet finalized),
    /// stores it in `last_completed_trace`, and emits `TraceCompleted`.
    pub fn finalize_trace(&self) -> Option<BrowserActionTrace> {
        let mut guard = self.trace.lock();
        if guard.actions.is_empty() {
            return self.last_completed_trace.lock().clone();
        }
        guard.mark_completed();
        let completed = guard.clone();
        *guard = BrowserActionTrace::new(&self.session_id);
        drop(guard);

        *self.last_completed_trace.lock() = Some(completed.clone());
        self.trace_finalized.store(true, Ordering::SeqCst);
        self.emit_event(BrowserAutomationEvent::TraceCompleted {
            session_id: self.session_id.clone(),
            trace: completed.clone(),
        });
        Some(completed)
    }

    pub fn current_trace(&self) -> BrowserActionTrace {
        self.trace.lock().clone()
    }

    pub fn last_completed_trace(&self) -> Option<BrowserActionTrace> {
        self.last_completed_trace.lock().clone()
    }

    pub fn last_distilled_app(&self) -> Option<AutomationScriptApp> {
        self.last_distilled_app.lock().clone()
    }

    /// Returns `true` when this session targets a user's personal Chrome extension tab.
    pub fn is_chrome_extension_tab(&self) -> bool {
        self.session_id.starts_with("chrome:")
            || self.backend().backend_kind() == BrowserBackendKind::ChromeExtension
    }

    /// Wraps untrusted webpage text from a browser tab with a fresh cryptographic nonce fence.
    pub fn fence_untrusted_webpage_text(source: &str, text: &str) -> String {
        wrap_untrusted_browser_payload(source, text)
    }

    /// Enforces the zero-Vault-exposure boundary on Chrome extension tabs:
    /// refuses `submit_secret` / `vault_fill` / autofill with clear human-takeover guidance
    /// instructing the user to enter credentials directly inside Chrome.
    pub fn check_chrome_secret_boundary(
        &self,
        operation: &str,
        origin_hint: Option<&str>,
    ) -> Result<(), BotBrowserError> {
        if !self.is_chrome_extension_tab() {
            return Ok(());
        }
        let op_lower = operation.trim().to_ascii_lowercase();
        let is_secret_op = matches!(
            op_lower.as_str(),
            "submit_secret"
                | "vault_fill"
                | "vault_autofill"
                | "autofill"
                | "password_autofill"
                | "fill_credential"
        );
        if is_secret_op {
            let origin = origin_hint
                .and_then(|u| NormalizedOrigin::parse(u).ok())
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|| "chrome-tab".to_string());
            let guidance = format!(
                "Refusing '{operation}' on Chrome extension tab '{}': Fabushi never exposes Vault secrets or performs password autofill in Chrome extensions. Please type your credentials directly in Chrome (or switch to Fabushi's built-in CEF browser with User Vault).",
                self.session_id
            );
            let step_index = self.steps_used.load(Ordering::SeqCst);
            self.emit_event(BrowserAutomationEvent::TakeoverRequested {
                session_id: self.session_id.clone(),
                reason: guidance.clone(),
                paused_at_step: step_index,
                takeover_reason: Some(TakeoverReason::Login {
                    origin,
                    signal: format!("chrome_no_password_autofill:{op_lower}"),
                    vault_available: false,
                }),
            });
            self.emit_event(BrowserAutomationEvent::StepFailed {
                session_id: self.session_id.clone(),
                step_index,
                operation: operation.to_string(),
                duration_ms: 0,
                error: guidance.clone(),
            });
            return Err(BotBrowserError::PermissionDenied(guidance));
        }
        if op_lower == "browser_evaluate" || op_lower == "eval_js" {
            let err_msg = format!(
                "Refusing '{operation}' on Chrome extension tab '{}': arbitrary JavaScript evaluation is disabled on Chrome extension tabs; use safe atomic commands.",
                self.session_id
            );
            let step_index = self.steps_used.load(Ordering::SeqCst);
            self.emit_event(BrowserAutomationEvent::StepFailed {
                session_id: self.session_id.clone(),
                step_index,
                operation: operation.to_string(),
                duration_ms: 0,
                error: err_msg.clone(),
            });
            return Err(BotBrowserError::Unsupported(err_msg));
        }
        Ok(())
    }

    /// Pause gate + Chrome secret boundary + BrowserPolicy URL confinement + step-budget check + `StepStarted` telemetry executed before each AI step.
    pub async fn prepare_step(
        &self,
        operation: &str,
        locator: Option<SemanticLocator>,
        url: Option<String>,
    ) -> Result<StepGateInfo, BotBrowserError> {
        self.check_chrome_secret_boundary(operation, url.as_deref())?;
        if let Some(ref raw_url) = url {
            if let Err(refusal) = self.check_navigation_url(raw_url) {
                let err_msg = refusal.to_string();
                let step_index = self.steps_used.load(Ordering::SeqCst);
                self.emit_event(BrowserAutomationEvent::StepFailed {
                    session_id: self.session_id.clone(),
                    step_index,
                    operation: operation.to_string(),
                    duration_ms: 0,
                    error: err_msg.clone(),
                });
                return Err(BotBrowserError::Cdp(err_msg));
            }
        }
        let pre_step = self.steps_used.load(Ordering::SeqCst);
        let was_paused = matches!(
            self.control_gate.mode(),
            BrowserControlMode::WaitingForTakeover { .. } | BrowserControlMode::UserTakeover { .. }
        );
        // Wait cleanly on tokio::sync::Notify if paused, or abort immediately if cancelled.
        // Arm `WaitPauseGuard` before `current_url().await` so aborting during URL lookup
        // or while suspended restores `Idle` and clears `pause_checkpoint_recorded`.
        {
            let mut wait_guard = WaitPauseGuard::new(self);
            if was_paused && !self.pause_checkpoint_recorded.swap(true, Ordering::SeqCst) {
                let reason = match self.control_gate.mode() {
                    BrowserControlMode::WaitingForTakeover { reason } => reason,
                    BrowserControlMode::UserTakeover { paused_at_step } => {
                        format!("User took over browser control at step {paused_at_step}")
                    }
                    _ => "Human takeover checkpoint".to_string(),
                };
                let current_url = tokio::time::timeout(
                    Duration::from_secs(5),
                    self.backend().current_url(),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .map(|u| redact_url_for_trace(&u));
                self.trace.lock().push_action(
                    current_url,
                    RecordedActionKind::HumanCheckpoint { reason },
                    None,
                );
            }

            let _human_wait_guard =
                was_paused.then(|| HumanWaitGuard::enter(Arc::clone(&self.active_human_waits)));
            let turn_cancel = self.turn_cancel_flag.lock().clone();
            self.control_gate
                .wait_if_paused_or_cancelled_with_cancel(
                    pre_step,
                    turn_cancel.as_deref(),
                    Some(super::cancel_signal_notify()),
                    Some(Duration::from_secs(300)),
                )
                .await?;
            wait_guard.disarm();
        }

        self.pause_checkpoint_recorded
            .store(false, Ordering::SeqCst);

        let mut refreshed_url = None;
        let mut refreshed_title = None;
        let mut refreshed_snapshot = None;
        if was_paused {
            self.emit_mode_if_changed();
            let (u, t, s) = self.capture_live_observation().await;
            refreshed_url = u;
            refreshed_title = t;
            refreshed_snapshot = s;
        }

        let max_steps = self.max_steps_per_run.load(Ordering::SeqCst).max(1);
        let step_num = self.steps_used.fetch_add(1, Ordering::SeqCst) + 1;
        let step_index = step_num - 1;
        if step_num > max_steps {
            let err_msg = format!(
                "Step budget exhausted ({max_steps} steps max) while attempting '{operation}' on session '{}'",
                self.session_id
            );
            self.emit_event(BrowserAutomationEvent::StepFailed {
                session_id: self.session_id.clone(),
                step_index,
                operation: operation.to_string(),
                duration_ms: 0,
                error: err_msg.clone(),
            });
            self.control_gate.complete_ai();
            self.emit_mode_if_changed();
            return Err(BotBrowserError::ScriptReplay(err_msg));
        }

        if matches!(self.control_gate.mode(), BrowserControlMode::Idle) {
            self.control_gate.start_ai(operation);
        }
        self.control_gate.set_active_step(step_index, operation);
        self.emit_mode_if_changed();

        let redacted_url = url.map(|u| redact_url_for_trace(&u));
        self.emit_event(BrowserAutomationEvent::StepStarted {
            session_id: self.session_id.clone(),
            step_index,
            operation: operation.to_string(),
            locator,
            url: redacted_url,
        });

        Ok(StepGateInfo {
            step_index,
            resumed_from_takeover: was_paused,
            refreshed_url,
            refreshed_title,
            refreshed_snapshot,
        })
    }

    pub fn emit_step_completed(
        &self,
        step_index: usize,
        operation: &str,
        duration_ms: u64,
        locator: Option<SemanticLocator>,
        url: Option<String>,
    ) {
        self.emit_event(BrowserAutomationEvent::StepCompleted {
            session_id: self.session_id.clone(),
            step_index,
            operation: operation.to_string(),
            duration_ms,
            locator,
            url: url.map(|u| redact_url_for_trace(&u)),
        });
    }

    pub fn emit_step_failed(
        &self,
        step_index: usize,
        operation: &str,
        duration_ms: u64,
        error: impl Into<String>,
    ) {
        self.emit_event(BrowserAutomationEvent::StepFailed {
            session_id: self.session_id.clone(),
            step_index,
            operation: operation.to_string(),
            duration_ms,
            error: error.into(),
        });
    }

    pub fn emit_frame_updated(
        &self,
        url: impl Into<String>,
        title: impl Into<String>,
        png_bytes: Vec<u8>,
        status_label: impl Into<String>,
        needs_takeover: bool,
        takeover_reason: Option<String>,
    ) {
        let raw_url = url.into();
        self.emit_event(BrowserAutomationEvent::FrameUpdated {
            session_id: self.session_id.clone(),
            url: redact_url_for_trace(&raw_url),
            title: title.into(),
            png_bytes,
            status_label: status_label.into(),
            needs_takeover,
            takeover_reason,
        });
    }

    pub fn emit_action_status(&self, label: impl Into<String>, x: Option<f64>, y: Option<f64>) {
        self.emit_event(BrowserAutomationEvent::ActionStatusUpdated {
            session_id: self.session_id.clone(),
            label: label.into(),
            x,
            y,
        });
    }

    /// Requests human takeover via `BrowserControlGate`, emits `TakeoverRequested` +
    /// `ControlModeChanged`, records a `HumanCheckpoint` boundary in `BrowserActionTrace`,
    /// optionally suspends on `tokio::sync::Notify` until `user_resume_ai()` / `user_cancel_ai()`,
    /// and refreshes live DOM & URL upon resume.
    pub async fn request_takeover_and_wait(
        &self,
        reason: &str,
        wait_for_finish: bool,
        record_checkpoint: bool,
    ) -> Result<TakeoverOutcome, BotBrowserError> {
        self.request_structured_takeover_and_wait(reason, None, wait_for_finish, record_checkpoint)
            .await
    }

    /// Structured variant of [`Self::request_takeover_and_wait`] carrying a typed
    /// [`TakeoverReason`] (e.g. `Payment` / `Login` / `Captcha` / `SensitiveAction`).
    pub async fn request_structured_takeover_and_wait(
        &self,
        reason: &str,
        takeover_reason: Option<TakeoverReason>,
        wait_for_finish: bool,
        record_checkpoint: bool,
    ) -> Result<TakeoverOutcome, BotBrowserError> {
        if self.control_gate.is_cancelled() {
            return Err(BotBrowserError::ControlCancelled(format!(
                "cancelled before takeover at step {}",
                self.steps_used.load(Ordering::SeqCst)
            )));
        }

        let paused_at_step = self.steps_used.load(Ordering::SeqCst);
        let clean_reason = if reason.trim().is_empty() {
            takeover_reason
                .as_ref()
                .map(|tr| format!("Human takeover required ({}): {}", tr.code(), tr.origin()))
                .unwrap_or_else(|| "User assistance requested".to_string())
        } else {
            reason.trim().to_string()
        };

        let mut wait_guard = WaitPauseGuard::new(self);
        let _waiter_guard = wait_for_finish.then(|| self.control_gate.register_waiter());
        self.control_gate.request_takeover(clean_reason.clone());
        self.emit_mode_if_changed();
        self.emit_event(BrowserAutomationEvent::TakeoverRequested {
            session_id: self.session_id.clone(),
            reason: clean_reason.clone(),
            paused_at_step,
            takeover_reason,
        });

        if record_checkpoint {
            let current_url = tokio::time::timeout(
                Duration::from_secs(5),
                self.backend().current_url(),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .map(|u| redact_url_for_trace(&u));
            self.pause_checkpoint_recorded.store(true, Ordering::SeqCst);
            self.trace.lock().push_action(
                current_url,
                RecordedActionKind::HumanCheckpoint {
                    reason: clean_reason.clone(),
                },
                None,
            );
        }

        if !wait_for_finish {
            wait_guard.disarm();
            return Ok(TakeoverOutcome {
                session_id: self.session_id.clone(),
                resumed: false,
                reason: clean_reason,
                paused_at_step,
                current_url: None,
                page_title: None,
                snapshot: None,
            });
        }

        let _human_wait_guard = HumanWaitGuard::enter(Arc::clone(&self.active_human_waits));
        let turn_cancel = self.turn_cancel_flag.lock().clone();
        self.control_gate
            .wait_if_paused_or_cancelled_with_cancel(
                paused_at_step,
                turn_cancel.as_deref(),
                Some(super::cancel_signal_notify()),
                Some(Duration::from_secs(300)),
            )
            .await?;
        drop(_human_wait_guard);
        wait_guard.disarm();

        self.pause_checkpoint_recorded
            .store(false, Ordering::SeqCst);
        self.emit_mode_if_changed();

        let (current_url, page_title, snapshot) = self.capture_live_observation().await;
        Ok(TakeoverOutcome {
            session_id: self.session_id.clone(),
            resumed: true,
            reason: clean_reason,
            paused_at_step,
            current_url,
            page_title,
            snapshot,
        })
    }

    pub async fn capture_live_observation(
        &self,
    ) -> (Option<String>, Option<String>, Option<BrowserSnapshot>) {
        let backend = self.backend();
        let url = tokio::time::timeout(Duration::from_secs(4), backend.current_url())
            .await
            .ok()
            .and_then(|r| r.ok())
            .map(|u| redact_url_for_trace(&u));
        let title = tokio::time::timeout(Duration::from_secs(4), backend.page_title())
            .await
            .ok()
            .and_then(|r| r.ok());
        let snapshot =
            match tokio::time::timeout(Duration::from_secs(10), backend.snapshot_dom()).await {
                Ok(Ok(mut snap)) => {
                    redact_snapshot_for_observation(&mut snap);
                    Some(snap)
                }
                _ => None,
            };
        (url, title, snapshot)
    }

    pub fn record_navigate(&self, url: &str, duration_ms: u64) {
        let redacted = redact_url_for_trace(url);
        let mut trace = self.trace.lock();
        if trace.initial_url.is_none() {
            trace.initial_url = Some(redacted.clone());
        }
        trace.push_action(
            Some(redacted.clone()),
            RecordedActionKind::Navigate { url: redacted },
            Some(duration_ms),
        );
    }

    pub fn record_click(
        &self,
        page_url: Option<String>,
        locator: SemanticLocator,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::Click { locator },
            Some(duration_ms),
        );
    }

    pub fn record_fill(
        &self,
        page_url: Option<String>,
        locator: SemanticLocator,
        raw_value: &str,
        explicit_is_secret: bool,
        vault_key_hint: Option<String>,
        parameter_name_hint: Option<String>,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        let (safe_value, is_secret) =
            redact_value_for_trace(raw_value, &locator, explicit_is_secret);
        let hint = if is_secret && vault_key_hint.is_none() {
            parameter_name_hint
                .as_deref()
                .map(|p| format!("secret.{p}"))
        } else {
            vault_key_hint
        };
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::Fill {
                locator,
                value: safe_value,
                is_secret,
                vault_key_hint: hint,
                parameter_name_hint,
            },
            Some(duration_ms),
        );
    }

    pub fn record_press_key(&self, page_url: Option<String>, key: String, duration_ms: u64) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::PressKey { key },
            Some(duration_ms),
        );
    }

    pub fn record_scroll(
        &self,
        page_url: Option<String>,
        delta_x: f64,
        delta_y: f64,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::Scroll { delta_x, delta_y },
            Some(duration_ms),
        );
    }

    pub fn record_wait_for(
        &self,
        page_url: Option<String>,
        locator: SemanticLocator,
        timeout_ms: u64,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::WaitFor {
                locator,
                timeout_ms,
            },
            Some(duration_ms),
        );
    }

    pub fn record_extract_text(
        &self,
        page_url: Option<String>,
        locator: SemanticLocator,
        output_key: String,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::ExtractText {
                locator,
                output_key,
            },
            Some(duration_ms),
        );
    }

    pub fn record_human_checkpoint(&self, page_url: Option<String>, reason: String) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        self.trace.lock().push_action(
            redacted_url,
            RecordedActionKind::HumanCheckpoint { reason },
            None,
        );
    }

    /// Appends actions from an already-recorded `BrowserActionTrace` (e.g. produced by
    /// `BrowserRunEngine::execute`) into this session's active trace with URL/secret redaction
    /// so `distill_browser_script_app` can compile the run into a 0-token `AutomationScriptApp`.
    pub fn append_trace(&self, other: &BrowserActionTrace) {
        let mut trace = self.trace.lock();
        if trace.initial_url.is_none() {
            trace.initial_url = other.initial_url.as_deref().map(redact_url_for_trace);
        }
        for rec in &other.actions {
            let safe_page_url = rec.page_url.as_deref().map(redact_url_for_trace);
            let safe_kind = match &rec.action {
                RecordedActionKind::Navigate { url } => {
                    let red = redact_url_for_trace(url);
                    if trace.initial_url.is_none() {
                        trace.initial_url = Some(red.clone());
                    }
                    RecordedActionKind::Navigate { url: red }
                }
                RecordedActionKind::Fill {
                    locator,
                    value,
                    is_secret,
                    vault_key_hint,
                    parameter_name_hint,
                } => {
                    let (safe_val, secret) = redact_value_for_trace(value, locator, *is_secret);
                    let hint = if secret && vault_key_hint.is_none() {
                        parameter_name_hint
                            .as_deref()
                            .map(|p| format!("secret.{p}"))
                    } else {
                        vault_key_hint.clone()
                    };
                    RecordedActionKind::Fill {
                        locator: locator.clone(),
                        value: safe_val,
                        is_secret: secret,
                        vault_key_hint: hint,
                        parameter_name_hint: parameter_name_hint.clone(),
                    }
                }
                other_kind => other_kind.clone(),
            };
            trace.push_action(safe_page_url, safe_kind, rec.duration_ms);
        }
    }

    pub fn record_vault_fill(
        &self,
        page_url: Option<String>,
        credential_id: &str,
        username_selector: &str,
        password_selector: &str,
        totp_selector: Option<&str>,
        submit_selector: Option<&str>,
        duration_ms: u64,
    ) {
        let redacted_url = page_url.map(|u| redact_url_for_trace(&u));
        let mut trace = self.trace.lock();
        trace.push_action(
            redacted_url.clone(),
            RecordedActionKind::Fill {
                locator: SemanticLocator::by_css(username_selector),
                value: String::new(),
                is_secret: true,
                vault_key_hint: Some(format!("{credential_id}:username")),
                parameter_name_hint: Some("username".to_string()),
            },
            Some(duration_ms),
        );
        trace.push_action(
            redacted_url.clone(),
            RecordedActionKind::Fill {
                locator: SemanticLocator::by_css(password_selector),
                value: String::new(),
                is_secret: true,
                vault_key_hint: Some(format!("{credential_id}:password")),
                parameter_name_hint: Some("password".to_string()),
            },
            Some(duration_ms),
        );
        if let Some(totp_sel) = totp_selector {
            trace.push_action(
                redacted_url.clone(),
                RecordedActionKind::Fill {
                    locator: SemanticLocator::by_css(totp_sel),
                    value: String::new(),
                    is_secret: true,
                    vault_key_hint: Some(format!("{credential_id}:totp")),
                    parameter_name_hint: Some("totp".to_string()),
                },
                Some(duration_ms),
            );
        }
        if let Some(submit_sel) = submit_selector {
            trace.push_action(
                redacted_url,
                RecordedActionKind::Click {
                    locator: SemanticLocator::by_css(submit_sel),
                },
                Some(duration_ms),
            );
        }
    }

    /// Suspends on `BrowserControlGate` / `tokio::sync::Notify` while polling a registered
    /// `BrowserSessionBackend` for QR login redirect or auth cookie appearance (zero duplicate tab).
    pub async fn wait_for_qr_assist_or_resume(
        &self,
        step_index: usize,
        card_id: String,
        initial_url: &str,
        success_url_contains: Option<&str>,
        auth_cookie_names: &[String],
        refresh_interval: Duration,
        max_wait: Duration,
    ) -> Result<QrAssistResult, BotBrowserError> {
        let mut wait_guard = WaitPauseGuard::new(self);
        let _waiter_guard = self.control_gate.register_waiter();
        let backend = self.backend();
        let initial_cookies: HashMap<String, String> =
            tokio::time::timeout(Duration::from_secs(5), backend.export_cookies(None))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.name.clone(), c.value.clone()))
                .collect();

        let refresh_interval = refresh_interval.max(Duration::from_millis(10));
        let max_wait = max_wait.max(refresh_interval);
        let started = tokio::time::Instant::now();
        let mut poll_attempts = 0u32;
        let turn_cancel = self.turn_cancel_flag.lock().clone();

        loop {
            if turn_cancel.as_ref().is_some_and(|f| f.load(Ordering::SeqCst)) {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "QR assist cancelled by turn cancellation at step {step_index}"
                )));
            }
            tokio::select! {
                gate_res = self.control_gate.wait_if_paused_or_cancelled_with_cancel(
                    step_index,
                    turn_cancel.as_deref(),
                    Some(super::cancel_signal_notify()),
                    None,
                ) => {
                    gate_res?;
                    wait_guard.disarm();
                    self.pause_checkpoint_recorded.store(false, Ordering::SeqCst);
                    self.emit_mode_if_changed();
                    let current_url = tokio::time::timeout(
                        Duration::from_secs(5),
                        backend.current_url(),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|u| redact_url_for_trace(&u));
                    return Ok(QrAssistResult {
                        status: "qr_login_succeeded".to_string(),
                        card_id,
                        redirected_url: current_url,
                        matched_cookie: None,
                        poll_attempts,
                    });
                }
                _ = tokio::time::sleep(refresh_interval) => {}
            }

            if self.control_gate.is_cancelled()
                || turn_cancel.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
            {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "QR assist cancelled at step {step_index}"
                )));
            }

            poll_attempts += 1;
            let current_url = tokio::time::timeout(Duration::from_secs(5), backend.current_url())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_else(|| initial_url.to_string());
            let current_cookies: HashMap<String, String> =
                tokio::time::timeout(Duration::from_secs(5), backend.export_cookies(None))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| (c.name.clone(), c.value.clone()))
                    .collect();

            let url_matched = success_url_contains
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|needle| current_url.contains(needle));
            let url_changed = current_url != initial_url;
            let matched_cookie = if auth_cookie_names.is_empty() {
                current_cookies
                    .iter()
                    .find(|(k, v)| !v.is_empty() && initial_cookies.get(*k) != Some(*v))
                    .map(|(k, _)| k.clone())
            } else {
                auth_cookie_names
                    .iter()
                    .find(|name| {
                        current_cookies
                            .get(*name)
                            .is_some_and(|v| !v.is_empty() && initial_cookies.get(*name) != Some(v))
                    })
                    .cloned()
            };

            if url_matched || url_changed || matched_cookie.is_some() {
                wait_guard.disarm();
                self.control_gate.user_resume_ai();
                self.pause_checkpoint_recorded
                    .store(false, Ordering::SeqCst);
                self.emit_mode_if_changed();
                return Ok(QrAssistResult {
                    status: "qr_login_succeeded".to_string(),
                    card_id,
                    redirected_url: Some(redact_url_for_trace(&current_url)),
                    matched_cookie,
                    poll_attempts,
                });
            }

            if started.elapsed() >= max_wait {
                wait_guard.disarm();
                self.control_gate.user_resume_ai();
                self.pause_checkpoint_recorded
                    .store(false, Ordering::SeqCst);
                self.emit_mode_if_changed();
                return Ok(QrAssistResult {
                    status: "expired".to_string(),
                    card_id,
                    redirected_url: None,
                    matched_cookie: None,
                    poll_attempts,
                });
            }
        }
    }

    /// Compiles the active (or last completed) `BrowserActionTrace` into a validated,
    /// secret-free `AutomationScriptApp`, emits `TraceCompleted` (if needed, once) and
    /// `ScriptDistilled`, and caches the resulting app.
    pub fn distill_script_app(
        &self,
        mut meta: ScriptAppMetadata,
    ) -> Result<AutomationScriptApp, BotBrowserError> {
        let (trace, had_active_actions) = {
            let active = self.trace.lock();
            if !active.actions.is_empty() {
                let mut completed = active.clone();
                completed.mark_completed();
                (completed, true)
            } else {
                drop(active);
                let prev = self.last_completed_trace.lock().clone().ok_or_else(|| {
                    BotBrowserError::ScriptCompilation(format!(
                        "No browser actions recorded yet for session '{}'",
                        self.session_id
                    ))
                })?;
                (prev, false)
            }
        };

        if meta.target_domains.is_empty() {
            meta.target_domains = infer_target_domains_from_trace(&trace);
        }

        let app = ScriptCompiler::compile_from_trace(&trace, meta)?;
        if had_active_actions {
            let _ = self.finalize_trace();
        }
        *self.last_distilled_app.lock() = Some(app.clone());
        self.emit_event(BrowserAutomationEvent::ScriptDistilled {
            session_id: self.session_id.clone(),
            app: app.clone(),
        });
        Ok(app)
    }

    /// Deterministically replays a compiled `AutomationScriptApp` against this session's
    /// live `BrowserSessionBackend` with zero LLM inference (`used_llm == false`).
    pub async fn replay_script_app(
        &self,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
    ) -> Result<ScriptReplayReport, BotBrowserError> {
        let _lock = self.ai_lock.clone().try_lock_owned().map_err(|_| {
            BotBrowserError::Cdp(format!(
                "Browser session '{}' is currently locked by another active AI run",
                self.session_id
            ))
        })?;

        self.control_gate.reset();
        self.steps_used.store(0, Ordering::SeqCst);
        self.pause_checkpoint_recorded
            .store(false, Ordering::SeqCst);

        if self.is_chrome_extension_tab() {
            let has_secret_step = app.parameters.iter().any(|p| p.is_secret)
                || app.steps.iter().any(|step| match step {
                    ScriptStep::Fill {
                        locator,
                        secret_vault_key,
                        ..
                    } => secret_vault_key.is_some() || locator.is_sensitive_hint(),
                    _ => false,
                });
            if has_secret_step {
                let origin_hint = app.target_domains.first().map(|d| format!("https://{d}"));
                self.check_chrome_secret_boundary("submit_secret", origin_hint.as_deref())?;
            }
        }

        let backend = self.backend();
        let default_resolver = if self.is_chrome_extension_tab() {
            None
        } else {
            self.source
                .read()
                .orchestrator()
                .map(|orch| CredentialVaultSecretResolver::new(Arc::clone(orch.vault())))
        };
        let resolver_ref: Option<&dyn VaultSecretResolver> = if self.is_chrome_extension_tab() {
            None
        } else {
            match vault_resolver {
                Some(r) => Some(r),
                None => default_resolver
                    .as_ref()
                    .map(|r| r as &dyn VaultSecretResolver),
            }
        };

        // Synchronously transition and emit `AiControlling` before starting replay so fast
        // backends never race past an unpolled watcher task.
        self.control_gate
            .start_ai(format!("Replaying {}", app.name));
        self.emit_mode_if_changed();

        struct ReplayModeDropGuard<'a> {
            session: &'a BrowserAutomationSession,
            watcher: Option<tokio::task::JoinHandle<()>>,
            finished: bool,
        }
        impl<'a> ReplayModeDropGuard<'a> {
            fn finish(&mut self) {
                if !self.finished {
                    self.finished = true;
                    if let Some(h) = self.watcher.take() {
                        h.abort();
                    }
                    self.session.control_gate.complete_ai();
                    self.session.emit_mode_if_changed();
                }
            }
        }
        impl Drop for ReplayModeDropGuard<'_> {
            fn drop(&mut self) {
                self.finish();
            }
        }

        let mut mode_rx = self.control_gate.subscribe();
        let sid = self.session_id.clone();
        let last_mode = Arc::clone(&self.last_emitted_mode);
        let local_tx = self.event_tx.clone();
        let reg_tx = self.registry_event_tx.clone();
        let watcher = tokio::spawn(async move {
            while mode_rx.changed().await.is_ok() {
                let mode = mode_rx.borrow().clone();
                emit_mode_transition(&sid, mode, &last_mode, &local_tx, reg_tx.as_ref());
            }
        });
        let mut mode_guard = ReplayModeDropGuard {
            session: self,
            watcher: Some(watcher),
            finished: false,
        };

        let start = Instant::now();
        let report = DeterministicScriptRunner::run(
            backend.as_ref(),
            app,
            params,
            resolver_ref,
            Some(&self.control_gate),
        )
        .await;

        mode_guard.finish();

        match report {
            Ok(rep) => {
                let safe_final_url = rep.final_url.as_deref().map(redact_url_for_trace);
                for (idx, metric) in rep.step_timings.iter().enumerate() {
                    if metric.success {
                        self.emit_event(BrowserAutomationEvent::StepCompleted {
                            session_id: self.session_id.clone(),
                            step_index: metric.step_index.unwrap_or(idx),
                            operation: metric.operation.clone(),
                            duration_ms: metric.duration_ms,
                            locator: None,
                            url: safe_final_url.clone(),
                        });
                    } else {
                        self.emit_event(BrowserAutomationEvent::StepFailed {
                            session_id: self.session_id.clone(),
                            step_index: metric.step_index.unwrap_or(idx),
                            operation: metric.operation.clone(),
                            duration_ms: metric.duration_ms,
                            error: metric
                                .detail
                                .clone()
                                .or_else(|| rep.error.clone())
                                .unwrap_or_else(|| "script step failed".to_string()),
                        });
                    }
                }
                Ok(rep)
            }
            Err(err) => {
                self.emit_event(BrowserAutomationEvent::StepFailed {
                    session_id: self.session_id.clone(),
                    step_index: 0,
                    operation: "script_replay".to_string(),
                    duration_ms: start.elapsed().as_millis() as u64,
                    error: err.to_string(),
                });
                Err(err)
            }
        }
    }

    /// Inspects live browser tab & engine health without acquiring `ai_lock`.
    pub async fn health_report(&self) -> BrowserHealthReport {
        self.backend().health_report().await
    }

    /// Executes a self-healing recovery action (`inspect`, `reload`, `hard_reload`,
    /// `dismiss_dialog`, `restart_tab`, `restart_engine`) on the underlying browser backend.
    pub async fn recover(&self, action: &str) -> Result<String, BotBrowserError> {
        self.backend().recover(action).await
    }

    /// Performs a lightweight, strictly read-only passive page probe for [`WatchRuntime`]
    /// without mutating the DOM, triggering `innerText` layout reflows, or holding `ai_lock`.
    pub async fn passive_observe_page(
        &self,
        selector_present: Option<&str>,
        selector_gone: Option<&str>,
        text_contains: Option<&str>,
        text_absent: Option<&str>,
        js_condition: Option<&str>,
    ) -> Result<PassivePageObservation, BotBrowserError> {
        self.passive_observe_page_since(
            selector_present,
            selector_gone,
            text_contains,
            text_absent,
            js_condition,
            0,
        )
        .await
    }

    /// Variant of [`Self::passive_observe_page`] that returns transient toast/alert/error events
    /// observed after `since_seq` (or recent events within 15s when `since_seq == 0`).
    pub async fn passive_observe_page_since(
        &self,
        selector_present: Option<&str>,
        selector_gone: Option<&str>,
        text_contains: Option<&str>,
        text_absent: Option<&str>,
        js_condition: Option<&str>,
        since_seq: u64,
    ) -> Result<PassivePageObservation, BotBrowserError> {
        let backend = self.backend();
        let sel_present_json =
            serde_json::to_string(&selector_present).unwrap_or_else(|_| "null".into());
        let sel_gone_json = serde_json::to_string(&selector_gone).unwrap_or_else(|_| "null".into());
        let text_contains_json =
            serde_json::to_string(&text_contains).unwrap_or_else(|_| "null".into());
        let text_absent_json =
            serde_json::to_string(&text_absent).unwrap_or_else(|_| "null".into());
        let js_cond_block = match js_condition.map(str::trim).filter(|s| !s.is_empty()) {
            Some(expr) => format!(
                "try {{ jsMatched = Boolean(({expr})); }} catch (_) {{ jsMatched = false; }}"
            ),
            None => "jsMatched = null;".to_owned(),
        };

        let probe_js = format!(
            r#"(() => {{
  const selPresent = {sel_present_json};
  const selGone = {sel_gone_json};
  const txtContains = {text_contains_json};
  const txtAbsent = {text_absent_json};
  const sinceSeq = {since_seq};
  let transientEvents = [];
  let inlineErrors = [];
  let observerSeq = 0;
  let pendingRequests = 0;
  try {{
    {FABUSHI_OBSERVER_BOOT_JS};
    const obs = window.__fabushiObserver;
    if (obs) {{
      if (typeof obs.scanVisible === "function") obs.scanVisible();
      observerSeq = typeof obs.seq === "function" ? Number(obs.seq() || 0) : 0;
      if (sinceSeq > 0 && typeof obs.eventsSince === "function") {{
        transientEvents = obs.eventsSince(sinceSeq, 30000) || [];
      }} else if (typeof obs.recent === "function") {{
        transientEvents = obs.recent(15000, 12) || [];
      }}
      if (typeof obs.inlineErrors === "function") {{
        inlineErrors = obs.inlineErrors() || [];
      }}
      if (typeof obs.state === "function") {{
        const st = obs.state(sinceSeq);
        if (st && typeof st.pending_requests === "number") pendingRequests = st.pending_requests;
      }}
    }}
  }} catch (_) {{}}
  const raw = String((document.body && document.body.textContent) || "").replace(/\s+/g, " ").trim();
  let h = 2166136261 >>> 0;
  for (let i = 0; i < raw.length; i++) {{
    h ^= raw.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }}
  let selectorPresent = null;
  if (selPresent) {{
    try {{ selectorPresent = Boolean(document.querySelector(selPresent)); }} catch (_) {{ selectorPresent = false; }}
  }}
  let selectorGone = null;
  if (selGone) {{
    try {{ selectorGone = !document.querySelector(selGone); }} catch (_) {{ selectorGone = false; }}
  }}
  const toastHit = txtContains ? transientEvents.some((e) => e && typeof e.text === "string" && e.text.includes(txtContains)) : false;
  const textContains = txtContains ? (raw.includes(txtContains) || toastHit) : null;
  const textAbsent = txtAbsent ? !raw.includes(txtAbsent) : null;
  let jsMatched = null;
  {js_cond_block}
  return JSON.stringify({{
    url: String(window.location.href || ""),
    title: String(document.title || ""),
    ready_state: String(document["ready" + "State"] || ""),
    text_len: raw.length,
    text_hash: h.toString(16) + ":" + raw.length,
    text_tail: raw.slice(Math.max(0, raw.length - 1200)),
    selector_present: selectorPresent,
    selector_gone: selectorGone,
    text_contains: textContains,
    text_absent: textAbsent,
    js_matched: jsMatched,
    transient_events: transientEvents,
    inline_errors: inlineErrors,
    observer_seq: observerSeq,
    pending_requests: pendingRequests
  }});
}})()"#
        );

        let eval_res =
            tokio::time::timeout(Duration::from_secs(6), backend.eval_js(&probe_js)).await;
        match eval_res {
            Ok(Ok(val)) => {
                let parsed: Option<PassivePageObservation> = if let Some(s) = val.as_str() {
                    serde_json::from_str::<PassivePageObservation>(s).ok()
                } else {
                    serde_json::from_value::<PassivePageObservation>(val).ok()
                };
                if let Some(mut obs) = parsed {
                    obs.url = redact_url_for_trace(&obs.url);
                    let redactor = SecretRedactor::default();
                    obs.text_tail = redactor.redact_text(&obs.text_tail).0;
                    for ev in &mut obs.transient_events {
                        let (clean, _) = redactor.redact_text(&ev.text);
                        ev.text = if looks_like_secret_value(&clean) {
                            "[REDACTED]".to_owned()
                        } else {
                            clean
                        };
                    }
                    for err in &mut obs.inline_errors {
                        let (clean, _) = redactor.redact_text(err);
                        *err = if looks_like_secret_value(&clean) {
                            "[REDACTED]".to_owned()
                        } else {
                            clean
                        };
                    }
                    return Ok(obs);
                }
            }
            Ok(Err(err)) => {
                // Propagate real transport/CDP failures so WatchRuntime can detect browser hangs/crashes.
                let low = err.to_string().to_ascii_lowercase();
                if low.contains("timed out")
                    || low.contains("disconnected")
                    || low.contains("crashed")
                    || low.contains("terminated")
                {
                    return Err(err);
                }
            }
            Err(_) => {
                return Err(BotBrowserError::Cdp(
                    "passive browser observation timed out after 6s".to_owned(),
                ));
            }
        }

        // Fallback for mock/test backends whose `eval_js` doesn't interpret JS: synthesize from `snapshot_dom()`.
        let mut snap = backend.snapshot_dom().await?;
        redact_snapshot_for_observation(&mut snap);
        let text = snap.text_excerpt;
        let text_len = text.chars().count();
        let text_hash = format!("{:x}:{text_len}", fnv1a_32(text.as_bytes()));
        let redactor = SecretRedactor::default();
        let text_tail = redactor.redact_text(&tail_chars_str(&text, 1200)).0;
        let selector_present_res = selector_present.map(|sel| {
            snap.interactive_elements
                .iter()
                .any(|el| el.selector == sel || el.text.contains(sel))
        });
        let selector_gone_res = selector_gone.map(|sel| {
            !snap
                .interactive_elements
                .iter()
                .any(|el| el.selector == sel || el.text.contains(sel))
        });
        let filtered_events: Vec<BrowserTransientEvent> = snap
            .transient_events
            .into_iter()
            .filter(|ev| since_seq == 0 || ev.seq > since_seq)
            .collect();
        let text_contains_res = text_contains
            .map(|n| text.contains(n) || filtered_events.iter().any(|ev| ev.text.contains(n)));
        Ok(PassivePageObservation {
            url: snap.url,
            title: snap.title,
            ready_state: "complete".to_owned(),
            text_len,
            text_hash,
            text_tail,
            selector_present: selector_present_res,
            selector_gone: selector_gone_res,
            text_contains: text_contains_res,
            text_absent: text_absent.map(|n| !text.contains(n)),
            js_matched: None,
            transient_events: filtered_events,
            inline_errors: snap.inline_errors,
            observer_seq: snap.observer_seq,
            pending_requests: 0,
        })
    }
}

/// Lightweight, read-only page observation returned by [`BrowserAutomationSession::passive_observe_page`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassivePageObservation {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub ready_state: String,
    #[serde(default)]
    pub text_len: usize,
    #[serde(default)]
    pub text_hash: String,
    #[serde(default)]
    pub text_tail: String,
    #[serde(default)]
    pub selector_present: Option<bool>,
    #[serde(default)]
    pub selector_gone: Option<bool>,
    #[serde(default)]
    pub text_contains: Option<bool>,
    #[serde(default)]
    pub text_absent: Option<bool>,
    #[serde(default)]
    pub js_matched: Option<bool>,
    #[serde(default)]
    pub transient_events: Vec<BrowserTransientEvent>,
    #[serde(default)]
    pub inline_errors: Vec<String>,
    #[serde(default)]
    pub observer_seq: u64,
    #[serde(default)]
    pub pending_requests: u32,
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 2166136261;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    h
}

fn tail_chars_str(s: &str, max: usize) -> String {
    let len = s.chars().count();
    if len <= max {
        s.to_owned()
    } else {
        s.chars().skip(len - max).collect()
    }
}

/// Unified tab entry returned when listing built-in CEF tabs alongside a requester's
/// shared personal Chrome extension tabs (`chrome:<member_hash8>:<device_hash6>:<tab_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedBrowserTabEntry {
    pub tab_id: String,
    pub backend_kind: BrowserBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub active: bool,
    pub is_chrome_extension: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// Async factory invoked by [`BrowserSessionRegistry::resolve_session`] to lazily attach a
/// platform-native browser tab (e.g. macOS `WKWebView` with hardware H.264/HEVC/AAC & shared
/// persistent cookies) before falling back to the standalone CEF / headless Chrome orchestrator.
pub type NativeBrowserBackendFactory = Arc<
    dyn Fn(
            String,
            Option<NormalizedOrigin>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<Arc<dyn BrowserSessionBackend>, BotBrowserError>,
                    > + Send,
            >,
        > + Send
        + Sync,
>;

/// Ownership and bot-visibility scope for a built-in browser tab session.
///
/// Security invariants:
/// - User-opened right-sidebar browser tabs default to `bot_visible = false` and
///   `owner_chat_id = Some(chat_id)`: they are isolated per chat in the UI and hidden from
///   ALL bots until explicitly dragged into a bot chat.
/// - Dragging a tab into a bot chat sets `owner_chat_id = Some(target_chat_id)` and
///   `bot_visible = true`, granting access exclusively to that bot while revoking all others.
/// - Bot-created automation tabs (`btab_*`, `local_chat_*`) record `owner_chat_id = Some(chat_id)`
///   and `bot_visible = true`, isolating them strictly from other bots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabVisibilityScope {
    pub owner_chat_id: Option<i64>,
    pub bot_visible: bool,
}

fn extract_embedded_chat_id(session_id: &str) -> Option<i64> {
    let rest = session_id
        .strip_prefix("local_chat_")
        .or_else(|| session_id.strip_prefix("local_group_"))?;
    let digits = rest.split('_').next()?;
    digits.parse::<i64>().ok().filter(|&cid| cid > 0)
}

/// Extracts the Side Chat `thread_id` embedded in a canonical local session ID
/// (`local_chat_<cid>_bot_<bid>_thread_<tid>` or `local_chat_<cid>_thread_<tid>`), if present.
pub fn extract_embedded_thread_id(session_id: &str) -> Option<String> {
    let trimmed = session_id.trim();
    if !trimmed.starts_with("local_chat_") && !trimmed.starts_with("local_group_") {
        return None;
    }
    let (_, suffix) = trimmed.rsplit_once("_thread_")?;
    let tid = suffix.trim();
    (!tid.is_empty()).then(|| tid.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTaskSpaceRecord {
    pub space_id: String,
    pub ledger_space_id: u64,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTaskSpaceSummary {
    pub space_id: String,
    pub ledger_space_id: u64,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub user_control_pending: bool,
    pub tabs: Vec<ManagedPage>,
    pub unmanaged_targets: BTreeMap<String, PageOrigin>,
    pub retained_targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpaceFinishSummary {
    pub space_id: String,
    pub name: String,
    pub keep_policy: String,
    pub plan: FinishPlan,
}

fn default_page_ledger_root() -> PathBuf {
    if let Some(home) = std::env::var_os("FABUSHI_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return home.join("browser_spaces");
    }
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return home.join(".fabushi").join("browser_spaces");
    }
    std::env::temp_dir().join("fabushi_browser_spaces")
}

/// Shared registry mapping `session_id`s to active `BrowserAutomationSession`s.
/// Supports registered in-app `Arc<dyn BrowserSessionBackend>` tabs (zero duplicate tab
/// spawning), lazy built-in native WebKit / CEF / CDP session creation,
/// `PageLedgerStore`-backed TaskSpaces protecting user-opened tabs, and
/// requester-isolated Chrome extension tabs routed through `ExtensionHub` + `ExtensionBridgeBackend`.
pub struct BrowserSessionRegistry {
    sessions: SyncRwLock<HashMap<String, Arc<BrowserAutomationSession>>>,
    tab_visibility: SyncRwLock<HashMap<String, BrowserTabVisibilityScope>>,
    tab_owner_threads: SyncRwLock<HashMap<String, String>>,
    tab_origins: SyncRwLock<HashMap<String, PageOrigin>>,
    tab_profiles: SyncRwLock<HashMap<String, String>>,
    tab_openers: SyncRwLock<HashMap<String, String>>,
    page_ledger_store: SyncRwLock<PageLedgerStore>,
    task_spaces: SyncRwLock<BTreeMap<String, BrowserTaskSpaceRecord>>,
    next_ledger_space_id: AtomicU64,
    orchestrator: Arc<SyncRwLock<Option<Arc<BotBrowserOrchestrator>>>>,
    fingerprint_profile_manager:
        SyncRwLock<Option<Arc<bot_browser::FingerprintProfileManager>>>,
    proxy_bridge_manager: Arc<bot_browser::ProxyBridgeManager>,
    native_backend_factory: SyncRwLock<Option<NativeBrowserBackendFactory>>,
    extension_hub: SyncRwLock<Option<Arc<ExtensionHub>>>,
    default_extension_member_id: SyncRwLock<Option<String>>,
    active_session_id: SyncRwLock<Option<String>>,
    default_config: SyncRwLock<BrowserSessionConfig>,
    origin_policy: SyncRwLock<OriginPolicyConfig>,
    origin_policy_explicitly_set: AtomicBool,
    origin_approval_gate: Arc<OriginApprovalGate>,
    active_human_waits: Arc<AtomicUsize>,
    safety_policy: SyncRwLock<BrowserPolicy>,
    event_tx: broadcast::Sender<BrowserAutomationEvent>,
}

impl Default for BrowserSessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserSessionRegistry {
    pub fn new() -> Self {
        Self::with_config(BrowserSessionConfig::default())
    }

    pub fn with_config(config: BrowserSessionConfig) -> Self {
        let cap = config.event_channel_capacity.max(16);
        let (event_tx, _) = broadcast::channel(cap);
        let instance_id = format!("inst_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let active_human_waits = Arc::new(AtomicUsize::new(0));
        Self {
            sessions: SyncRwLock::new(HashMap::new()),
            tab_visibility: SyncRwLock::new(HashMap::new()),
            tab_owner_threads: SyncRwLock::new(HashMap::new()),
            tab_origins: SyncRwLock::new(HashMap::new()),
            tab_profiles: SyncRwLock::new(HashMap::new()),
            tab_openers: SyncRwLock::new(HashMap::new()),
            page_ledger_store: SyncRwLock::new(PageLedgerStore::new(
                default_page_ledger_root(),
                Some(instance_id),
            )),
            task_spaces: SyncRwLock::new(BTreeMap::new()),
            next_ledger_space_id: AtomicU64::new(1),
            orchestrator: Arc::new(SyncRwLock::new(None)),
            fingerprint_profile_manager: SyncRwLock::new(None),
            proxy_bridge_manager: Arc::new(bot_browser::ProxyBridgeManager::new()),
            native_backend_factory: SyncRwLock::new(None),
            extension_hub: SyncRwLock::new(None),
            default_extension_member_id: SyncRwLock::new(None),
            active_session_id: SyncRwLock::new(None),
            default_config: SyncRwLock::new(config),
            origin_policy: SyncRwLock::new(OriginPolicyConfig::default()),
            origin_policy_explicitly_set: AtomicBool::new(false),
            origin_approval_gate: Arc::new(OriginApprovalGate::new_with_wait_counter(Arc::clone(
                &active_human_waits,
            ))),
            active_human_waits,
            safety_policy: SyncRwLock::new(default_browser_safety_policy()),
            event_tx,
        }
    }

    /// Number of interactive human approval or browser takeover waits currently suspended.
    pub fn active_human_waits(&self) -> usize {
        self.active_human_waits.load(Ordering::SeqCst)
    }

    /// Shared atomic counter incremented while any domain approval or browser takeover gate is
    /// waiting on the user, used by the tool timeout guard to pause execution timers cleanly.
    pub fn human_wait_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active_human_waits)
    }

    /// Overrides the filesystem directory used by [`PageLedgerStore`] (useful for isolated tests
    /// and per-workspace data directories).
    pub fn set_page_ledger_dir(&self, root_dir: impl Into<PathBuf>) {
        let instance_id = self
            .page_ledger_store
            .read()
            .browser_instance_id()
            .map(ToString::to_string);
        *self.page_ledger_store.write() = PageLedgerStore::new(root_dir, instance_id);
    }

    pub fn page_ledger_store(&self) -> PageLedgerStore {
        self.page_ledger_store.read().clone()
    }

    /// Attaches a shared [`bot_browser::FingerprintProfileManager`] for Bot/AI profile tools.
    pub fn set_fingerprint_profile_manager(
        &self,
        manager: Arc<bot_browser::FingerprintProfileManager>,
    ) {
        *self.fingerprint_profile_manager.write() = Some(manager);
    }

    pub fn fingerprint_profile_manager(
        &self,
    ) -> Option<Arc<bot_browser::FingerprintProfileManager>> {
        self.fingerprint_profile_manager.read().clone()
    }

    pub fn proxy_bridge_manager(&self) -> Arc<bot_browser::ProxyBridgeManager> {
        Arc::clone(&self.proxy_bridge_manager)
    }

    /// Binds a persistent fingerprint `profile_id` to `session_id` inside this registry so
    /// session resolution, Desktop UI tab badges, and diagnostics all honor the exact profile.
    pub fn set_tab_profile(&self, session_id: impl Into<String>, profile_id: impl Into<String>) {
        let sid = session_id.into();
        let trimmed_sid = sid.trim();
        let pid = profile_id.into();
        let trimmed_pid = pid.trim();
        if trimmed_sid.is_empty() {
            return;
        }
        if trimmed_pid.is_empty() || trimmed_pid.eq_ignore_ascii_case("default") {
            self.tab_profiles.write().remove(trimmed_sid);
        } else {
            self.tab_profiles
                .write()
                .insert(trimmed_sid.to_string(), trimmed_pid.to_string());
        }
    }

    /// Removes any fingerprint `profile_id` recorded for `session_id`.
    pub fn clear_tab_profile(&self, session_id: &str) -> Option<String> {
        self.tab_profiles.write().remove(session_id.trim())
    }

    /// Returns the fingerprint `profile_id` explicitly recorded for `session_id`, if any.
    pub fn tab_profile_id(&self, session_id: &str) -> Option<String> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.tab_profiles.read().get(trimmed).cloned()
    }

    /// Resolves the effective fingerprint `profile_id` bound to `session_id` across both this
    /// registry and any attached [`BotBrowserOrchestrator`].
    pub fn effective_tab_profile_id(
        &self,
        session_id: &str,
        orchestrator_override: Option<&Arc<BotBrowserOrchestrator>>,
    ) -> Option<String> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(pid) = self.tab_profiles.read().get(trimmed).cloned() {
            return Some(pid);
        }
        if let Some(orch) = orchestrator_override {
            if let Some(pid) = orch.active_session_profile(trimmed) {
                return Some(pid);
            }
        }
        if let Some(orch) = self.orchestrator() {
            if let Some(pid) = orch.active_session_profile(trimmed) {
                return Some(pid);
            }
        }
        None
    }

    /// Returns the attached [`bot_browser::FingerprintProfileManager`] or lazily opens the default
    /// fail-closed store under `~/.fabushi/browser_profiles`.
    pub fn ensure_fingerprint_profile_manager(
        &self,
    ) -> Result<Arc<bot_browser::FingerprintProfileManager>, BotBrowserError> {
        if let Some(existing) = self.fingerprint_profile_manager.read().clone() {
            return Ok(existing);
        }
        let mut guard = self.fingerprint_profile_manager.write();
        if let Some(ref existing) = *guard {
            return Ok(Arc::clone(existing));
        }
        let root = super::browser_profile_tools::default_fingerprint_profiles_root();
        let opened = Arc::new(bot_browser::FingerprintProfileManager::open_default(root)?);
        *guard = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// Explicitly marks whether a tab session was opened by an agent (`PageOrigin::Agent`)
    /// or by the user / unknown origin (`PageOrigin::Unknown`).
    pub fn mark_tab_origin(&self, session_id: impl Into<String>, origin: PageOrigin) {
        let sid = session_id.into();
        if !sid.trim().is_empty() {
            self.tab_origins.write().insert(sid, origin);
        }
    }

    /// Returns the provenance (`PageOrigin::Agent` vs `PageOrigin::Unknown`) for `session_id`.
    /// Unknown/user tabs default safely to `PageOrigin::Unknown` so they are never auto-closed.
    pub fn tab_origin(&self, session_id: &str) -> PageOrigin {
        if session_id.starts_with("chrome:") {
            return PageOrigin::Unknown;
        }
        if let Some(origin) = self.tab_origins.read().get(session_id).copied() {
            return origin;
        }
        if let Some(vis) = self.tab_visibility.read().get(session_id) {
            if !vis.bot_visible {
                return PageOrigin::Unknown;
            }
        }
        if session_id.starts_with("btab_")
            || session_id.starts_with("atab_")
            || session_id.starts_with("local_chat_")
            || session_id.starts_with("local_group_")
        {
            return PageOrigin::Agent;
        }
        PageOrigin::Unknown
    }

    /// Returns `true` when `tab_id` MUST NOT be closed by automated `browser_tabs(close)` or
    /// `browser_tabs(finish)` (personal Chrome tabs, unshared user sidebar tabs, or any tab
    /// whose provenance is `PageOrigin::Unknown` in either registry metadata or `PageLedgerStore`).
    pub fn is_tab_protected_from_close(&self, tab_id: &str) -> bool {
        if tab_id.starts_with("chrome:") {
            return true;
        }
        if self
            .tab_visibility
            .read()
            .get(tab_id)
            .is_some_and(|v| !v.bot_visible)
        {
            return true;
        }
        if self.tab_origin(tab_id) == PageOrigin::Unknown {
            return true;
        }
        let store = self.page_ledger_store();
        if let Ok(ledgers) = store.list_spaces() {
            for ledger in ledgers {
                if ledger
                    .pages
                    .values()
                    .any(|p| p.target_id == tab_id && p.opened_by == PageOrigin::Unknown)
                {
                    return true;
                }
                if ledger.unmanaged_targets.get(tab_id) == Some(&PageOrigin::Unknown) {
                    return true;
                }
            }
        }
        false
    }

    pub fn emit_task_space_updated(
        &self,
        rec: &BrowserTaskSpaceRecord,
        tab_session_ids: Vec<String>,
    ) {
        let _ = self.event_tx.send(BrowserAutomationEvent::TaskSpaceUpdated {
            space_id: rec.space_id.clone(),
            name: rec.name.clone(),
            status: rec.status.clone(),
            active_session_id: rec.active_session_id.clone(),
            tab_session_ids,
            action_label: rec.action_label.clone(),
        });
    }

    /// Resolves either a ledger page label (`p1`, `p2`, ...) or raw `session_id` to its target `session_id`.
    pub fn resolve_tab_or_label(&self, space_id: Option<&str>, tab_or_label: &str) -> String {
        let trimmed = tab_or_label.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let store = self.page_ledger_store();
        if let Some(sid) = space_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(rec) = self.task_spaces.read().get(sid).cloned() {
                if let Ok(page) = store.get_page(rec.ledger_space_id, trimmed) {
                    return page.target_id;
                }
            }
        }
        let spaces: Vec<BrowserTaskSpaceRecord> =
            self.task_spaces.read().values().cloned().collect();
        for rec in spaces {
            if let Ok(page) = store.get_page(rec.ledger_space_id, trimmed) {
                return page.target_id;
            }
        }
        trimmed.to_string()
    }

    /// Returns the ledger label (e.g. `p1`) and owning `space_id` for `tab_id`, if tracked in any TaskSpace.
    pub fn find_tab_ledger_membership(&self, tab_id: &str) -> Option<(String, String, PageOrigin)> {
        let store = self.page_ledger_store();
        let spaces: Vec<BrowserTaskSpaceRecord> =
            self.task_spaces.read().values().cloned().collect();
        for rec in spaces {
            if let Ok(ledger) = store.read(rec.ledger_space_id) {
                for (label, entry) in ledger.pages {
                    if entry.target_id == tab_id {
                        return Some((rec.space_id, label, entry.opened_by));
                    }
                }
            }
        }
        None
    }

    pub fn create_task_space(
        &self,
        requested_space_id: Option<&str>,
        name: &str,
        initial_tab_id: Option<&str>,
        owner_chat_id: Option<i64>,
    ) -> Result<BrowserTaskSpaceRecord, BotBrowserError> {
        let ledger_id = self.next_ledger_space_id.fetch_add(1, Ordering::SeqCst);
        let space_id = requested_space_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("space_{ledger_id}"));
        if let Some(existing) = self.task_spaces.read().get(&space_id).cloned() {
            return Ok(existing);
        }
        let clean_name = if name.trim().is_empty() {
            format!("TaskSpace {ledger_id}")
        } else {
            name.trim().to_string()
        };
        let store = self.page_ledger_store();
        let mut tab_ids = Vec::new();
        let active_session_id = if let Some(tid) = initial_tab_id.map(str::trim).filter(|s| !s.is_empty()) {
            let origin = self.tab_origin(tid);
            if origin == PageOrigin::Agent {
                let _ = store.initialize_created_space(ledger_id, tid)?;
            } else {
                let _ = store.add_page(ledger_id, tid, None, PageOrigin::Unknown)?;
            }
            tab_ids.push(tid.to_string());
            Some(tid.to_string())
        } else {
            None
        };
        let rec = BrowserTaskSpaceRecord {
            space_id: space_id.clone(),
            ledger_space_id: ledger_id,
            name: clean_name,
            status: "running".to_string(),
            active_session_id,
            action_label: Some("TaskSpace active".to_string()),
            owner_chat_id: owner_chat_id.filter(|&cid| cid > 0),
            profile_id: None,
        };
        self.task_spaces.write().insert(space_id, rec.clone());
        self.emit_task_space_updated(&rec, tab_ids);
        Ok(rec)
    }

    pub fn set_task_space_profile(
        &self,
        space_id: &str,
        profile_id: Option<&str>,
    ) -> Option<BrowserTaskSpaceRecord> {
        let clean = profile_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut map = self.task_spaces.write();
        let entry = map.get_mut(space_id.trim())?;
        entry.profile_id = clean;
        Some(entry.clone())
    }

    pub fn task_space_profile_id(&self, space_id: &str) -> Option<String> {
        self.task_spaces
            .read()
            .get(space_id.trim())
            .and_then(|r| r.profile_id.clone())
    }

    pub fn get_task_space(&self, space_id: &str) -> Option<BrowserTaskSpaceRecord> {
        self.task_spaces.read().get(space_id.trim()).cloned()
    }

    pub fn add_tab_to_space(
        &self,
        space_id: &str,
        tab_id: &str,
        opened_by: PageOrigin,
    ) -> Result<ManagedPage, BotBrowserError> {
        let rec = self.get_task_space(space_id).ok_or_else(|| {
            BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
        })?;
        let store = self.page_ledger_store();
        let ledger = store.read(rec.ledger_space_id)?;
        if let Some((lbl, entry)) = ledger.pages.iter().find(|(_, e)| e.target_id == tab_id) {
            return Ok(ManagedPage {
                label: lbl.clone(),
                target_id: entry.target_id.clone(),
                opened_by: entry.opened_by,
                refs: entry.refs.clone(),
            });
        }
        let page = store.add_page(rec.ledger_space_id, tab_id, None, opened_by)?;
        let updated_ledger = store.read(rec.ledger_space_id).unwrap_or_else(|_| {
            PageLedger::empty(rec.ledger_space_id, store.browser_instance_id().map(ToString::to_string))
        });
        let tab_ids: Vec<String> = updated_ledger
            .pages
            .values()
            .map(|p| p.target_id.clone())
            .collect();
        let updated_rec = {
            let mut spaces = self.task_spaces.write();
            if let Some(entry) = spaces.get_mut(&rec.space_id) {
                if entry.active_session_id.is_none() {
                    entry.active_session_id = Some(tab_id.to_string());
                }
                entry.clone()
            } else {
                rec
            }
        };
        self.emit_task_space_updated(&updated_rec, tab_ids);
        Ok(page)
    }

    pub fn release_tab_from_space(
        &self,
        space_id: Option<&str>,
        tab_or_label: &str,
    ) -> Result<(String, ManagedPage), BotBrowserError> {
        let store = self.page_ledger_store();
        let candidates: Vec<BrowserTaskSpaceRecord> = if let Some(sid) = space_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.get_task_space(sid).into_iter().collect()
        } else {
            self.task_spaces.read().values().cloned().collect()
        };
        for rec in candidates {
            let ledger = store.read(rec.ledger_space_id)?;
            let matched_label = if ledger.pages.contains_key(tab_or_label) {
                Some(tab_or_label.to_string())
            } else {
                ledger
                    .pages
                    .iter()
                    .find(|(_, e)| e.target_id == tab_or_label)
                    .map(|(lbl, _)| lbl.clone())
            };
            if let Some(label) = matched_label {
                let released = store.release_page(rec.ledger_space_id, &label)?;
                let after = store.read(rec.ledger_space_id)?;
                let tab_ids: Vec<String> = after.pages.values().map(|p| p.target_id.clone()).collect();
                let updated_rec = {
                    let mut spaces = self.task_spaces.write();
                    if let Some(entry) = spaces.get_mut(&rec.space_id) {
                        if entry.active_session_id.as_deref() == Some(released.target_id.as_str()) {
                            entry.active_session_id = tab_ids.first().cloned();
                        }
                        entry.clone()
                    } else {
                        rec.clone()
                    }
                };
                self.emit_task_space_updated(&updated_rec, tab_ids);
                return Ok((rec.space_id, released));
            }
        }
        Err(BotBrowserError::Storage(format!(
            "Tab or label '{tab_or_label}' is not currently managed by any TaskSpace"
        )))
    }

    pub fn record_tab_closed_in_ledgers(&self, tab_id: &str) {
        let store = self.page_ledger_store();
        let spaces: Vec<BrowserTaskSpaceRecord> =
            self.task_spaces.read().values().cloned().collect();
        for rec in spaces {
            if let Ok(ledger) = store.read(rec.ledger_space_id) {
                let labels: Vec<String> = ledger
                    .pages
                    .iter()
                    .filter(|(_, e)| e.target_id == tab_id)
                    .map(|(lbl, _)| lbl.clone())
                    .collect();
                for lbl in labels {
                    let _ = store.close_page(rec.ledger_space_id, &lbl);
                }
                if let Ok(after) = store.read(rec.ledger_space_id) {
                    let tab_ids: Vec<String> =
                        after.pages.values().map(|p| p.target_id.clone()).collect();
                    let updated_rec = {
                        let mut map = self.task_spaces.write();
                        if let Some(entry) = map.get_mut(&rec.space_id) {
                            if entry.active_session_id.as_deref() == Some(tab_id) {
                                entry.active_session_id = tab_ids.first().cloned();
                            }
                            Some(entry.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(r) = updated_rec {
                        self.emit_task_space_updated(&r, tab_ids);
                    }
                }
            }
        }
    }

    pub fn list_task_spaces(&self, owner_chat_id: Option<i64>) -> Vec<BrowserTaskSpaceSummary> {
        let store = self.page_ledger_store();
        let caller = owner_chat_id.filter(|&cid| cid > 0);
        let records: Vec<BrowserTaskSpaceRecord> = self
            .task_spaces
            .read()
            .values()
            .filter(|rec| match (rec.owner_chat_id, caller) {
                (Some(owner), Some(c)) => owner == c,
                _ => true,
            })
            .cloned()
            .collect();
        records
            .into_iter()
            .map(|rec| {
                let ledger = store.read(rec.ledger_space_id).unwrap_or_else(|_| {
                    PageLedger::empty(
                        rec.ledger_space_id,
                        store.browser_instance_id().map(ToString::to_string),
                    )
                });
                let tabs = ledger
                    .pages
                    .into_iter()
                    .map(|(label, entry)| ManagedPage {
                        label,
                        target_id: entry.target_id,
                        opened_by: entry.opened_by,
                        refs: entry.refs,
                    })
                    .collect();
                BrowserTaskSpaceSummary {
                    space_id: rec.space_id,
                    ledger_space_id: rec.ledger_space_id,
                    name: rec.name,
                    status: rec.status,
                    active_session_id: rec.active_session_id,
                    action_label: rec.action_label,
                    profile_id: rec.profile_id,
                    user_control_pending: ledger.user_control_pending,
                    tabs,
                    unmanaged_targets: ledger.unmanaged_targets,
                    retained_targets: ledger.retained_targets,
                }
            })
            .collect()
    }

    pub fn tab_ids_for_task_space(&self, space_id: &str) -> Vec<String> {
        let Some(rec) = self.get_task_space(space_id) else {
            return Vec::new();
        };
        let store = self.page_ledger_store();
        let mut ids: Vec<String> = store
            .read(rec.ledger_space_id)
            .map(|ledger| {
                ledger
                    .pages
                    .values()
                    .map(|p| p.target_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(active) = rec.active_session_id {
            if !ids.iter().any(|x| x == &active) {
                ids.push(active);
            }
        }
        ids
    }

    pub fn hand_off_task_space(
        &self,
        space_id: &str,
        reason: Option<&str>,
    ) -> Result<BrowserTaskSpaceRecord, BotBrowserError> {
        let rec = self.get_task_space(space_id).ok_or_else(|| {
            BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
        })?;
        let store = self.page_ledger_store();
        store.begin_user_control(rec.ledger_space_id)?;
        let ledger = store.read(rec.ledger_space_id)?;
        let tab_ids: Vec<String> = ledger.pages.values().map(|p| p.target_id.clone()).collect();
        for tid in &tab_ids {
            if let Some(sess) = self.get_session(tid) {
                sess.user_take_over();
            }
        }
        let is_manual_takeover = reason
            .map(str::trim)
            .is_some_and(|r| r.eq_ignore_ascii_case("user_takeover") || r.eq_ignore_ascii_case("user_control"));
        let label = if is_manual_takeover {
            Some("User took over control".to_string())
        } else {
            reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some("Waiting for user takeover".to_string()))
        };
        let next_status = if is_manual_takeover {
            "user_control"
        } else {
            "needs_takeover"
        };
        let updated = {
            let mut map = self.task_spaces.write();
            let entry = map.get_mut(&rec.space_id).ok_or_else(|| {
                BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
            })?;
            entry.status = next_status.to_string();
            entry.action_label = label;
            entry.clone()
        };
        self.emit_task_space_updated(&updated, tab_ids);
        Ok(updated)
    }

    pub fn take_over_task_space(
        &self,
        space_id: &str,
    ) -> Result<BrowserTaskSpaceRecord, BotBrowserError> {
        let rec = self.get_task_space(space_id).ok_or_else(|| {
            BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
        })?;
        let store = self.page_ledger_store();
        store.cancel_user_control(rec.ledger_space_id)?;
        let ledger = store.read(rec.ledger_space_id)?;
        let tab_ids: Vec<String> = ledger.pages.values().map(|p| p.target_id.clone()).collect();
        for tid in &tab_ids {
            if let Some(sess) = self.get_session(tid) {
                sess.user_resume_ai();
            }
        }
        let updated = {
            let mut map = self.task_spaces.write();
            let entry = map.get_mut(&rec.space_id).ok_or_else(|| {
                BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
            })?;
            entry.status = "running".to_string();
            entry.action_label = Some("Agent resumed control".to_string());
            entry.clone()
        };
        self.emit_task_space_updated(&updated, tab_ids);
        Ok(updated)
    }

    /// Computes and persists the safe finish plan for a TaskSpace while guaranteeing that
    /// user-opened (`PageOrigin::Unknown`) and Chrome extension tabs are NEVER placed in
    /// `plan.close_targets`.
    pub fn plan_and_persist_task_space_finish(
        &self,
        space_id: &str,
        keep_policy: &str,
        explicit_keep_ids: &[String],
    ) -> Result<TaskSpaceFinishSummary, BotBrowserError> {
        let rec = self.get_task_space(space_id).ok_or_else(|| {
            BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
        })?;
        let store = self.page_ledger_store();
        let ledger = store.read(rec.ledger_space_id)?;
        let norm_keep = keep_policy.trim().to_ascii_lowercase();
        let keep_all_agent = matches!(norm_keep.as_str(), "all" | "true" | "keep");
        let keep_results = matches!(norm_keep.as_str(), "results" | "active");

        let mut plan = ledger.plan_finish(keep_all_agent);
        let mut keep_set: HashSet<String> = explicit_keep_ids
            .iter()
            .map(|id| self.resolve_tab_or_label(Some(space_id), id))
            .filter(|s| !s.is_empty())
            .collect();
        if keep_results {
            if let Some(ref active) = rec.active_session_id {
                keep_set.insert(active.clone());
            } else if let Some(last) = ledger.pages.values().last() {
                keep_set.insert(last.target_id.clone());
            }
        }

        // Defense-in-depth: move any protected user tab or explicitly kept tab out of close_targets.
        let mut final_close = Vec::new();
        for tid in plan.close_targets.drain(..) {
            if self.is_tab_protected_from_close(&tid) {
                if !plan.preserved_user_targets.contains(&tid) {
                    plan.preserved_user_targets.push(tid);
                }
            } else if keep_set.contains(&tid) {
                if !plan.retain_targets.contains(&tid) {
                    plan.retain_targets.push(tid);
                }
            } else {
                final_close.push(tid);
            }
        }
        plan.close_targets = final_close;

        if !plan.retain_targets.is_empty() {
            store.retain_for_user(rec.ledger_space_id, &plan.retain_targets)?;
        } else if plan.preserved_user_targets.is_empty() {
            store.discard(rec.ledger_space_id)?;
        } else {
            for entry_label in ledger.pages.keys() {
                if let Some(entry) = ledger.pages.get(entry_label) {
                    if plan.close_targets.contains(&entry.target_id) {
                        let _ = store.close_page(rec.ledger_space_id, entry_label);
                    } else {
                        let _ = store.release_page(rec.ledger_space_id, entry_label);
                    }
                }
            }
        }

        let remaining_tabs: Vec<String> = plan
            .retain_targets
            .iter()
            .chain(plan.preserved_user_targets.iter())
            .cloned()
            .collect();
        let updated = {
            let mut map = self.task_spaces.write();
            let entry = map.get_mut(&rec.space_id).ok_or_else(|| {
                BotBrowserError::Storage(format!("TaskSpace '{space_id}' not found"))
            })?;
            entry.status = "finished".to_string();
            entry.action_label = Some(format!(
                "Finished ({} closed, {} kept)",
                plan.close_targets.len(),
                remaining_tabs.len()
            ));
            entry.active_session_id = remaining_tabs.first().cloned();
            entry.clone()
        };
        self.emit_task_space_updated(&updated, remaining_tabs);

        Ok(TaskSpaceFinishSummary {
            space_id: rec.space_id,
            name: rec.name,
            keep_policy: if norm_keep.is_empty() {
                "none".to_string()
            } else {
                norm_keep
            },
            plan,
        })
    }

    pub fn set_native_backend_factory(&self, factory: Option<NativeBrowserBackendFactory>) {
        *self.native_backend_factory.write() = factory;
    }

    pub fn has_native_backend_factory(&self) -> bool {
        self.native_backend_factory.read().is_some()
    }

    pub fn set_extension_hub(&self, hub: Arc<ExtensionHub>) {
        *self.extension_hub.write() = Some(hub);
    }

    pub fn clear_extension_hub(&self) {
        *self.extension_hub.write() = None;
    }

    pub fn extension_hub(&self) -> Option<Arc<ExtensionHub>> {
        self.extension_hub.read().clone()
    }

    pub fn set_default_extension_member_id(&self, member_id: Option<String>) {
        *self.default_extension_member_id.write() = member_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub fn default_extension_member_id(&self) -> Option<String> {
        self.default_extension_member_id.read().clone()
    }

    pub fn origin_policy(&self) -> OriginPolicyConfig {
        self.origin_policy.read().clone()
    }

    pub fn is_origin_policy_explicit(&self) -> bool {
        self.origin_policy_explicitly_set.load(Ordering::SeqCst)
    }

    pub fn set_origin_policy(&self, policy: OriginPolicyConfig) {
        *self.origin_policy.write() = policy.clone();
        self.origin_policy_explicitly_set
            .store(true, Ordering::SeqCst);
        if let Some(orch) = self.orchestrator() {
            orch.set_origin_policy(Some(policy.clone()));
        }
        let existing: Vec<Arc<BrowserAutomationSession>> =
            self.sessions.read().values().cloned().collect();
        for sess in existing {
            sess.backend().sync_origin_policy(Some(policy.clone()));
        }
    }

    pub fn allow_origin_permanently(&self, raw_rule: &str) {
        let rule = normalize_origin_rule(raw_rule).unwrap_or_else(|_| raw_rule.trim().to_string());
        if rule.is_empty() {
            return;
        }
        let updated = {
            let mut guard = self.origin_policy.write();
            if !guard
                .allowlist
                .iter()
                .any(|r| r.eq_ignore_ascii_case(&rule))
            {
                guard.allowlist.push(rule);
            }
            guard.clone()
        };
        if let Some(orch) = self.orchestrator() {
            orch.set_origin_policy(Some(updated.clone()));
        }
        if self.is_origin_policy_explicit() {
            let existing: Vec<Arc<BrowserAutomationSession>> =
                self.sessions.read().values().cloned().collect();
            for sess in existing {
                sess.backend().sync_origin_policy(Some(updated.clone()));
            }
        }
    }

    pub fn origin_approval_gate(&self) -> Arc<OriginApprovalGate> {
        Arc::clone(&self.origin_approval_gate)
    }

    pub fn has_pending_origin_approval(&self, browser_session_id: &str) -> bool {
        self.origin_approval_gate
            .has_pending_for_browser_session(browser_session_id)
    }

    pub fn register_origin_allow_always_callback(&self, cb: OriginAllowAlwaysCallback) {
        self.origin_approval_gate.register_allow_always_callback(cb);
    }

    pub fn list_pending_origin_approvals(&self) -> Vec<PendingOriginApproval> {
        self.origin_approval_gate.list_pending()
    }

    pub fn resolve_origin_approval(
        &self,
        approval_id: &str,
        decision: OriginApprovalDecision,
    ) -> Result<PendingOriginApproval, String> {
        self.origin_approval_gate
            .resolve_with_allow_always_hook(approval_id, decision, |rule| {
                self.allow_origin_permanently(rule);
            })
    }

    pub fn safety_policy(&self) -> BrowserPolicy {
        self.safety_policy.read().clone()
    }

    pub fn set_safety_policy(&self, policy: BrowserPolicy) {
        *self.safety_policy.write() = policy.clone();
        let existing: Vec<Arc<BrowserAutomationSession>> =
            self.sessions.read().values().cloned().collect();
        for sess in existing {
            sess.set_safety_policy(policy.clone());
        }
    }

    pub fn default_config(&self) -> BrowserSessionConfig {
        self.default_config.read().clone()
    }

    pub fn set_orchestrator(&self, orchestrator: Arc<BotBrowserOrchestrator>) {
        if self.origin_policy_explicitly_set.load(Ordering::SeqCst) {
            orchestrator.set_origin_policy(Some(self.origin_policy()));
        } else if let Some(orch_policy) = orchestrator.origin_policy() {
            *self.origin_policy.write() = orch_policy;
        }
        *self.orchestrator.write() = Some(orchestrator);
        let existing: Vec<Arc<BrowserAutomationSession>> =
            self.sessions.read().values().cloned().collect();
        for sess in existing {
            sess.sync_takeover_pin(&sess.control_mode());
        }
    }

    pub fn orchestrator(&self) -> Option<Arc<BotBrowserOrchestrator>> {
        self.orchestrator.read().clone()
    }

    pub fn set_active_session_id(&self, session_id: Option<String>) {
        *self.active_session_id.write() = session_id;
    }

    pub fn active_session_id(&self) -> Option<String> {
        self.active_session_id.read().clone()
    }

    /// Records the owning chat and bot-visibility flag for a built-in browser tab.
    pub fn set_tab_visibility(
        &self,
        session_id: impl Into<String>,
        owner_chat_id: Option<i64>,
        bot_visible: bool,
    ) {
        let sid = session_id.into();
        if sid.trim().is_empty() {
            return;
        }
        self.tab_visibility.write().insert(
            sid,
            BrowserTabVisibilityScope {
                owner_chat_id: owner_chat_id.filter(|&cid| cid > 0),
                bot_visible,
            },
        );
    }

    /// Returns the explicit visibility scope for `session_id`, if recorded.
    pub fn tab_visibility(&self, session_id: &str) -> Option<BrowserTabVisibilityScope> {
        self.tab_visibility.read().get(session_id).cloned()
    }

    /// Returns the owning `chat_id` recorded for `session_id`, falling back to any embedded
    /// `local_chat_<id>_bot_*` / `local_group_<id>_bot_*` prefix.
    pub fn tab_owner_chat_id(&self, session_id: &str) -> Option<i64> {
        self.tab_visibility
            .read()
            .get(session_id)
            .and_then(|s| s.owner_chat_id)
            .or_else(|| extract_embedded_chat_id(session_id))
    }

    /// Records (or clears, when `None`) the Side Chat `thread_id` that currently owns or
    /// initiated automation on `session_id` so takeover cards and domain prompts route back
    /// to the exact Side Chat instead of being hidden in Main Chat.
    pub fn set_tab_owner_thread(&self, session_id: impl Into<String>, thread_id: Option<&str>) {
        let sid = session_id.into();
        if sid.trim().is_empty() {
            return;
        }
        match thread_id.map(str::trim).filter(|t| !t.is_empty()) {
            Some(tid) => {
                self.tab_owner_threads.write().insert(sid, tid.to_string());
            }
            None => {
                self.tab_owner_threads.write().remove(&sid);
            }
        }
    }

    /// Returns the owning Side Chat `thread_id` recorded for `session_id`, falling back to any
    /// embedded `*_thread_<tid>` suffix in `session_id`.
    pub fn tab_owner_thread_id(&self, session_id: &str) -> Option<String> {
        self.tab_owner_threads
            .read()
            .get(session_id)
            .cloned()
            .or_else(|| extract_embedded_thread_id(session_id))
    }

    /// Removes any recorded visibility scope for `session_id`.
    pub fn clear_tab_visibility(&self, session_id: &str) {
        self.tab_visibility.write().remove(session_id);
        self.tab_owner_threads.write().remove(session_id);
    }

    /// Returns whether a bot executing in `caller_chat_id` is authorized to see or operate on
    /// built-in browser tab `session_id`.
    ///
    /// Security invariants:
    /// - Tabs explicitly marked `bot_visible = false` (user-opened right-sidebar tabs not dragged
    ///   into a bot) are strictly hidden from EVERY bot (`false`).
    /// - Tabs owned by another chat (`owner_chat_id != caller_chat_id`) are strictly denied.
    /// - Legacy unscoped tabs without a recorded scope remain accessible unless their session ID
    ///   explicitly embeds a different chat ID.
    pub fn can_chat_access_tab(&self, session_id: &str, caller_chat_id: Option<i64>) -> bool {
        let caller = caller_chat_id.filter(|&cid| cid > 0);
        if let Some(scope) = self.tab_visibility.read().get(session_id).cloned() {
            if !scope.bot_visible {
                return false;
            }
            return match (scope.owner_chat_id, caller) {
                (Some(owner), Some(c)) => owner == c,
                (Some(_), None) => true,
                (None, _) => true,
            };
        }
        if let (Some(embedded), Some(c)) = (extract_embedded_chat_id(session_id), caller) {
            return embedded == c;
        }
        true
    }

    /// Returns `active_session_id` ONLY when `caller_chat_id` is authorized to access it.
    pub fn active_session_id_for_chat(&self, caller_chat_id: Option<i64>) -> Option<String> {
        if let Some(active_id) = self.active_session_id() {
            if self.can_chat_access_tab(&active_id, caller_chat_id) {
                return Some(active_id);
            }
        }
        let mut accessible: Vec<String> = self
            .sessions
            .read()
            .keys()
            .filter(|sid| !sid.starts_with("chrome:") && self.can_chat_access_tab(sid, caller_chat_id))
            .cloned()
            .collect();
        accessible.sort();
        accessible.into_iter().next()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BrowserAutomationEvent> {
        self.event_tx.subscribe()
    }

    pub fn subscribe_mpsc(
        &self,
        capacity: usize,
    ) -> (
        mpsc::Receiver<BrowserAutomationEvent>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel(capacity.max(16));
        let handle = forward_events_to_mpsc(self.subscribe(), tx);
        (rx, handle)
    }

    pub fn list_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.sessions.read().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Lists built-in CEF/registered tabs visible to `caller_chat_id` merged with eligible shared
    /// personal Chrome tabs (`chrome:<member_hash8>:<device_hash6>:<tab_id>`), strictly enforcing
    /// BOTH per-bot tab isolation (`can_chat_access_tab`) AND `only_requester` isolation.
    pub fn list_merged_tabs_for_chat(
        &self,
        requesters: &[String],
        caller_chat_id: Option<i64>,
    ) -> Vec<MergedBrowserTabEntry> {
        let active_id = self.active_session_id_for_chat(caller_chat_id);
        let mut out: Vec<MergedBrowserTabEntry> = {
            let guard = self.sessions.read();
            let mut builtin: Vec<MergedBrowserTabEntry> = guard
                .iter()
                .filter(|(sid, sess)| {
                    !sid.starts_with("chrome:")
                        && !sess.is_chrome_extension_tab()
                        && self.can_chat_access_tab(sid, caller_chat_id)
                })
                .map(|(sid, sess)| MergedBrowserTabEntry {
                    tab_id: sid.clone(),
                    backend_kind: sess.backend().backend_kind(),
                    url: None,
                    title: None,
                    active: active_id.as_deref() == Some(sid.as_str()),
                    is_chrome_extension: false,
                    device_id: None,
                    profile_id: self.effective_tab_profile_id(sid, None),
                })
                .collect();
            builtin.sort_by(|a, b| a.tab_id.cmp(&b.tab_id));
            builtin
        };

        if let (Some(member_id), Some(hub)) = (only_requester(requesters), self.extension_hub()) {
            for ext_tab in hub.list_shared_tabs_for_member(member_id) {
                out.push(MergedBrowserTabEntry {
                    tab_id: ext_tab.namespaced_tab_id,
                    backend_kind: BrowserBackendKind::ChromeExtension,
                    url: Some(ext_tab.tab.url),
                    title: Some(ext_tab.tab.title),
                    active: ext_tab.tab.active,
                    is_chrome_extension: true,
                    device_id: Some(ext_tab.device_id),
                    profile_id: None,
                });
            }
        }
        out
    }

    /// Lists built-in CEF/registered tabs merged with eligible shared personal Chrome tabs
    /// (`chrome:<member_hash8>:<device_hash6>:<tab_id>`), strictly enforcing `only_requester`.
    ///
    /// Security invariant:
    /// - When `requesters` has >1 distinct user (multi-requester group chat) or is empty,
    ///   `only_requester` returns `None` and ZERO Chrome extension tabs are included.
    /// - Cached `chrome:` sessions in `self.sessions` are NEVER leaked outside `only_requester`.
    pub fn list_merged_tabs_for_requesters(
        &self,
        requesters: &[String],
    ) -> Vec<MergedBrowserTabEntry> {
        self.list_merged_tabs_for_chat(requesters, None)
    }

    /// Lists merged built-in and requester-eligible Chrome tab IDs.
    pub fn list_session_ids_for_requesters(&self, requesters: &[String]) -> Vec<String> {
        let mut ids: Vec<String> = self
            .list_merged_tabs_for_requesters(requesters)
            .into_iter()
            .map(|entry| entry.tab_id)
            .collect();
        ids.sort();
        ids
    }

    /// Resolves and binds a `chrome:<member_hash8>:<device_hash6>:<tab_id>` session routed
    /// through [`ExtensionBridgeBackend`], enforcing `only_requester` isolation, origin policy,
    /// and attaching an optional [`HostFactsCollector`] for authoritative `BrowserHostFacts`.
    pub fn resolve_chrome_extension_session(
        &self,
        requesters: &[String],
        namespaced_tab_id: &str,
        host_facts: Option<Arc<HostFactsCollector>>,
    ) -> Result<Arc<BrowserAutomationSession>, BotBrowserError> {
        let clean_tab = namespaced_tab_id.trim();
        if !is_chrome_tab_id(clean_tab) {
            return Err(BotBrowserError::InvalidOrigin(format!(
                "Invalid Chrome extension tab identifier '{clean_tab}' (expected chrome:<member_hash8>:<device_hash6>:<tab_id>)"
            )));
        }
        let member_id = only_requester(requesters).ok_or_else(|| {
            BotBrowserError::PermissionDenied(
                "Personal Chrome extension tabs are hidden and inaccessible in multi-requester group chats or unauthenticated contexts."
                    .to_string(),
            )
        })?;
        let hub = self.extension_hub().ok_or_else(|| {
            BotBrowserError::Cdp(
                "Fabushi Chrome extension bridge is not attached to BrowserSessionRegistry."
                    .to_string(),
            )
        })?;
        let mut backend = ExtensionBridgeBackend::from_namespaced_tab(hub, member_id, clean_tab)?;
        if self.is_origin_policy_explicit() {
            backend = backend.with_origin_policy(self.origin_policy());
        }
        if let Some(collector) = host_facts {
            backend = backend.with_host_facts(collector);
        }
        let backend_arc: Arc<dyn BrowserSessionBackend> = Arc::new(backend);
        Ok(self.register_backend(clean_tab.to_string(), backend_arc))
    }

    pub fn get_session(&self, session_id: &str) -> Option<Arc<BrowserAutomationSession>> {
        self.sessions.read().get(session_id).cloned()
    }

    /// Registers an active `Arc<dyn BrowserSessionBackend>` tab under `session_id`.
    /// If `session_id` already exists in the registry, updates its backend in place so
    /// existing subscribers and control-gate watchers remain attached without spawning duplicates.
    pub fn register_backend(
        &self,
        session_id: impl Into<String>,
        backend: Arc<dyn BrowserSessionBackend>,
    ) -> Arc<BrowserAutomationSession> {
        if self.is_origin_policy_explicit() {
            backend.sync_origin_policy(Some(self.origin_policy()));
        }
        let sid = session_id.into();
        let mut guard = self.sessions.write();
        if let Some(existing) = guard.get(&sid) {
            existing.set_registered_backend(backend);
            return Arc::clone(existing);
        }
        let session = BrowserAutomationSession::new_with_registry_tx(
            sid.clone(),
            SessionBackendSource::Registered(backend),
            self.default_config(),
            Some(self.event_tx.clone()),
            Some(Arc::clone(&self.orchestrator)),
            Some(self.safety_policy()),
            Some(Arc::clone(&self.active_human_waits)),
        );
        guard.insert(sid, Arc::clone(&session));
        session
    }

    /// Registers an active backend and sets it as the default active tab fallback.
    pub fn register_active_backend(
        &self,
        session_id: impl Into<String>,
        backend: Arc<dyn BrowserSessionBackend>,
    ) -> Arc<BrowserAutomationSession> {
        let sid = session_id.into();
        let session = self.register_backend(sid.clone(), backend);
        self.set_active_session_id(Some(sid));
        session
    }

    pub fn unregister_backend(&self, session_id: &str) -> Option<Arc<BrowserAutomationSession>> {
        self.origin_approval_gate.cancel_for_session(session_id);
        self.tab_visibility.write().remove(session_id);
        self.tab_owner_threads.write().remove(session_id);
        self.tab_origins.write().remove(session_id);
        self.tab_profiles.write().remove(session_id);
        {
            let mut openers = self.tab_openers.write();
            openers.remove(session_id);
            openers.retain(|_, opener| opener != session_id);
        }
        let removed = self.sessions.write().remove(session_id);
        let mut active = self.active_session_id.write();
        if active.as_deref() == Some(session_id) {
            *active = None;
        }
        removed
    }

    /// Emits a [`BrowserAutomationEvent::TabFocused`] notification so Desktop BrowserWorkspace
    /// and the chat right side-panel immediately switch to display the active tab focused by a Bot.
    pub fn emit_tab_focused(
        &self,
        session_id: impl Into<String>,
        url: Option<String>,
        title: Option<String>,
    ) {
        let sid = session_id.into();
        if sid.trim().is_empty() {
            return;
        }
        let _ = self.event_tx.send(BrowserAutomationEvent::TabFocused {
            session_id: sid,
            url,
            title,
        });
    }

    /// Records that `child_session_id` was spawned as a popup/new tab from `opener_session_id`.
    pub fn record_tab_opener(
        &self,
        child_session_id: impl Into<String>,
        opener_session_id: impl Into<String>,
    ) {
        let child = child_session_id.into();
        let opener = opener_session_id.into();
        if child.trim().is_empty() || opener.trim().is_empty() || child == opener {
            return;
        }
        self.tab_openers.write().insert(child, opener);
    }

    /// Returns the recorded opener session ID for `session_id`, if known.
    pub fn tab_opener(&self, session_id: &str) -> Option<String> {
        self.tab_openers.read().get(session_id).cloned()
    }

    /// Returns all currently registered, chat-accessible descendant/popup session IDs whose
    /// recorded opener chain leads back to `opener_session_id`.
    pub fn child_sessions_for_opener(
        &self,
        opener_session_id: &str,
        caller_chat_id: Option<i64>,
    ) -> Vec<String> {
        let opener_map = self.tab_openers.read().clone();
        let registered: HashSet<String> = self.sessions.read().keys().cloned().collect();
        let mut out = Vec::new();
        for sid in &registered {
            if sid == opener_session_id
                || sid.starts_with("chrome:")
                || !self.can_chat_access_tab(sid, caller_chat_id)
            {
                continue;
            }
            let mut cur = sid.as_str();
            let mut hops = 0usize;
            while let Some(parent) = opener_map.get(cur) {
                hops += 1;
                if hops > 16 {
                    break;
                }
                if parent == opener_session_id {
                    out.push(sid.clone());
                    break;
                }
                cur = parent.as_str();
            }
        }
        out.sort();
        out
    }

    /// Looks up the registered `session_id` currently backing `(host, cef_tab_id)`, if any.
    pub fn find_session_id_by_cef_tab(
        &self,
        host: &Arc<bot_browser::CefEngineHost>,
        cef_tab_id: u64,
    ) -> Option<String> {
        let guard = self.sessions.read();
        for (sid, sess) in guard.iter() {
            if let Some((sess_host, tid)) = sess.backend().cef_surface_target() {
                if tid == cef_tab_id && Arc::ptr_eq(&sess_host, host) {
                    return Some(sid.clone());
                }
            }
        }
        None
    }

    /// Scans every [`bot_browser::CefEngineHost`] referenced by built-in tabs accessible to
    /// `caller_chat_id`, discovers any live child/popup CEF tabs whose `opener_tab_id` traces back
    /// to an accessible tab in this chat, registers missing child tabs into this registry with
    /// inherited visibility (`bot_visible = true`, `owner_chat_id`), `PageOrigin::Agent`,
    /// `SessionSandbox`, session-allowed origins, fingerprint profile, and `TaskSpace` membership,
    /// and returns metadata for all adopted child tabs.
    ///
    /// Security invariant:
    /// - User-opened private tabs (`opener_tab_id == None`, or tabs explicitly marked
    ///   `bot_visible = false`) are NEVER adopted or exposed.
    /// - Tabs owned by another chat are strictly skipped.
    pub fn sync_live_cef_popups_for_chat(
        &self,
        caller_chat_id: Option<i64>,
    ) -> Vec<AdoptedPopupTabInfo> {
        let all_sessions: Vec<(String, Arc<BrowserAutomationSession>)> = self
            .sessions
            .read()
            .iter()
            .filter(|(sid, _)| !sid.starts_with("chrome:"))
            .map(|(sid, s)| (sid.clone(), Arc::clone(s)))
            .collect();

        // Group known CEF tabs by CefEngineHost pointer.
        let mut hosts: Vec<(
            Arc<bot_browser::CefEngineHost>,
            HashMap<u64, String>,                               // all registered cef_tid -> sid
            HashMap<u64, (String, Arc<BrowserAutomationSession>)>, // accessible cef_tid -> (sid, sess)
        )> = Vec::new();

        for (sid, sess) in all_sessions {
            let Some((host, cef_tid)) = sess.backend().cef_surface_target() else {
                continue;
            };
            let entry = if let Some(existing) = hosts.iter_mut().find(|(h, _, _)| Arc::ptr_eq(h, &host)) {
                existing
            } else {
                hosts.push((Arc::clone(&host), HashMap::new(), HashMap::new()));
                hosts.last_mut().expect("just pushed")
            };
            entry.1.insert(cef_tid, sid.clone());
            if self.can_chat_access_tab(&sid, caller_chat_id) {
                entry.2.insert(cef_tid, (sid, sess));
            }
        }

        let mut adopted = Vec::new();
        for (host, mut all_registered, mut accessible) in hosts {
            if accessible.is_empty() {
                continue;
            }
            let live_tabs = host.tabs_snapshot();
            // Fixed-point loop to handle multi-hop popup chains (A -> B -> C).
            loop {
                let mut progress = false;
                for tab in &live_tabs {
                    let Some(opener_cef_tid) = tab.opener_tab_id else {
                        continue;
                    };
                    let Some((opener_sid, opener_sess)) = accessible.get(&opener_cef_tid).cloned()
                    else {
                        continue;
                    };

                    if let Some(existing_sid) = all_registered.get(&tab.id).cloned() {
                        // Already registered: never override explicit user privacy (`bot_visible=false`).
                        if self.can_chat_access_tab(&existing_sid, caller_chat_id) {
                            self.record_tab_opener(existing_sid.clone(), opener_sid.clone());
                            if !accessible.contains_key(&tab.id) {
                                if let Some(sess) = self.get_session(&existing_sid) {
                                    accessible.insert(tab.id, (existing_sid.clone(), sess));
                                    progress = true;
                                }
                            }
                            if !adopted.iter().any(|a: &AdoptedPopupTabInfo| a.session_id == existing_sid) {
                                adopted.push(AdoptedPopupTabInfo {
                                    session_id: existing_sid,
                                    opener_session_id: opener_sid,
                                    cef_tab_id: Some(tab.id),
                                    url: tab.url.clone(),
                                    title: tab.title.clone(),
                                    newly_registered: false,
                                });
                            }
                        }
                        continue;
                    }

                    // Unregistered live child tab spawned by an accessible bot tab: adopt it now!
                    let child_sid = format!("atab_pop_{}", tab.id);
                    let child_backend = bot_browser::CefEngineBackend::new(Arc::clone(&host), tab.id);
                    if child_backend.bound_sandbox().is_none() {
                        if let Some(sb) = opener_sess.backend().bound_sandbox() {
                            child_backend.set_sandbox(Some(sb));
                        }
                    }
                    let child_backend_arc: Arc<dyn BrowserSessionBackend> = Arc::new(child_backend);
                    let child_sess = self.register_backend(child_sid.clone(), child_backend_arc);
                    for allowed_orig in opener_sess.session_allowed_origins() {
                        child_sess.allow_session_origin(&allowed_orig);
                    }
                    let owner_chat = self
                        .tab_visibility(&opener_sid)
                        .and_then(|s| s.owner_chat_id)
                        .or_else(|| caller_chat_id.filter(|&c| c > 0));
                    self.set_tab_visibility(child_sid.clone(), owner_chat, true);
                    if let Some(owner_thread) = self.tab_owner_thread_id(&opener_sid) {
                        self.set_tab_owner_thread(child_sid.clone(), Some(&owner_thread));
                    }
                    self.mark_tab_origin(child_sid.clone(), PageOrigin::Agent);
                    if let Some(pid) = self
                        .tab_profile_id(&opener_sid)
                        .or_else(|| tab.profile_id.clone())
                    {
                        self.set_tab_profile(child_sid.clone(), pid);
                    }
                    if let Some((space_id, _, _)) = self.find_tab_ledger_membership(&opener_sid) {
                        let _ = self.add_tab_to_space(&space_id, &child_sid, PageOrigin::Agent);
                    }
                    self.record_tab_opener(child_sid.clone(), opener_sid.clone());

                    all_registered.insert(tab.id, child_sid.clone());
                    accessible.insert(tab.id, (child_sid.clone(), child_sess));
                    adopted.push(AdoptedPopupTabInfo {
                        session_id: child_sid,
                        opener_session_id: opener_sid,
                        cef_tab_id: Some(tab.id),
                        url: tab.url.clone(),
                        title: tab.title.clone(),
                        newly_registered: true,
                    });
                    progress = true;
                }
                if !progress {
                    break;
                }
            }
        }
        adopted
    }

    /// Resolves an existing session (by explicit `session_id`, active tab for this chat when
    /// `explicit_session_id` was omitted, or `ctx_session_id`) or lazily creates one via
    /// `ExtensionHub` (for `chrome:` tabs), `BotBrowserOrchestrator::ensure_session_backend`,
    /// or `cdp_url` without duplicating tabs.
    pub async fn resolve_session(
        &self,
        explicit_session_id: Option<&str>,
        ctx_session_id: &str,
        orchestrator_override: Option<&Arc<BotBrowserOrchestrator>>,
        cdp_url: Option<&str>,
        origin_hint: Option<&NormalizedOrigin>,
    ) -> Result<Arc<BrowserAutomationSession>, BotBrowserError> {
        self.resolve_session_for_chat(
            explicit_session_id,
            ctx_session_id,
            None,
            orchestrator_override,
            cdp_url,
            origin_hint,
        )
        .await
    }

    /// Chat-isolated variant of [`Self::resolve_session`]:
    /// - Rejects any explicit `target_id` that is hidden (`bot_visible == false`) or owned by
    ///   another chat (`owner_chat_id != caller_chat_id`).
    /// - When `explicit_session_id` is omitted, checks the chat's explicitly active tab
    ///   (`active_session_id`) FIRST before falling back to `ctx_session_id`, so switching or
    ///   creating tabs (e.g. WeChat MP + Gemini) routes subsequent actions to the active tab
    ///   instead of silently snapping back to the original tab, while never leaking another
    ///   chat's tab or an unshared user right-sidebar tab.
    /// - Tags newly created bot automation tabs with `(caller_chat_id, bot_visible = true)`.
    /// - Enforces strict Fingerprint Profile isolation: tabs bound to a fingerprint profile NEVER
    ///   route through the macOS `WKWebView` `native_backend_factory` (which uses a WebKit engine
    ///   without Chromium fingerprint spoofing or authenticated proxy bridges) and ALWAYS route
    ///   fail-closed through `BotBrowserOrchestrator` (`CefEngineHostPool` or isolated Chromium CDP).
    pub async fn resolve_session_for_chat(
        &self,
        explicit_session_id: Option<&str>,
        ctx_session_id: &str,
        caller_chat_id: Option<i64>,
        orchestrator_override: Option<&Arc<BotBrowserOrchestrator>>,
        cdp_url: Option<&str>,
        origin_hint: Option<&NormalizedOrigin>,
    ) -> Result<Arc<BrowserAutomationSession>, BotBrowserError> {
        let cleaned_explicit = explicit_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_id = cleaned_explicit.unwrap_or(ctx_session_id);
        let bound_profile = self.effective_tab_profile_id(target_id, orchestrator_override);

        if target_id.starts_with("chrome:") {
            if let Some(ref pid) = bound_profile {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "Fingerprint profile '{pid}' cannot be bound to personal Chrome extension tab '{target_id}'."
                )));
            }
            if let Some(existing) = self.get_session(target_id) {
                return Ok(existing);
            }
            if let Some(member_id) = self.default_extension_member_id() {
                return self.resolve_chrome_extension_session(&[member_id], target_id, None);
            }
            return Err(BotBrowserError::PermissionDenied(format!(
                "Chrome extension tab '{target_id}' requires an authorized single-requester ExtensionHub session."
            )));
        }

        if cleaned_explicit.is_some() && !self.can_chat_access_tab(target_id, caller_chat_id) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "Browser tab '{target_id}' is isolated from this bot. Drag the tab into this bot first to grant access."
            )));
        }

        // When the caller omitted `session_id`, prefer the chat's explicitly active tab FIRST
        // (updated by `browser_tabs(action="switch"|"create")` or user tab focus) before falling
        // back to `ctx_session_id`.
        if cleaned_explicit.is_none() {
            if let Some(active_id) = self
                .active_session_id()
                .filter(|id| self.can_chat_access_tab(id, caller_chat_id))
            {
                let profile_compatible = bound_profile.is_none()
                    || self.effective_tab_profile_id(&active_id, orchestrator_override)
                        == bound_profile;
                if profile_compatible {
                    if let Some(active_sess) = self.get_session(&active_id) {
                        if bound_profile.is_none()
                            || active_sess.backend().backend_kind() != BrowserBackendKind::WkWebView
                        {
                            return Ok(active_sess);
                        }
                    }
                }
            }
        }

        if let Some(existing) = self.get_session(target_id) {
            if !self.can_chat_access_tab(target_id, caller_chat_id) {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "Browser tab '{target_id}' is isolated from this bot. Drag the tab into this bot first to grant access."
                )));
            }
            if let Some(ref pid) = bound_profile {
                if existing.backend().backend_kind() == BrowserBackendKind::WkWebView {
                    return Err(BotBrowserError::Unavailable(format!(
                        "Fingerprint profile '{pid}' cannot run on WKWebView tab '{target_id}'; refusing non-isolated WebKit session reuse."
                    )));
                }
            }
            return Ok(existing);
        }

        // Fallback when neither an explicit active tab nor `ctx_session_id` exists yet: check
        // any accessible tab for this chat, strictly enforcing profile compatibility.
        if cleaned_explicit.is_none() {
            if let Some(active_id) = self.active_session_id_for_chat(caller_chat_id) {
                let profile_compatible = bound_profile.is_none()
                    || self.effective_tab_profile_id(&active_id, orchestrator_override)
                        == bound_profile;
                if profile_compatible {
                    if let Some(active_sess) = self.get_session(&active_id) {
                        if bound_profile.is_none()
                            || active_sess.backend().backend_kind() != BrowserBackendKind::WkWebView
                        {
                            return Ok(active_sess);
                        }
                    }
                }
            }
        }

        // Prefer a registered platform-native backend factory (e.g. macOS Native WebKit / WKWebView)
        // ONLY for standard (non-fingerprint-profile) tabs. Fingerprint profiles MUST ALWAYS run
        // inside an isolated CEF 156 per-profile host (or isolated Chromium CDP fallback) so cookies,
        // localStorage, TLS/proxy exit IP, and OS/WebGL/Canvas fingerprints stay strictly isolated.
        if bound_profile.is_none() {
            let native_factory = self.native_backend_factory.read().clone();
            if let Some(factory) = native_factory {
                match factory(target_id.to_string(), origin_hint.cloned()).await {
                    Ok(backend) => {
                        let session = self.register_backend(target_id.to_string(), backend);
                        if caller_chat_id.is_some() && self.tab_visibility(target_id).is_none() {
                            self.set_tab_visibility(target_id.to_string(), caller_chat_id, true);
                        }
                        if self.active_session_id().is_none() {
                            self.set_active_session_id(Some(target_id.to_string()));
                        }
                        return Ok(session);
                    }
                    Err(err) => {
                        tracing::debug!(
                            session_id = target_id,
                            error = %err,
                            "native browser backend factory unavailable; falling back to orchestrator"
                        );
                    }
                }
            }
        }

        let orch = orchestrator_override
            .cloned()
            .or_else(|| self.orchestrator());
        if let Some(orch) = orch {
            if let Some(ref pid) = bound_profile {
                if orch.active_session_profile(target_id).as_deref() != Some(pid.as_str()) {
                    orch.bind_session_profile(target_id, pid)?;
                }
            }
            let backend = orch.ensure_session_backend(target_id, origin_hint).await?;
            if let Some(ref pid) = bound_profile {
                if backend.backend_kind() == BrowserBackendKind::WkWebView {
                    return Err(BotBrowserError::Unavailable(format!(
                        "Fingerprint profile '{pid}' resolved unexpectedly to WKWebView; refusing non-isolated tab."
                    )));
                }
            }
            let mut guard = self.sessions.write();
            if let Some(existing) = guard.get(target_id) {
                return Ok(Arc::clone(existing));
            }
            let session = BrowserAutomationSession::new_with_registry_tx(
                target_id.to_string(),
                SessionBackendSource::Orchestrator {
                    orchestrator: orch,
                    backend,
                },
                self.default_config(),
                Some(self.event_tx.clone()),
                Some(Arc::clone(&self.orchestrator)),
                Some(self.safety_policy()),
                Some(Arc::clone(&self.active_human_waits)),
            );
            guard.insert(target_id.to_string(), Arc::clone(&session));
            drop(guard);
            if caller_chat_id.is_some() && self.tab_visibility(target_id).is_none() {
                self.set_tab_visibility(target_id.to_string(), caller_chat_id, true);
            }
            if self.active_session_id().is_none() {
                self.set_active_session_id(Some(target_id.to_string()));
            }
            return Ok(session);
        }

        if let Some(pid) = bound_profile {
            return Err(BotBrowserError::Unavailable(format!(
                "Fingerprint profile '{pid}' requires an attached built-in CEF 156 / Chromium BotBrowserOrchestrator for isolated cookies, storage, proxy, and fingerprint spoofing (refusing fail-open fallback to WKWebView or raw CDP)."
            )));
        }

        if let Some(url) = cdp_url.map(str::trim).filter(|s| !s.is_empty()) {
            let backend: Arc<dyn BrowserSessionBackend> = Arc::new(CdpBrowserBackend::connect_cdp(
                BrowserBackendKind::CefEngine,
                url,
                Duration::from_secs(15),
            ));
            let session = self.register_backend(target_id.to_string(), backend);
            if caller_chat_id.is_some() && self.tab_visibility(target_id).is_none() {
                self.set_tab_visibility(target_id.to_string(), caller_chat_id, true);
            }
            return Ok(session);
        }

        Err(BotBrowserError::Cdp(format!(
            "Built-in CEF browser engine is not attached and no browser session or CDP endpoint is registered for '{target_id}'."
        )))
    }

    /// Resolves a session for distillation (`ctx_session_id`, or `active_session_id` fallback,
    /// or the most recently active session with a trace).
    pub fn resolve_session_for_distill(
        &self,
        session_id: &str,
    ) -> Option<Arc<BrowserAutomationSession>> {
        if let Some(sess) = self.get_session(session_id) {
            return Some(sess);
        }
        if let Some(active_id) = self.active_session_id() {
            if let Some(sess) = self.get_session(&active_id) {
                return Some(sess);
            }
        }
        let guard = self.sessions.read();
        guard
            .values()
            .find(|s| !s.current_trace().actions.is_empty() || s.last_completed_trace().is_some())
            .cloned()
    }

    pub fn distill_script(
        &self,
        session_id: &str,
        meta: ScriptAppMetadata,
    ) -> Result<AutomationScriptApp, BotBrowserError> {
        let session = self
            .resolve_session_for_distill(session_id)
            .ok_or_else(|| {
                BotBrowserError::ScriptCompilation(format!(
                    "No browser session found for '{session_id}' to distill"
                ))
            })?;
        session.distill_script_app(meta)
    }

    pub async fn replay_script(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
    ) -> Result<ScriptReplayReport, BotBrowserError> {
        let origin_hint = app
            .target_domains
            .first()
            .and_then(|d| NormalizedOrigin::parse(&format!("https://{d}")).ok());
        let session = self
            .resolve_session(
                Some(session_id),
                session_id,
                None,
                None,
                origin_hint.as_ref(),
            )
            .await?;
        session.replay_script_app(app, params, vault_resolver).await
    }
}

// ============================================================================
// Secret Redaction & Trace Helpers
// ============================================================================

fn hex_val_u8(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val_u8(bytes[i + 1]), hex_val_u8(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_sensitive_url_param_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "password"
            | "passwd"
            | "passcode"
            | "pwd"
            | "pin"
            | "secret"
            | "token"
            | "auth_token"
            | "ct0"
            | "cookie"
            | "set-cookie"
            | "set_cookie"
            | "bearer"
            | "totp"
            | "otp"
            | "api_key"
            | "apikey"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "oauth_token"
            | "session_id"
            | "sid"
            | "code"
            | "x_api_key"
            | "x-api-key"
            | "authorization"
    ) {
        return true;
    }
    lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("passcode")
        || lower.contains("auth_token")
        || lower.contains("access_token")
        || lower.contains("refresh_token")
        || lower.contains("id_token")
        || lower.contains("oauth_token")
        || lower.contains("session_id")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("x_api_key")
        || lower.contains("x-api-key")
        || lower.contains("secret")
        || lower.contains("totp")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| {
                matches!(
                    tok,
                    "otp" | "ct0" | "pwd" | "token" | "pin" | "sid" | "bearer" | "cookie"
                )
            })
}

fn is_jwt_token_str(s: &str) -> bool {
    if !s.starts_with("eyJ") || s.len() < 24 {
        return false;
    }
    let mut parts = s.split('.');
    let p1 = parts.next().unwrap_or("");
    let p2 = parts.next().unwrap_or("");
    let p3 = parts.next().unwrap_or("");
    parts.next().is_none() && p1.len() >= 4 && p2.len() >= 4 && p3.len() >= 4
}

fn check_secret_value_raw(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    let (_, report) = SecretRedactor::new().redact_text(trimmed);
    if report.total_redactions > 0 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("auth_token=")
        || lower.contains("access_token=")
        || lower.contains("refresh_token=")
        || lower.contains("id_token=")
        || lower.contains("oauth_token=")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("ct0=")
        || lower.contains("bearer ")
        || lower.contains("password=")
        || lower.contains("secret=")
    {
        return true;
    }
    is_jwt_token_str(trimmed)
}

pub fn redact_url_for_trace(url: &str) -> String {
    let trimmed = url.trim();
    // 1. Split #fragment and ?query FIRST before any text redaction so `&q=rust#top` is never eaten.
    let (before_frag, frag_opt) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (base_part, query_opt) = match before_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_frag, None),
    };

    // 2. Strip/redact URL userinfo (`user:pass@` -> `[REDACTED]@`) and redact secret path segments.
    let mut out = if let Some((scheme, after_scheme)) = base_part.split_once("://") {
        let auth_end = after_scheme.find('/').unwrap_or(after_scheme.len());
        let authority = &after_scheme[..auth_end];
        let rest_path = &after_scheme[auth_end..];
        let clean_auth = if let Some((_userinfo, host_port)) = authority.rsplit_once('@') {
            format!("[REDACTED]@{host_port}")
        } else {
            authority.to_string()
        };
        let (clean_path, _) = SecretRedactor::new().redact_text(rest_path);
        format!("{scheme}://{clean_auth}{clean_path}")
    } else {
        let (clean_base, _) = SecretRedactor::new().redact_text(base_part);
        clean_base
    };

    // 3. Redact sensitive query parameters while preserving benign params (e.g. country_code, zipcode, resident_id, q).
    if let Some(q) = query_opt {
        let redactor = SecretRedactor::new();
        let redacted_pairs: Vec<String> = q
            .split('&')
            .filter(|kv| !kv.is_empty())
            .map(|kv| match kv.split_once('=') {
                Some((k, v)) => {
                    let decoded_k = percent_decode_lossy(k);
                    if is_sensitive_url_param_name(k) || is_sensitive_url_param_name(&decoded_k) {
                        format!("{k}=[REDACTED]")
                    } else if looks_like_secret_value(v) {
                        format!("{k}=[REDACTED]")
                    } else {
                        let (rv, _) = redactor.redact_text(v);
                        format!("{k}={rv}")
                    }
                }
                None => {
                    if looks_like_secret_value(kv) {
                        "[REDACTED]".to_string()
                    } else {
                        let (rkv, _) = redactor.redact_text(kv);
                        rkv
                    }
                }
            })
            .collect();
        if !redacted_pairs.is_empty() {
            out.push('?');
            out.push_str(&redacted_pairs.join("&"));
        }
    }

    // 4. Redact KV secrets, percent-encoded secrets, and raw JWTs inside #fragment while preserving benign #top.
    if let Some(frag) = frag_opt {
        let redactor = SecretRedactor::new();
        let redacted_parts: Vec<String> = frag
            .split('&')
            .map(|part| {
                let kv_opt = part
                    .split_once('=')
                    .map(|(fk, fv)| (fk, fv, false))
                    .or_else(|| {
                        let dec = percent_decode_lossy(part);
                        dec.split_once('=').map(|_| ("", "", true))
                    });
                if let Some((fk, fv, is_encoded_kv)) = kv_opt {
                    if is_encoded_kv {
                        let dec = percent_decode_lossy(part);
                        if let Some((dk, dv)) = dec.split_once('=') {
                            if is_sensitive_url_param_name(dk) || looks_like_secret_value(dv) {
                                return "[REDACTED]".to_string();
                            }
                        }
                    } else {
                        let decoded_k = percent_decode_lossy(fk);
                        if is_sensitive_url_param_name(fk)
                            || is_sensitive_url_param_name(&decoded_k)
                            || looks_like_secret_value(fv)
                        {
                            return format!("{fk}=[REDACTED]");
                        }
                        let (rfv, _) = redactor.redact_text(fv);
                        return format!("{fk}={rfv}");
                    }
                }
                if looks_like_secret_value(part) {
                    "[REDACTED]".to_string()
                } else {
                    let (rf, _) = redactor.redact_text(part);
                    rf
                }
            })
            .collect();
        out.push('#');
        out.push_str(&redacted_parts.join("&"));
    }

    out
}

pub fn looks_like_secret_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if check_secret_value_raw(trimmed) {
        return true;
    }
    let decoded = percent_decode_lossy(trimmed);
    let decoded_trimmed = decoded.trim();
    if decoded_trimmed != trimmed && check_secret_value_raw(decoded_trimmed) {
        return true;
    }
    false
}

fn is_sensitive_field_hint(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const MARKERS: &[&str] = &[
        "password",
        "passwd",
        "passcode",
        "pwd",
        "one-time-code",
        "totp",
        "secret",
        "api_key",
        "apikey",
        "auth_token",
        "access_token",
        "refresh_token",
        "id_token",
        "oauth_token",
        "session_id",
        "ct0",
    ];
    if MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "otp" | "token" | "pin" | "bearer" | "cookie"))
}

pub fn redact_value_for_trace(
    raw_value: &str,
    locator: &SemanticLocator,
    explicit_is_secret: bool,
) -> (String, bool) {
    if explicit_is_secret || locator.is_sensitive_hint() || looks_like_secret_value(raw_value) {
        (String::new(), true)
    } else {
        (raw_value.to_string(), false)
    }
}

pub fn redact_snapshot_for_observation(snapshot: &mut BrowserSnapshot) {
    let redactor = SecretRedactor::new();
    snapshot.url = redact_url_for_trace(&snapshot.url);
    let (clean_excerpt, _) = redactor.redact_text(&snapshot.text_excerpt);
    snapshot.text_excerpt = clean_excerpt;
    for node in &mut snapshot.interactive_elements {
        let mut loc = SemanticLocator::default();
        loc.name_attr = node.name.clone();
        loc.aria_label = node.aria_label.clone();
        loc.test_id = node.test_id.clone();
        loc.css_selector = Some(node.selector.clone());
        let is_sensitive = node.is_password
            || node
                .input_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("password"))
            || loc.is_sensitive_hint()
            || node.id.as_deref().is_some_and(is_sensitive_field_hint)
            || node
                .placeholder
                .as_deref()
                .is_some_and(is_sensitive_field_hint)
            || is_sensitive_field_hint(&node.selector);

        if is_sensitive {
            if let Some(ref val) = node.value {
                if !val.is_empty() && val != "[REDACTED]" {
                    node.value = Some("[REDACTED]".to_string());
                    snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
                }
            }
        } else if let Some(ref val) = node.value {
            let (clean_val, rep) = redactor.redact_text(val);
            if rep.total_redactions > 0 {
                node.value = Some(clean_val);
                snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
            } else if val != "[REDACTED]" && looks_like_secret_value(val) {
                node.value = Some("[REDACTED]".to_string());
                snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
            }
        }

        let (clean_text, text_rep) = redactor.redact_text(&node.text);
        if text_rep.total_redactions > 0 {
            node.text = clean_text;
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        } else if node.text != "[REDACTED]" && looks_like_secret_value(&node.text) {
            node.text = "[REDACTED]".to_string();
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
    }

    for ev in &mut snapshot.transient_events {
        let (clean, rep) = redactor.redact_text(&ev.text);
        if rep.total_redactions > 0 {
            ev.text = clean;
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        } else if ev.text != "[REDACTED]" && looks_like_secret_value(&ev.text) {
            ev.text = "[REDACTED]".to_string();
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
    }
    for err in &mut snapshot.inline_errors {
        let (clean, rep) = redactor.redact_text(err);
        if rep.total_redactions > 0 {
            *err = clean;
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        } else if err != "[REDACTED]" && looks_like_secret_value(err) {
            *err = "[REDACTED]".to_string();
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
    }
    if let Some(ref mut dlg) = snapshot.active_dialog {
        let (clean, rep) = redactor.redact_text(dlg);
        if rep.total_redactions > 0 {
            *dlg = clean;
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        } else if dlg != "[REDACTED]" && looks_like_secret_value(dlg) {
            *dlg = "[REDACTED]".to_string();
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
    }
    if let Some(ref mut tree) = snapshot.compact_tree {
        let (clean, rep) = redactor.redact_text(tree);
        if rep.total_redactions > 0 {
            *tree = clean;
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
    }
}

fn infer_target_domains_from_trace(trace: &BrowserActionTrace) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut domains = Vec::new();
    let mut push_url = |u: &str| {
        if let Ok(origin) = NormalizedOrigin::parse(u) {
            let host = origin.host().to_string();
            if seen.insert(host.clone()) {
                domains.push(host);
            }
        }
    };
    if let Some(ref init) = trace.initial_url {
        push_url(init);
    }
    for rec in &trace.actions {
        if let RecordedActionKind::Navigate { ref url } = rec.action {
            push_url(url);
        }
        if let Some(ref u) = rec.page_url {
            push_url(u);
        }
    }
    domains
}

#[cfg(test)]
mod native_backend_factory_tests {
    use super::*;
    use async_trait::async_trait;
    use bot_browser::{
        ActionOutcome, BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSnapshot,
        KeyInputEvent, NavigationResult, PointerInputEvent, SemanticLocator,
    };

    struct StubNativeWkBackend;

    impl StubNativeWkBackend {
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
    impl BrowserSessionBackend for StubNativeWkBackend {
        fn backend_kind(&self) -> BrowserBackendKind {
            BrowserBackendKind::WkWebView
        }
        async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
            Ok(NavigationResult {
                url: url.to_string(),
                origin: url.to_string(),
                title: "Native".to_string(),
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
            Ok("https://x.com".to_string())
        }
        async fn page_title(&self) -> Result<String, BotBrowserError> {
            Ok("X".to_string())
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
    async fn resolve_session_uses_native_backend_factory_when_installed() {
        let reg = BrowserSessionRegistry::new();
        assert!(!reg.has_native_backend_factory());

        let factory: NativeBrowserBackendFactory = Arc::new(|_sid: String, _origin| {
            Box::pin(async move {
                Ok(Arc::new(StubNativeWkBackend) as Arc<dyn BrowserSessionBackend>)
            })
        });
        reg.set_native_backend_factory(Some(factory));
        assert!(reg.has_native_backend_factory());

        let sess = reg
            .resolve_session(Some("bot_wk_tab_1"), "bot_wk_tab_1", None, None, None)
            .await
            .expect("native factory resolves session");
        assert_eq!(sess.backend().backend_kind(), BrowserBackendKind::WkWebView);
        assert!(reg.get_session("bot_wk_tab_1").is_some());

        reg.set_native_backend_factory(None);
        assert!(!reg.has_native_backend_factory());
    }

    #[tokio::test]
    async fn browser_session_visibility_is_strictly_isolated_per_chat_until_dragged() {
        let reg = BrowserSessionRegistry::new();
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);

        // 1. User opens a browser tab in Bot A (chat 101)'s right sidebar -> bot_visible = false.
        let _sess = reg.register_backend("tab_user_1", Arc::clone(&backend));
        reg.set_tab_visibility("tab_user_1", Some(101), false);

        assert!(
            !reg.can_chat_access_tab("tab_user_1", Some(101)),
            "undragged user right-sidebar tab must NOT be visible even to the same chat's bot"
        );
        assert!(
            !reg.can_chat_access_tab("tab_user_1", Some(202)),
            "undragged user right-sidebar tab must NOT be visible to another bot"
        );
        assert!(
            reg.active_session_id_for_chat(Some(101)).is_none(),
            "active_session_id_for_chat must not leak hidden user tab"
        );
        let req_101 = vec!["chat:101".to_string()];
        let req_202 = vec!["chat:202".to_string()];
        let tabs_101 = reg.list_merged_tabs_for_chat(&req_101, Some(101));
        assert!(
            !tabs_101.iter().any(|t| t.tab_id == "tab_user_1"),
            "hidden user tab must not appear in list_merged_tabs_for_chat"
        );
        let err_101 = reg
            .resolve_session_for_chat(Some("tab_user_1"), "fallback_101", Some(101), None, None, None)
            .await;
        assert!(
            err_101.is_err(),
            "resolve_session_for_chat must deny undragged user tab"
        );

        // 2. User drags tab into Bot A (chat 101) -> bot_visible = true, owner = 101.
        reg.set_tab_visibility("tab_user_1", Some(101), true);
        assert!(reg.can_chat_access_tab("tab_user_1", Some(101)));
        assert!(!reg.can_chat_access_tab("tab_user_1", Some(202)));
        assert_eq!(
            reg.active_session_id_for_chat(Some(101)).as_deref(),
            Some("tab_user_1")
        );
        assert!(reg.active_session_id_for_chat(Some(202)).is_none());

        let tabs_101 = reg.list_merged_tabs_for_chat(&req_101, Some(101));
        assert!(tabs_101.iter().any(|t| t.tab_id == "tab_user_1"));
        let tabs_202 = reg.list_merged_tabs_for_chat(&req_202, Some(202));
        assert!(!tabs_202.iter().any(|t| t.tab_id == "tab_user_1"));

        assert!(
            reg.resolve_session_for_chat(Some("tab_user_1"), "fallback_101", Some(101), None, None, None)
                .await
                .is_ok()
        );
        assert!(
            reg.resolve_session_for_chat(Some("tab_user_1"), "fallback_202", Some(202), None, None, None)
                .await
                .is_err(),
            "Bot B must still be denied access to Bot A's dragged tab"
        );

        // 3. User drags floating window from Bot A (101) onto Bot B (202) -> Bot A revoked, Bot B granted.
        reg.set_tab_visibility("tab_user_1", Some(202), true);
        assert!(!reg.can_chat_access_tab("tab_user_1", Some(101)));
        assert!(reg.can_chat_access_tab("tab_user_1", Some(202)));
        assert!(
            reg.resolve_session_for_chat(Some("tab_user_1"), "fallback_101", Some(101), None, None, None)
                .await
                .is_err()
        );
        assert!(
            reg.resolve_session_for_chat(Some("tab_user_1"), "fallback_202", Some(202), None, None, None)
                .await
                .is_ok()
        );

        // 4. User docks floating window back into right sidebar -> bot_visible = false revokes access.
        reg.set_tab_visibility("tab_user_1", Some(202), false);
        assert!(!reg.can_chat_access_tab("tab_user_1", Some(101)));
        assert!(!reg.can_chat_access_tab("tab_user_1", Some(202)));

        // 5. Bot-created automation tab `local_chat_101` is automatically isolated to chat 101.
        let _bot_sess = reg.register_backend("local_chat_101", backend);
        assert!(reg.can_chat_access_tab("local_chat_101", Some(101)));
        assert!(!reg.can_chat_access_tab("local_chat_101", Some(202)));
    }

    #[tokio::test]
    async fn paused_session_prepare_step_and_origin_gate_wake_on_turn_cancel() {
        let reg = BrowserSessionRegistry::new();
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let sess = reg.register_backend("cancel_test_tab", backend);

        // 1. Paused takeover state must exit `prepare_step` immediately when turn_cancel_flag flips.
        sess.control_gate
            .request_takeover("Login required".to_string());
        let cancel_flag = Arc::new(AtomicBool::new(false));
        sess.set_turn_cancel_flag(Some(Arc::clone(&cancel_flag)));
        let flag_bg = Arc::clone(&cancel_flag);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            flag_bg.store(true, Ordering::SeqCst);
            crate::hermes::cancel_signal_notify().notify_waiters();
        });
        let started = std::time::Instant::now();
        let res = sess.prepare_step("Inspecting page", None, None).await;
        assert!(res.is_err(), "turn cancellation must abort paused prepare_step");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "prepare_step must wake immediately on cancel, elapsed={:?}",
            started.elapsed()
        );
        sess.set_turn_cancel_flag(None);

        // 2. OriginApprovalGate::request_and_wait must exit cleanly on cancellation.
        let gate = OriginApprovalGate::new();
        let gate_cancel = Arc::new(AtomicBool::new(false));
        let gc_bg = Arc::clone(&gate_cancel);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            gc_bg.store(true, Ordering::SeqCst);
        });
        let gate_started = std::time::Instant::now();
        let gate_res = gate
            .request_and_wait(
                &sess,
                None,
                "https://gemini.google.com".into(),
                "gemini.google.com".into(),
                false,
                None,
                None,
                None,
                Some(&gate_cancel),
            )
            .await;
        assert!(gate_res.is_err(), "OriginApprovalGate must exit on cancel");
        assert!(
            gate_started.elapsed() < std::time::Duration::from_secs(2),
            "OriginApprovalGate cancel should not hang, elapsed={:?}",
            gate_started.elapsed()
        );
    }

    #[tokio::test]
    async fn resolve_session_for_chat_prefers_switched_active_tab_over_ctx_session_id() {
        let reg = BrowserSessionRegistry::new();
        let backend_1: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let backend_2: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let backend_other: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);

        // Chat 101 first opens a tab keyed by ctx_session_id (e.g. WeChat MP).
        let _tab1 = reg.register_active_backend("local_chat_101", backend_1);
        reg.set_tab_visibility("local_chat_101", Some(101), true);

        // Bot opens a second tab (e.g. Gemini) and switches active_session_id to it.
        let _tab2 = reg.register_backend("atab_gemini_2", backend_2);
        reg.set_tab_visibility("atab_gemini_2", Some(101), true);
        reg.set_active_session_id(Some("atab_gemini_2".to_string()));

        // Omitting explicit session_id must route to the switched active tab, NOT snap back to local_chat_101!
        let resolved = reg
            .resolve_session_for_chat(None, "local_chat_101", Some(101), None, None, None)
            .await
            .expect("resolve active switched tab");
        assert_eq!(resolved.session_id(), "atab_gemini_2");

        // Explicit session_id still targets tab 1 directly when requested.
        let explicit = reg
            .resolve_session_for_chat(Some("local_chat_101"), "local_chat_101", Some(101), None, None, None)
            .await
            .expect("resolve explicit tab");
        assert_eq!(explicit.session_id(), "local_chat_101");

        // If another chat (202) makes its tab active globally, chat 101 must NOT resolve chat 202's tab
        // and falls back safely to its own accessible ctx_session_id tab.
        let _other = reg.register_backend("atab_other_202", backend_other);
        reg.set_tab_visibility("atab_other_202", Some(202), true);
        reg.set_active_session_id(Some("atab_other_202".to_string()));
        let isolated = reg
            .resolve_session_for_chat(None, "local_chat_101", Some(101), None, None, None)
            .await
            .expect("chat 101 falls back to its own tab");
        assert_eq!(isolated.session_id(), "local_chat_101");
    }

    #[tokio::test]
    async fn origin_approval_gate_tracks_active_human_waits_counter_cleanly() {
        let reg = Arc::new(BrowserSessionRegistry::new());
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let sess = reg.register_backend("tab_wait_counter", backend);
        assert_eq!(reg.active_human_waits(), 0);

        let reg_bg = Arc::clone(&reg);
        let resolver = tokio::spawn(async move {
            for _ in 0..40 {
                let pending = reg_bg.list_pending_origin_approvals();
                if let Some(p) = pending.first() {
                    assert_eq!(reg_bg.active_human_waits(), 1);
                    let _ = reg_bg.resolve_origin_approval(
                        &p.approval_id,
                        OriginApprovalDecision::AllowOnce,
                    );
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("expected pending origin approval");
        });

        let gate = reg.origin_approval_gate();
        let (_, decision) = gate
            .request_and_wait(
                &sess,
                None,
                "https://contribution.usercontent.google.com".into(),
                "contribution.usercontent.google.com".into(),
                false,
                None,
                None,
                None,
                None,
            )
            .await
            .expect("approval resolved");
        resolver.await.expect("resolver joined");
        assert_eq!(decision, OriginApprovalDecision::AllowOnce);
        assert_eq!(
            reg.active_human_waits(),
            0,
            "HumanWaitGuard must decrement counter back to 0 on completion"
        );
    }

    #[test]
    fn extract_embedded_chat_and_thread_ids_and_registry_owner_thread_lifecycle() {
        assert_eq!(
            extract_embedded_chat_id("local_chat_42_thread_side-gemini"),
            Some(42)
        );
        assert_eq!(
            extract_embedded_thread_id("local_chat_42_thread_side-gemini"),
            Some("side-gemini".to_string())
        );
        assert_eq!(
            extract_embedded_chat_id("local_chat_99_bot_7_thread_thr_abc_1"),
            Some(99)
        );
        assert_eq!(
            extract_embedded_thread_id("local_chat_99_bot_7_thread_thr_abc_1"),
            Some("thr_abc_1".to_string())
        );
        assert_eq!(extract_embedded_chat_id("local_chat_123"), Some(123));
        assert_eq!(extract_embedded_thread_id("local_chat_123"), None);
        assert_eq!(extract_embedded_thread_id("local_chat_123_thread_"), None);

        let reg = BrowserSessionRegistry::new();
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let _sess = reg.register_backend("btab_wechat_1", backend);

        reg.set_tab_owner_thread("btab_wechat_1", Some("side-gemini"));
        assert_eq!(
            reg.tab_owner_thread_id("btab_wechat_1"),
            Some("side-gemini".to_string())
        );

        // Blank thread IDs clear ownership cleanly.
        reg.set_tab_owner_thread("btab_wechat_1", Some("   "));
        assert_eq!(reg.tab_owner_thread_id("btab_wechat_1"), None);

        // Re-associate and ensure unregister_backend cleans up thread ownership.
        reg.set_tab_owner_thread("btab_wechat_1", Some("side-gemini"));
        assert_eq!(
            reg.tab_owner_thread_id("btab_wechat_1"),
            Some("side-gemini".to_string())
        );
        reg.unregister_backend("btab_wechat_1");
        assert_eq!(reg.tab_owner_thread_id("btab_wechat_1"), None);
    }

    #[tokio::test]
    async fn origin_approval_gate_never_expires_across_wait_cycles_and_auto_resolves_siblings() {
        let reg = Arc::new(BrowserSessionRegistry::new());
        let b1: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let b2: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let b3: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let s1 = reg.register_backend("tab_google_1", b1);
        let s2 = reg.register_backend("tab_google_2", b2);
        let s3 = reg.register_backend("tab_other_3", b3);
        let mut ev_rx = reg.subscribe();

        let cancel1 = Arc::new(AtomicBool::new(false));
        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel3 = Arc::new(AtomicBool::new(false));

        let g1 = reg.origin_approval_gate();
        let s1_c = Arc::clone(&s1);
        let c1_c = Arc::clone(&cancel1);
        let h1 = tokio::spawn(async move {
            g1.request_and_wait(
                &s1_c,
                None,
                "https://accounts.google.com".into(),
                "accounts.google.com".into(),
                false,
                None,
                None,
                None,
                Some(&c1_c),
            )
            .await
        });

        let g2 = reg.origin_approval_gate();
        let s2_c = Arc::clone(&s2);
        let c2_c = Arc::clone(&cancel2);
        let h2 = tokio::spawn(async move {
            g2.request_and_wait(
                &s2_c,
                None,
                "https://accounts.google.com".into(),
                "accounts.google.com".into(),
                false,
                None,
                None,
                None,
                Some(&c2_c),
            )
            .await
        });

        let g3 = reg.origin_approval_gate();
        let s3_c = Arc::clone(&s3);
        let c3_c = Arc::clone(&cancel3);
        let h3 = tokio::spawn(async move {
            g3.request_and_wait(
                &s3_c,
                None,
                "https://other.example.com".into(),
                "other.example.com".into(),
                false,
                None,
                None,
                None,
                Some(&c3_c),
            )
            .await
        });

        // Wait until all 3 approvals are registered, then wait across multiple 250ms poll cycles
        // to prove none ever expire or emit timed_out=true.
        for _ in 0..50 {
            if reg.list_pending_origin_approvals().len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(reg.list_pending_origin_approvals().len(), 3);
        assert_eq!(reg.active_human_waits(), 3);

        tokio::time::sleep(std::time::Duration::from_millis(550)).await;
        assert_eq!(
            reg.list_pending_origin_approvals().len(),
            3,
            "pending domain approvals must remain alive indefinitely while waiting on user"
        );
        assert_eq!(reg.active_human_waits(), 3);

        // Resolving ONE accounts.google.com approval with AllowAlways must wake BOTH matching
        // accounts.google.com waiters while leaving other.example.com pending.
        let google_approval = reg
            .list_pending_origin_approvals()
            .into_iter()
            .find(|p| p.host == "accounts.google.com")
            .expect("google approval present");
        reg.resolve_origin_approval(
            &google_approval.approval_id,
            OriginApprovalDecision::AllowAlways,
        )
        .expect("resolve google AllowAlways");

        let r1 = h1.await.expect("h1 join").expect("h1 ok");
        let r2 = h2.await.expect("h2 join").expect("h2 ok");
        assert_eq!(r1.1, OriginApprovalDecision::AllowAlways);
        assert_eq!(r2.1, OriginApprovalDecision::AllowAlways);

        // Only other.example.com should remain pending.
        let remaining = reg.list_pending_origin_approvals();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].host, "other.example.com");
        assert_eq!(reg.active_human_waits(), 1);

        reg.resolve_origin_approval(&remaining[0].approval_id, OriginApprovalDecision::AllowOnce)
            .expect("resolve other AllowOnce");
        let r3 = h3.await.expect("h3 join").expect("h3 ok");
        assert_eq!(r3.1, OriginApprovalDecision::AllowOnce);
        assert_eq!(reg.active_human_waits(), 0);

        // Confirm zero DomainApprovalResolved events reported timed_out=true.
        while let Ok(ev) = ev_rx.try_recv() {
            if let BrowserAutomationEvent::DomainApprovalResolved { timed_out, .. } = ev {
                assert!(!timed_out, "OriginApprovalGate must never emit timed_out=true");
            }
        }
    }

    #[tokio::test]
    async fn origin_approval_gate_cancel_for_session_emits_cancelled_not_user_deny() {
        let reg = Arc::new(BrowserSessionRegistry::new());
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(StubNativeWkBackend);
        let sess = reg.register_backend("tab_close_cancel", backend);
        let mut ev_rx = reg.subscribe();

        let gate = reg.origin_approval_gate();
        let sess_c = Arc::clone(&sess);
        let waiter = tokio::spawn(async move {
            gate.request_and_wait(
                &sess_c,
                None,
                "https://accounts.google.com".into(),
                "accounts.google.com".into(),
                false,
                None,
                None,
                None,
                None,
            )
            .await
        });

        let mut approval_id = None;
        for _ in 0..40 {
            if let Some(p) = reg.list_pending_origin_approvals().into_iter().next() {
                approval_id = Some(p.approval_id);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let aid = approval_id.expect("pending approval registered");
        reg.origin_approval_gate()
            .cancel_for_session("tab_close_cancel");

        let outcome = waiter.await.expect("waiter join");
        assert!(
            matches!(outcome, Err(BotBrowserError::ControlCancelled(_))),
            "cancel_for_session must return ControlCancelled, got {outcome:?}"
        );
        assert_eq!(reg.active_human_waits(), 0);

        let mut saw_cancelled = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if let BrowserAutomationEvent::DomainApprovalResolved {
                approval_id,
                timed_out,
                cancelled,
                ..
            } = ev
            {
                if approval_id == aid {
                    assert!(!timed_out);
                    assert!(cancelled, "cancel_for_session must emit cancelled=true");
                    saw_cancelled = true;
                }
            }
        }
        assert!(saw_cancelled, "expected DomainApprovalResolved {{ cancelled: true }}");
    }
}


