//! `ExtensionBridgeBackend` — [`BrowserSessionBackend`] implementation for user Chrome tabs
//! connected via [`ExtensionHub`] (`BrowserBackendKind::ChromeExtension`).
//!
//! Security guarantees:
//! - Enforces `browser_policy` origin/SSRF & DNS guards BEFORE `open`/`navigate` and post-redirect.
//! - Populates [`HostFactsCollector`] from authoritative [`ExtResultFacts`] on every call.
//! - Refuses `eval_js`, `eval_observer_js`, cookies, and password/secret autofill (recording
//!   [`TakeoverReason::Login`] when secret autofill is attempted).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;

use crate::backend::{
    ActionOutcome, BrowserHealthReport, BrowserHealthState, BrowserPerformanceMetrics,
    BrowserSessionBackend, KeyEventKind, KeyInputEvent, NavigationResult, PointerButton,
    PointerEventKind, PointerInputEvent, validate_and_canonicalize_navigation_url,
    validate_navigation_dns_ips,
};
use crate::extension_hub::{ExtCommandOutcome, ExtensionHub};
use crate::extension_protocol::{
    EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS, ExtApprovalKind, ExtBrowserCommand, ExtResultFacts,
    ExtTarget, NavDirection, NamespacedTabId, member_hash8,
};
use crate::host_facts::HostFactsCollector;
use crate::sandbox::SandboxDownloadRecord;
use crate::types::{
    BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSnapshot, ClickOptions,
    DomNodeSnapshot, ElementRect, FillOptions, JsDialogState, NormalizedOrigin, SelectChoice,
    SemanticLocator, SnapshotScope, StepTimingMetric, TakeoverReason, WaitElementState,
};

const MAX_TELEMETRY_STEPS: usize = 256;

struct ExtTelemetry {
    total_operations: u64,
    failed_operations: u64,
    total_duration_ms: u64,
    max_duration_ms: u64,
    recent_steps: VecDeque<StepTimingMetric>,
}

impl ExtTelemetry {
    fn new() -> Self {
        Self {
            total_operations: 0,
            failed_operations: 0,
            total_duration_ms: 0,
            max_duration_ms: 0,
            recent_steps: VecDeque::with_capacity(MAX_TELEMETRY_STEPS),
        }
    }

    fn record(&mut self, op: &str, label: impl Into<String>, started: Instant, ok: bool, detail: Option<String>) -> u64 {
        let duration_ms = started.elapsed().as_millis() as u64;
        self.total_operations = self.total_operations.saturating_add(1);
        if !ok { self.failed_operations = self.failed_operations.saturating_add(1); }
        self.total_duration_ms = self.total_duration_ms.saturating_add(duration_ms);
        self.max_duration_ms = self.max_duration_ms.max(duration_ms);
        if self.recent_steps.len() >= MAX_TELEMETRY_STEPS { self.recent_steps.pop_front(); }
        self.recent_steps.push_back(StepTimingMetric {
            step_index: None,
            operation: op.to_string(),
            label: label.into(),
            backend: Some(BrowserBackendKind::ChromeExtension),
            duration_ms,
            success: ok,
            timestamp_ms: Utc::now().timestamp_millis(),
            detail,
        });
        duration_ms
    }

    fn snapshot(&self) -> BrowserPerformanceMetrics {
        let avg_duration_ms = self.total_duration_ms.checked_div(self.total_operations).unwrap_or(0);
        let p95_duration_ms = if self.recent_steps.is_empty() {
            0
        } else {
            let mut sorted: Vec<u64> = self.recent_steps.iter().map(|s| s.duration_ms).collect();
            let last = sorted.len() - 1;
            let idx = (((sorted.len() as f64) * 0.95).ceil() as usize).saturating_sub(1).min(last);
            let (_, nth, _) = sorted.select_nth_unstable(idx);
            *nth
        };
        BrowserPerformanceMetrics {
            backend: Some(BrowserBackendKind::ChromeExtension),
            total_operations: self.total_operations,
            failed_operations: self.failed_operations,
            total_duration_ms: self.total_duration_ms,
            avg_duration_ms,
            max_duration_ms: self.max_duration_ms,
            p95_duration_ms,
            recent_steps: self.recent_steps.iter().cloned().collect(),
        }
    }
}

/// [`BrowserSessionBackend`] backed by an authenticated Chrome extension session in [`ExtensionHub`].
pub struct ExtensionBridgeBackend {
    hub: Arc<ExtensionHub>,
    member_id: String,
    session_id: String,
    device_hash: Option<String>,
    tab_id: Arc<RwLock<u64>>,
    origin_policy: Arc<RwLock<Option<browser_policy::OriginPolicyConfig>>>,
    session_allowed_origins: Arc<RwLock<Vec<String>>>,
    host_facts: Arc<RwLock<Option<Arc<HostFactsCollector>>>>,
    command_timeout: Duration,
    dns_precheck_enabled: bool,
    last_known_url: Arc<RwLock<String>>,
    last_known_title: Arc<RwLock<String>>,
    active_dialog: Arc<RwLock<Option<JsDialogState>>>,
    telemetry: Arc<Mutex<ExtTelemetry>>,
}

impl ExtensionBridgeBackend {
    pub fn new(hub: Arc<ExtensionHub>, member_id: impl Into<String>, session_id: impl Into<String>, tab_id: u64) -> Self {
        Self {
            hub,
            member_id: member_id.into(),
            session_id: session_id.into(),
            device_hash: None,
            tab_id: Arc::new(RwLock::new(tab_id)),
            origin_policy: Arc::new(RwLock::new(None)),
            session_allowed_origins: Arc::new(RwLock::new(Vec::new())),
            host_facts: Arc::new(RwLock::new(None)),
            command_timeout: Duration::from_millis(EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS),
            dns_precheck_enabled: true,
            last_known_url: Arc::new(RwLock::new(String::new())),
            last_known_title: Arc::new(RwLock::new(String::new())),
            active_dialog: Arc::new(RwLock::new(None)),
            telemetry: Arc::new(Mutex::new(ExtTelemetry::new())),
        }
    }

    pub fn from_namespaced_tab(
        hub: Arc<ExtensionHub>,
        member_id: impl Into<String>,
        namespaced_tab_id: &str,
    ) -> Result<Self, BotBrowserError> {
        let member_id = member_id.into();
        let parsed = NamespacedTabId::parse(namespaced_tab_id)
            .ok_or_else(|| BotBrowserError::InvalidOrigin(format!("invalid Chrome tab id '{namespaced_tab_id}'")))?;
        let (session_id, tab_id) = hub.resolve_namespaced_tab(&member_id, namespaced_tab_id)?;
        let mut backend = Self::new(hub, member_id, session_id, tab_id);
        backend.device_hash = Some(parsed.device_hash);
        Ok(backend)
    }

    pub fn with_origin_policy(self, policy: browser_policy::OriginPolicyConfig) -> Self { self.set_origin_policy(Some(policy)); self }
    pub fn set_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) { *self.origin_policy.write() = policy; }
    pub fn origin_policy(&self) -> Option<browser_policy::OriginPolicyConfig> { self.origin_policy.read().clone() }
    pub fn session_allowed_origins(&self) -> Vec<String> { self.session_allowed_origins.read().clone() }
    pub fn with_host_facts(self, collector: Arc<HostFactsCollector>) -> Self { self.set_host_facts(Some(collector)); self }
    pub fn set_host_facts(&self, collector: Option<Arc<HostFactsCollector>>) { *self.host_facts.write() = collector; }
    pub fn host_facts(&self) -> Option<Arc<HostFactsCollector>> { self.host_facts.read().clone() }
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self { self.command_timeout = timeout; self }
    pub fn with_dns_precheck(mut self, enabled: bool) -> Self { self.dns_precheck_enabled = enabled; self }
    pub fn tab_id(&self) -> u64 { *self.tab_id.read() }
    pub fn session_id(&self) -> &str { &self.session_id }
    pub fn member_id(&self) -> &str { &self.member_id }

    pub fn allow_origin_for_session(&self, origin: impl Into<String>) {
        let raw = origin.into();
        let norm = NormalizedOrigin::parse(&raw).map(|o| o.as_str().to_string()).unwrap_or(raw);
        let mut g = self.session_allowed_origins.write();
        if !g.contains(&norm) { g.push(norm); }
    }

    pub fn namespaced_tab_id(&self) -> Option<String> {
        let dh = self.device_hash.as_ref()?;
        Some(NamespacedTabId { member_hash: member_hash8(&self.member_id), device_hash: dh.clone(), tab_id: self.tab_id() }.format_id())
    }

    /// Opens a new Chrome tab after enforcing `browser_policy` SSRF/origin & DNS guards.
    pub async fn open_tab(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let started = Instant::now();
        let (canonical_url, expected) = self.validate_before_nav("open", url, started).await?;
        let outcome = self
            .dispatch("open", ExtBrowserCommand::Open { url: canonical_url.clone() }, true)
            .await
            .inspect_err(|e| { self.telemetry.lock().record("open", &canonical_url, started, false, Some(e.to_string())); })?;
        if let Some(new_tid) = outcome.data.as_ref().and_then(|d| d.get("tab_id")).and_then(Value::as_u64) {
            *self.tab_id.write() = new_tid;
        }
        self.finalize_nav("open", &canonical_url, expected, &outcome, started)
    }

    async fn validate_before_nav(&self, op: &str, url: &str, started: Instant) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
        let policy = self.origin_policy();
        let allows = self.session_allowed_origins();
        let (canonical, origin_opt) = validate_and_canonicalize_navigation_url(url, policy.as_ref(), &allows).inspect_err(|e| {
            self.record_policy_error(url, e);
            self.telemetry.lock().record(op, url, started, false, Some(e.to_string()));
        })?;
        if self.dns_precheck_enabled && !canonical.eq_ignore_ascii_case("about:blank") {
            validate_navigation_dns_ips(&canonical, policy.as_ref()).await.inspect_err(|e| {
                self.record_policy_error(&canonical, e);
                self.telemetry.lock().record(op, &canonical, started, false, Some(e.to_string()));
            })?;
        }
        Ok((canonical, origin_opt))
    }

    fn finalize_nav(
        &self,
        op: &str,
        requested_url: &str,
        expected: Option<NormalizedOrigin>,
        outcome: &ExtCommandOutcome,
        started: Instant,
    ) -> Result<NavigationResult, BotBrowserError> {
        let final_url = if !outcome.facts.sanitized_url.is_empty() {
            outcome.facts.sanitized_url.clone()
        } else {
            requested_url.to_string()
        };
        if !final_url.eq_ignore_ascii_case("about:blank") {
            let policy = self.origin_policy();
            let allows = self.session_allowed_origins();
            validate_and_canonicalize_navigation_url(&final_url, policy.as_ref(), &allows).inspect_err(|e| {
                self.record_policy_error(&final_url, e);
                self.telemetry.lock().record(op, &final_url, started, false, Some(e.to_string()));
            })?;
        }
        let origin = outcome
            .facts
            .true_origin
            .clone()
            .or_else(|| NormalizedOrigin::parse(&final_url).ok().map(|o| o.as_str().to_string()))
            .or_else(|| expected.map(|o| o.as_str().to_string()))
            .unwrap_or_default();
        let duration_ms = self.telemetry.lock().record(op, &final_url, started, true, None);
        Ok(NavigationResult {
            url: final_url,
            origin,
            title: outcome.facts.title.clone(),
            duration_ms,
            backend: BrowserBackendKind::ChromeExtension,
        })
    }

    async fn dispatch(&self, action: &str, command: ExtBrowserCommand, is_nav: bool) -> Result<ExtCommandOutcome, BotBrowserError> {
        let outcome = self
            .hub
            .execute_command(&self.member_id, Some(&self.session_id), command, Some(self.command_timeout))
            .await?;
        self.ingest_result_facts(action, &outcome.facts, is_nav, outcome.ok);
        if !outcome.ok { return Err(map_outcome_error(&outcome)); }
        Ok(outcome)
    }

    async fn nav_direction(&self, op: &str, dir: NavDirection) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let res = self.dispatch(op, ExtBrowserCommand::Navigate { tab_id: self.tab_id(), url: None, direction: Some(dir) }, true).await;
        let res = match res {
            Ok(out) => self.verify_post_action_origin(op, &out, started).map(|_| ()),
            Err(err) => Err(err),
        };
        self.telemetry.lock().record(op, op, started, res.is_ok(), res.as_ref().err().map(ToString::to_string));
        res
    }

    fn verify_post_action_origin(&self, op: &str, outcome: &ExtCommandOutcome, started: Instant) -> Result<(), BotBrowserError> {
        let final_url = outcome.facts.sanitized_url.trim();
        if final_url.is_empty() || final_url.eq_ignore_ascii_case("about:blank") {
            return Ok(());
        }
        let Some(policy) = self.origin_policy() else {
            return Ok(());
        };
        let allows = self.session_allowed_origins();
        validate_and_canonicalize_navigation_url(final_url, Some(&policy), &allows).inspect_err(|e| {
            self.record_policy_error(final_url, e);
            self.telemetry.lock().record(op, final_url, started, false, Some(e.to_string()));
        })?;
        Ok(())
    }

    async fn run_action(
        &self,
        op: &str,
        label: String,
        cmd: ExtBrowserCommand,
        selector: Option<String>,
        xy: (Option<f64>, Option<f64>),
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let out = self
            .dispatch(op, cmd, false)
            .await
            .inspect_err(|e| { self.telemetry.lock().record(op, &label, started, false, Some(e.to_string())); })?;
        self.verify_post_action_origin(op, &out, started)?;
        let duration_ms = self.telemetry.lock().record(op, &label, started, true, None);
        let matched_selector = out
            .data
            .as_ref()
            .and_then(|d| d.get("matched_selector").and_then(Value::as_str))
            .map(ToString::to_string)
            .or(selector);
        let extracted_text = out
            .data
            .as_ref()
            .and_then(|d| {
                d.get("label")
                    .or_else(|| d.get("value"))
                    .or_else(|| d.get("extracted_text"))
                    .and_then(Value::as_str)
            })
            .map(ToString::to_string);
        Ok(ActionOutcome {
            ok: true,
            operation: op.to_string(),
            duration_ms,
            matched_strategy: Some("chrome_extension".into()),
            matched_selector,
            x: xy.0.or_else(|| out.data.as_ref().and_then(|d| d.get("x")).and_then(Value::as_f64)),
            y: xy.1.or_else(|| out.data.as_ref().and_then(|d| d.get("y")).and_then(Value::as_f64)),
            extracted_text,
        })
    }

    fn ingest_result_facts(&self, action: &str, raw_facts: &ExtResultFacts, is_nav: bool, ok: bool) {
        let facts = raw_facts.sanitized();
        if !facts.sanitized_url.is_empty() { *self.last_known_url.write() = facts.sanitized_url.clone(); }
        if !facts.title.is_empty() { *self.last_known_title.write() = facts.title.clone(); }
        if let Some(dialog) = &facts.dialog_blocked {
            *self.active_dialog.write() = Some(JsDialogState {
                dialog_type: dialog.dialog_type.clone(),
                message: dialog.message.clone(),
                url: dialog.url.clone().or_else(|| {
                    let u = self.last_known_url.read();
                    (!u.is_empty()).then(|| u.clone())
                }),
                default_prompt: None,
                has_browser_handler: true,
                opened_at_ms: Utc::now().timestamp_millis(),
            });
        } else if ok {
            *self.active_dialog.write() = None;
        }
        let Some(collector) = self.host_facts() else { return; };
        let origin_ctx = facts.true_origin.clone().or_else(|| collector.current_origin()).unwrap_or_default();

        if let Some(origin) = facts.true_origin.as_deref() {
            if is_nav || collector.current_origin().as_deref() != Some(origin) {
                let title = (!facts.title.is_empty()).then_some(facts.title.as_str());
                collector.record_navigation_observation(action, origin, &facts.sanitized_url, title);
            } else {
                collector.update_current_page(&facts.sanitized_url, Some(origin.into()), &facts.title);
            }
        } else if !facts.sanitized_url.is_empty() {
            collector.update_current_page(&facts.sanitized_url, None, &facts.title);
        }

        if let Some(denied) = &facts.user_denied {
            let orig = if denied.origin.is_empty() { origin_ctx.clone() } else { denied.origin.clone() };
            collector.record_user_denied_origin(orig.clone(), denied.host.clone(), denied.reason.clone());
            if denied.kind.is_sensitive() {
                let reason = match denied.kind {
                    ExtApprovalKind::Password | ExtApprovalKind::SignIn => TakeoverReason::Login {
                        origin: orig, signal: format!("extension_user_denied:{}", denied.kind.as_str()), vault_available: false,
                    },
                    ExtApprovalKind::Payment => TakeoverReason::Payment { origin: orig, signal: "extension_user_denied:payment".into() },
                    ExtApprovalKind::Download | ExtApprovalKind::PromptInjection => TakeoverReason::SensitiveAction {
                        origin: orig,
                        description: denied.reason.clone().unwrap_or_else(|| format!("User denied {} action in Chrome", denied.kind.as_str())),
                    },
                    ExtApprovalKind::Site => unreachable!("Site is not sensitive"),
                };
                collector.record_takeover(reason);
            }
        }
        if let Some(dialog) = &facts.dialog_blocked {
            collector.record_takeover(TakeoverReason::SensitiveAction {
                origin: origin_ctx.clone(),
                description: format!("JavaScript {} dialog blocked: {}", dialog.dialog_type, dialog.message),
            });
        }
        if let Some(inj) = &facts.injection_detected {
            collector.record_takeover(TakeoverReason::SensitiveAction {
                origin: origin_ctx,
                description: format!("Prompt injection detected (score={}, blocked={}): {}", inj.score, inj.blocked, inj.signals.join(", ")),
            });
        }
        for dl in &facts.downloads {
            let path = dl.saved_path.as_deref().map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("chrome-download://{}", dl.download_id)));
            collector.record_download(SandboxDownloadRecord {
                file_name: dl.filename.clone(),
                sandbox_path: path,
                size_bytes: dl.size_bytes,
                sha256: dl.sha256.clone().unwrap_or_default(),
                source_origin: dl.source_origin.clone().or_else(|| facts.true_origin.clone()),
                downloaded_at_ms: Utc::now().timestamp_millis(),
            });
        }
    }

    fn record_policy_error(&self, attempted_url: &str, err: &BotBrowserError) {
        let Some(collector) = self.host_facts() else { return; };
        match err {
            BotBrowserError::OriginDenied { code, reason } => {
                let origin = NormalizedOrigin::parse(attempted_url).ok().map(|o| o.as_str().to_string());
                collector.record_blocked_origin(attempted_url, origin, code.clone(), reason.clone());
            }
            BotBrowserError::OriginApprovalRequired { origin, host, is_loopback, display_warning } => {
                collector.record_takeover(TakeoverReason::DomainApproval {
                    origin: origin.clone(), host: host.clone(), is_loopback: *is_loopback, display_warning: display_warning.clone(),
                });
            }
            _ => {}
        }
    }

    fn refuse_sensitive_field(&self, op: &str, locator: &SemanticLocator, started: Instant) -> BotBrowserError {
        let origin = self.host_facts().and_then(|f| f.current_origin()).unwrap_or_else(|| self.last_known_url.read().clone());
        if let Some(collector) = self.host_facts() {
            collector.record_takeover(TakeoverReason::Login {
                origin,
                signal: format!("chrome_extension_password_autofill_refused:{}", locator.display_label()),
                vault_available: false,
            });
        }
        self.telemetry.lock().record(op, locator.display_label(), started, false, Some("password_autofill_refused".into()));
        BotBrowserError::PermissionDenied(
            "Password and secret autofill is disabled on user Chrome extension tabs. Enter credentials directly in Chrome or use Fabushi's built-in CEF browser with User Vault.".into(),
        )
    }

    async fn wait_for_locator_snapshot_fallback(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        bounded_ms: u64,
        started: Instant,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let label = locator.display_label();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(bounded_ms);
        loop {
            let snapshot = self.snapshot_dom().await?;
            let found = find_snapshot_node_for_locator(&snapshot, locator);
            let satisfied = match state {
                WaitElementState::Visible | WaitElementState::Attached => found.is_some(),
                WaitElementState::Hidden | WaitElementState::Detached => found.is_none(),
            };
            if satisfied {
                let duration_ms = self.telemetry.lock().record("wait_for", &label, started, true, None);
                return Ok(ActionOutcome {
                    ok: true,
                    operation: "wait_for".into(),
                    duration_ms,
                    matched_strategy: Some("chrome_extension_snapshot_fallback".into()),
                    matched_selector: Some(
                        found
                            .filter(|n| !n.selector.is_empty())
                            .map(|n| n.selector.clone())
                            .unwrap_or(label),
                    ),
                    x: found.and_then(|n| n.rect.as_ref().map(|r| r.x + r.width / 2.0)),
                    y: found.and_then(|n| n.rect.as_ref().map(|r| r.y + r.height / 2.0)),
                    extracted_text: None,
                });
            }
            if tokio::time::Instant::now() >= deadline {
                let err = BotBrowserError::LocatorNotFound(format!("timed out after {bounded_ms}ms waiting for {label} ({state:?})"));
                self.telemetry.lock().record("wait_for", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }
}

fn wait_state_wire_str(state: WaitElementState) -> &'static str {
    match state {
        WaitElementState::Attached => "attached",
        WaitElementState::Detached => "detached",
        WaitElementState::Visible => "visible",
        WaitElementState::Hidden => "hidden",
    }
}

fn click_command_for_options(tab_id: u64, target: ExtTarget, options: &ClickOptions) -> (&'static str, ExtBrowserCommand) {
    if options.button == PointerButton::Right {
        ("right_click", ExtBrowserCommand::RightClick { tab_id, target })
    } else if options.click_count >= 2 {
        ("dblclick", ExtBrowserCommand::DblClick { tab_id, target })
    } else {
        ("click_locator", ExtBrowserCommand::Click { tab_id, target })
    }
}

#[async_trait]
impl BrowserSessionBackend for ExtensionBridgeBackend {
    fn backend_kind(&self) -> BrowserBackendKind { BrowserBackendKind::ChromeExtension }

    fn sync_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        self.set_origin_policy(policy);
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        self.allow_origin_for_session(origin);
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let started = Instant::now();
        let (canonical, expected) = self.validate_before_nav("navigate", url, started).await?;
        let outcome = self
            .dispatch("navigate", ExtBrowserCommand::Navigate { tab_id: self.tab_id(), url: Some(canonical.clone()), direction: None }, true)
            .await
            .inspect_err(|e| { self.telemetry.lock().record("navigate", &canonical, started, false, Some(e.to_string())); })?;
        self.finalize_nav("navigate", &canonical, expected, &outcome, started)
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> { self.nav_direction("go_back", NavDirection::Back).await }
    async fn go_forward(&self) -> Result<(), BotBrowserError> { self.nav_direction("go_forward", NavDirection::Forward).await }
    async fn reload(&self) -> Result<(), BotBrowserError> { self.nav_direction("reload", NavDirection::Reload).await }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        let cached = self.last_known_url.read().clone();
        if !cached.is_empty() {
            return Ok(cached);
        }
        let out = self.dispatch("current_url", ExtBrowserCommand::Health, false).await?;
        Ok(if !out.facts.sanitized_url.is_empty() { out.facts.sanitized_url } else { self.last_known_url.read().clone() })
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        let cached = self.last_known_title.read().clone();
        if !cached.is_empty() {
            return Ok(cached);
        }
        let out = self.dispatch("page_title", ExtBrowserCommand::Health, false).await?;
        Ok(if !out.facts.title.is_empty() { out.facts.title } else { self.last_known_title.read().clone() })
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let started = Instant::now();
        let outcome = self
            .dispatch(
                "snapshot_dom",
                ExtBrowserCommand::Snapshot { tab_id: self.tab_id(), scope: None, all_frames: true },
                false,
            )
            .await
            .inspect_err(|e| { self.telemetry.lock().record("snapshot_dom", "snapshot", started, false, Some(e.to_string())); })?;
        let snap = parse_extension_snapshot(&outcome);
        self.telemetry.lock().record("snapshot_dom", &snap.url, started, true, None);
        Ok(snap)
    }

    async fn snapshot_dom_with_options(
        &self,
        options: &crate::snapshot_v2::SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let started = Instant::now();
        let scope = match &options.scope {
            SnapshotScope::Viewport => Some("viewport".to_string()),
            SnapshotScope::FullPage => Some("full_page".to_string()),
            SnapshotScope::Subtree { .. } => Some("subtree".to_string()),
        };
        let outcome = self
            .dispatch(
                "snapshot_dom",
                ExtBrowserCommand::Snapshot { tab_id: self.tab_id(), scope, all_frames: true },
                false,
            )
            .await
            .inspect_err(|e| { self.telemetry.lock().record("snapshot_dom", "snapshot", started, false, Some(e.to_string())); })?;
        let snap = parse_extension_snapshot(&outcome);
        self.telemetry.lock().record("snapshot_dom", &snap.url, started, true, None);
        Ok(snap)
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Err(BotBrowserError::Unsupported("eval_js is disabled on ChromeExtension backend; use safe atomic commands".into()))
    }

    async fn eval_observer_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Err(BotBrowserError::Unsupported("eval_observer_js is disabled on ChromeExtension backend; use snapshot_dom".into()))
    }

    async fn click_locator(&self, locator: &SemanticLocator) -> Result<ActionOutcome, BotBrowserError> {
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        self.run_action("click_locator", label.clone(), ExtBrowserCommand::Click { tab_id: self.tab_id(), target }, Some(label), (None, None)).await
    }

    async fn click_locator_with_options(
        &self,
        locator: &SemanticLocator,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        let (op, cmd) = click_command_for_options(self.tab_id(), target, options);
        self.run_action(op, label.clone(), cmd, Some(label), (None, None)).await
    }

    async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let target = ExtTarget::Point { x, y };
        let (op, cmd) = click_command_for_options(self.tab_id(), target, options);
        self.run_action(op, format!("({x},{y})"), cmd, None, (Some(x), Some(y))).await
    }

    async fn hover_locator(&self, locator: &SemanticLocator) -> Result<ActionOutcome, BotBrowserError> {
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        self.run_action("hover_locator", label.clone(), ExtBrowserCommand::Hover { tab_id: self.tab_id(), target }, Some(label), (None, None)).await
    }

    async fn fill_locator(&self, locator: &SemanticLocator, value: &str, is_secret: bool) -> Result<ActionOutcome, BotBrowserError> {
        self.fill_locator_with_options(locator, value, &FillOptions { is_secret, clear_first: true }).await
    }

    async fn fill_locator_with_options(
        &self,
        locator: &SemanticLocator,
        value: &str,
        options: &FillOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        if options.is_secret || locator.is_sensitive_hint() {
            return Err(self.refuse_sensitive_field("fill_locator", locator, started));
        }
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        let cmd = ExtBrowserCommand::Type {
            tab_id: self.tab_id(),
            target: target.clone(),
            text: value.into(),
            submit: false,
            clear_first: options.clear_first,
        };
        let mut out = self
            .dispatch("fill_locator", cmd, false)
            .await
            .inspect_err(|e| { self.telemetry.lock().record("fill_locator", &label, started, false, Some(e.to_string())); })?;
        self.verify_post_action_origin("fill_locator", &out, started)?;

        let fill_outcome = out
            .data
            .as_ref()
            .and_then(|d| d.get("fill_outcome").and_then(Value::as_str))
            .unwrap_or("");
        let needs_clear_retry = options.clear_first
            && (fill_outcome == "appended" || (fill_outcome == "unchanged" && !value.is_empty()));
        if needs_clear_retry {
            // Focus, select-all, clear via keyboard, then re-type and verify.
            let _ = self.dispatch("fill_locator_focus", ExtBrowserCommand::Click { tab_id: self.tab_id(), target: target.clone() }, false).await;
            let select_all = if cfg!(target_os = "macos") { "Meta+a" } else { "Control+a" };
            let _ = self.dispatch("fill_locator_select_all", ExtBrowserCommand::Press { tab_id: self.tab_id(), key: select_all.into() }, false).await;
            let _ = self.dispatch("fill_locator_clear", ExtBrowserCommand::Press { tab_id: self.tab_id(), key: "Backspace".into() }, false).await;
            let retry_cmd = ExtBrowserCommand::Type {
                tab_id: self.tab_id(),
                target,
                text: value.into(),
                submit: false,
                clear_first: true,
            };
            out = self
                .dispatch("fill_locator", retry_cmd, false)
                .await
                .inspect_err(|e| { self.telemetry.lock().record("fill_locator", &label, started, false, Some(e.to_string())); })?;
            self.verify_post_action_origin("fill_locator", &out, started)?;
            let retry_outcome = out
                .data
                .as_ref()
                .and_then(|d| d.get("fill_outcome").and_then(Value::as_str))
                .unwrap_or("");
            if retry_outcome == "unchanged" && !value.is_empty() {
                let err = BotBrowserError::Cdp(format!(
                    "extension fill_locator verification failed for {label}: field value remained unchanged after clear+retry"
                ));
                self.telemetry.lock().record("fill_locator", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
        }

        let duration_ms = self.telemetry.lock().record("fill_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "fill_locator".to_string(),
            duration_ms,
            matched_strategy: Some("chrome_extension".into()),
            matched_selector: out
                .data
                .as_ref()
                .and_then(|d| d.get("matched_selector").and_then(Value::as_str))
                .map(ToString::to_string)
                .or(Some(label)),
            x: out.data.as_ref().and_then(|d| d.get("x")).and_then(Value::as_f64),
            y: out.data.as_ref().and_then(|d| d.get("y")).and_then(Value::as_f64),
            extracted_text: None,
        })
    }

    async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        self.press_key_with_options(key, None, 0).await
    }

    async fn press_key_with_options(
        &self,
        key: &str,
        locator: Option<&SemanticLocator>,
        modifiers: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let spec = crate::backend::resolve_key_chord(key, modifiers)?;
        if let Some(loc) = locator {
            let _ = self.click_locator(loc).await?;
        }
        let wire_key = crate::backend::format_key_chord_with_modifiers(&spec);
        let cmd = ExtBrowserCommand::Press { tab_id: self.tab_id(), key: wire_key.clone() };
        self.run_action("press_key", wire_key.clone(), cmd, Some(wire_key), (None, None)).await
    }

    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError> {
        let cmd = ExtBrowserCommand::Scroll { tab_id: self.tab_id(), delta_x, delta_y };
        self.run_action("scroll", format!("{delta_x},{delta_y}"), cmd, None, (Some(delta_x), Some(delta_y))).await
    }

    async fn wait_for_locator(&self, locator: &SemanticLocator, timeout_ms: u64) -> Result<ActionOutcome, BotBrowserError> {
        self.wait_for_locator_state(locator, WaitElementState::Visible, timeout_ms).await
    }

    async fn wait_for_locator_state(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound("empty semantic locator".into()));
        }
        let bounded_ms = timeout_ms.clamp(1, 30_000);
        if state == WaitElementState::Visible {
            if let Some(text) = locator.text_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if locator.ref_id.is_none()
                    && locator.css_selector.is_none()
                    && locator.test_id.is_none()
                    && locator.aria_label.is_none()
                    && locator.name_attr.is_none()
                    && locator.role.is_none()
                {
                    let cmd = ExtBrowserCommand::WaitFor {
                        tab_id: self.tab_id(),
                        text: Some(text.to_string()),
                        ms: Some(bounded_ms),
                    };
                    return self.run_action("wait_for", label.clone(), cmd, Some(label), (None, None)).await;
                }
            }
        }

        let target = semantic_locator_to_target(locator)?;
        let cmd = ExtBrowserCommand::WaitForSelector {
            tab_id: self.tab_id(),
            target,
            state: Some(wait_state_wire_str(state).to_string()),
            timeout_ms: Some(bounded_ms),
        };
        match self.run_action("wait_for", label.clone(), cmd, Some(label), (None, None)).await {
            Ok(outcome) => Ok(outcome),
            Err(BotBrowserError::Unsupported(_)) => {
                // Backward-compatible fallback for older v1.0 extensions without `wait_for_selector`.
                self.wait_for_locator_snapshot_fallback(locator, state, bounded_ms, started).await
            }
            Err(err) => Err(err),
        }
    }

    async fn extract_text_locator(&self, locator: &SemanticLocator) -> Result<String, BotBrowserError> {
        if locator.is_empty() { return Err(BotBrowserError::LocatorNotFound("empty semantic locator".into())); }
        if locator.is_sensitive_hint() {
            return Err(BotBrowserError::PermissionDenied(format!("refusing to extract text from sensitive locator ({})", locator.display_label())));
        }
        let snapshot = self.snapshot_dom().await?;
        if let Some(node) = find_snapshot_node_for_locator(&snapshot, locator) {
            if node.is_password {
                return Err(BotBrowserError::PermissionDenied("refusing to extract text from password element".into()));
            }
            return Ok(node.text.clone());
        }
        Err(BotBrowserError::LocatorNotFound(locator.display_label()))
    }

    async fn select_option_locator(
        &self,
        locator: &SemanticLocator,
        option_label: Option<&str>,
        option_value: Option<&str>,
        option_index: Option<usize>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        let cmd = ExtBrowserCommand::SelectOption {
            tab_id: self.tab_id(),
            target,
            value: option_value.map(ToString::to_string),
            label: option_label.map(ToString::to_string),
            index: option_index,
            values: Vec::new(),
        };
        self.run_action("select_option", label.clone(), cmd, Some(label), (None, None)).await
    }

    async fn select_options_multi(
        &self,
        locator: &SemanticLocator,
        selections: &[SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        let mut value = None;
        let mut opt_label = None;
        let mut index = None;
        let mut values = Vec::new();
        if selections.len() == 1 {
            match &selections[0] {
                SelectChoice::Value(v) => value = Some(v.clone()),
                SelectChoice::Label(l) => opt_label = Some(l.clone()),
                SelectChoice::Index(i) => index = Some(*i),
            }
        } else {
            for choice in selections {
                match choice {
                    SelectChoice::Value(v) | SelectChoice::Label(v) => values.push(v.clone()),
                    SelectChoice::Index(i) => values.push(i.to_string()),
                }
            }
        }
        let cmd = ExtBrowserCommand::SelectOption {
            tab_id: self.tab_id(),
            target,
            value,
            label: opt_label,
            index,
            values,
        };
        self.run_action("select_options_multi", label.clone(), cmd, Some(label), (None, None)).await
    }

    async fn drag_locator(
        &self,
        source: &SemanticLocator,
        target: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let src = semantic_locator_to_target(source)?;
        let dst = semantic_locator_to_target(target)?;
        let label = format!("{} -> {}", source.display_label(), target.display_label());
        let cmd = ExtBrowserCommand::Drag { tab_id: self.tab_id(), source: src, target: dst };
        self.run_action("drag_locator", label.clone(), cmd, Some(label), (None, None)).await
    }

    async fn drag_coords(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let cmd = ExtBrowserCommand::Drag {
            tab_id: self.tab_id(),
            source: ExtTarget::Point { x: from_x, y: from_y },
            target: ExtTarget::Point { x: to_x, y: to_y },
        };
        self.run_action("drag_coords", format!("({from_x},{from_y})->({to_x},{to_y})"), cmd, None, (Some(to_x), Some(to_y))).await
    }

    async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let cmd = ExtBrowserCommand::HandleDialog {
            tab_id: self.tab_id(),
            accept,
            prompt_text: prompt_text.map(ToString::to_string),
        };
        let res = self.run_action("handle_js_dialog", if accept { "accept" } else { "dismiss" }.into(), cmd, None, (None, None)).await;
        if res.is_ok() {
            *self.active_dialog.write() = None;
        }
        res
    }

    async fn paste_rich_text(
        &self,
        locator: &SemanticLocator,
        text: &str,
        html: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        if locator.is_sensitive_hint() {
            return Err(self.refuse_sensitive_field("paste_rich_text", locator, started));
        }
        let target = semantic_locator_to_target(locator)?;
        let label = locator.display_label();
        let cmd = ExtBrowserCommand::PasteRich {
            tab_id: self.tab_id(),
            target,
            text: text.into(),
            html: html.map(ToString::to_string),
        };
        self.run_action("paste_rich_text", label.clone(), cmd, Some(label), (None, None)).await
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.active_dialog.read().clone()
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        let started = Instant::now();
        let out = self
            .dispatch("capture_screenshot", ExtBrowserCommand::Screenshot { tab_id: self.tab_id(), full_page: false }, false)
            .await
            .inspect_err(|e| { self.telemetry.lock().record("capture_screenshot", "screenshot", started, false, Some(e.to_string())); })?;
        let raw_b64 = out
            .data
            .as_ref()
            .and_then(|d| d.get("png_base64").or_else(|| d.get("data_base64")).or_else(|| d.get("image_base64")).and_then(Value::as_str))
            .ok_or_else(|| BotBrowserError::Cdp("extension screenshot result missing png_base64".into()))?;
        let stripped = raw_b64.trim().strip_prefix("data:image/png;base64,").unwrap_or(raw_b64.trim());
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(stripped)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid base64 screenshot: {e}")))?;
        self.telemetry.lock().record("capture_screenshot", "screenshot", started, true, None);
        Ok(bytes)
    }

    async fn export_cookies(&self, _domain_filter: Option<&str>) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        Err(BotBrowserError::Unsupported("cookie export is disabled on ChromeExtension backend".into()))
    }

    async fn import_cookies(&self, _cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        Err(BotBrowserError::Unsupported("cookie import is disabled on ChromeExtension backend".into()))
    }

    async fn dispatch_pointer_event(&self, event: PointerInputEvent) -> Result<(), BotBrowserError> {
        match event.kind {
            PointerEventKind::Down if event.button == PointerButton::Right => {
                self.dispatch(
                    "pointer_right_click",
                    ExtBrowserCommand::RightClick { tab_id: self.tab_id(), target: ExtTarget::Point { x: event.x, y: event.y } },
                    false,
                )
                .await?;
            }
            PointerEventKind::Down if event.button == PointerButton::Left && event.click_count >= 2 => {
                self.dispatch(
                    "pointer_dblclick",
                    ExtBrowserCommand::DblClick { tab_id: self.tab_id(), target: ExtTarget::Point { x: event.x, y: event.y } },
                    false,
                )
                .await?;
            }
            PointerEventKind::Down if event.button == PointerButton::Left => {
                self.dispatch("pointer_click", ExtBrowserCommand::Click { tab_id: self.tab_id(), target: ExtTarget::Point { x: event.x, y: event.y } }, false).await?;
            }
            PointerEventKind::Wheel => {
                self.dispatch("pointer_wheel", ExtBrowserCommand::Scroll { tab_id: self.tab_id(), delta_x: event.delta_x, delta_y: event.delta_y }, false).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError> {
        let should_press = match event.kind {
            KeyEventKind::RawKeyDown | KeyEventKind::KeyDown => !event.key.is_empty(),
            KeyEventKind::Char => {
                event.key == "Unidentified"
                    || event
                        .text
                        .as_deref()
                        .is_some_and(|t| !t.is_empty() && (!t.is_ascii() || t.chars().count() > 1))
            }
            KeyEventKind::KeyUp => false,
        };
        if !should_press {
            return Ok(());
        }
        let raw_key = if event.kind == KeyEventKind::Char {
            event.text.as_deref().unwrap_or(&event.key)
        } else {
            event.key.as_str()
        };
        if raw_key.is_empty() {
            return Ok(());
        }
        let wire_key = match crate::backend::resolve_key_chord(raw_key, event.modifiers) {
            Ok(spec) => crate::backend::format_key_chord_with_modifiers(&spec),
            Err(_) => raw_key.to_string(),
        };
        self.dispatch("key_event", ExtBrowserCommand::Press { tab_id: self.tab_id(), key: wire_key }, false).await?;
        Ok(())
    }

    fn performance_metrics(&self) -> BrowserPerformanceMetrics { self.telemetry.lock().snapshot() }

    async fn health_report(&self) -> BrowserHealthReport {
        match self.dispatch("health", ExtBrowserCommand::Health, false).await {
            Ok(out) => {
                let mut r = BrowserHealthReport::healthy_minimal(BrowserBackendKind::ChromeExtension, out.facts.sanitized_url, out.facts.title);
                if let Some(d) = out.facts.dialog_blocked {
                    r.healthy = false;
                    r.state = BrowserHealthState::DialogBlocked;
                    r.blocking_dialog = Some(format!("{}: {}", d.dialog_type, d.message));
                    r.summary = "Chrome tab is blocked by a JavaScript dialog.".into();
                }
                r
            }
            Err(err) => {
                let mut r = BrowserHealthReport::healthy_minimal(BrowserBackendKind::ChromeExtension, self.last_known_url.read().clone(), self.last_known_title.read().clone());
                r.healthy = false;
                r.state = BrowserHealthState::EngineDisconnected;
                r.load_error = Some(err.to_string());
                r.summary = format!("Chrome extension bridge disconnected: {err}");
                r
            }
        }
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        self.dispatch("close_tab", ExtBrowserCommand::CloseTab { tab_id: self.tab_id() }, false).await?;
        Ok(())
    }
}

fn find_snapshot_node_for_locator<'a>(
    snapshot: &'a BrowserSnapshot,
    locator: &SemanticLocator,
) -> Option<&'a DomNodeSnapshot> {
    let norm_ref = locator
        .ref_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::ref_registry::normalize_public_ref_id);
    for node in &snapshot.interactive_elements {
        if let Some(ref want_ref) = norm_ref {
            if node.ref_id == *want_ref
                || crate::ref_registry::normalize_public_ref_id(&node.ref_id) == *want_ref
            {
                return Some(node);
            }
        }
        if let Some(tid) = locator.test_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if node.test_id.as_deref() == Some(tid) {
                return Some(node);
            }
        }
        if let Some(aria) = locator.aria_label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if node.aria_label.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(aria)) {
                return Some(node);
            }
        }
        if let Some(nm) = locator.name_attr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if node.name.as_deref() == Some(nm) {
                return Some(node);
            }
        }
        if let Some(css) = locator.css_selector.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if node.selector == css {
                return Some(node);
            }
        }
        if let Some(txt) = locator.text_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let role_ok = locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none_or(|r| {
                node.role.as_deref().is_some_and(|nr| nr.eq_ignore_ascii_case(r))
                    || node.tag.eq_ignore_ascii_case(r)
            });
            if role_ok && node.text.to_ascii_lowercase().contains(&txt.to_ascii_lowercase()) {
                return Some(node);
            }
        } else if let Some(role) = locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if node.role.as_deref().is_some_and(|nr| nr.eq_ignore_ascii_case(role)) {
                return Some(node);
            }
        }
    }
    None
}

fn semantic_locator_to_target(locator: &SemanticLocator) -> Result<ExtTarget, BotBrowserError> {
    if let Some(r) = locator.ref_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let stripped = r.split("@rev=").next().unwrap_or(r).trim();
        let norm = if stripped.starts_with('@') || stripped.chars().all(|c| c.is_ascii_digit()) {
            crate::ref_registry::normalize_public_ref_id(stripped)
        } else {
            stripped.to_string()
        };
        return Ok(ExtTarget::Ref { r#ref: norm });
    }
    // Preserve high-specificity CSS targets (`test_id`, `aria_label`, `name_attr`, `css_selector`)
    // before falling back to `text_anchor` (so `role + text_anchor` never collapses to bare `[role="..."]`).
    if let Some(tid) = locator.test_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Css {
            css: format!(r#"[data-testid="{}"]"#, tid.replace('\\', "\\\\").replace('"', "\\\"")),
        });
    }
    if let Some(aria) = locator.aria_label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Css {
            css: format!(r#"[aria-label="{}"]"#, aria.replace('\\', "\\\\").replace('"', "\\\"")),
        });
    }
    if let Some(nm) = locator.name_attr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Css {
            css: format!(r#"[name="{}"]"#, nm.replace('\\', "\\\\").replace('"', "\\\"")),
        });
    }
    if let Some(css) = locator.css_selector.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Css { css: css.to_string() });
    }
    if let Some(t) = locator.text_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Text { text: t.into() });
    }
    if let Some(role) = locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ExtTarget::Css {
            css: format!(r#"[role="{}"]"#, role.replace('\\', "\\\\").replace('"', "\\\"")),
        });
    }
    Err(BotBrowserError::LocatorNotFound("empty semantic locator".into()))
}

fn map_outcome_error(outcome: &ExtCommandOutcome) -> BotBrowserError {
    let code = outcome.error_code.as_deref().unwrap_or("extension_error").trim();
    let msg = outcome.error_message.as_deref().unwrap_or("Chrome extension command failed").to_string();
    match code {
        "user_denied" | "approval_denied" => BotBrowserError::ApprovalDenied(msg),
        "origin_denied" | "origin_blocked" | "restricted_url" | "ssrf_blocked" | "policy_denied" => {
            BotBrowserError::OriginDenied { code: code.into(), reason: msg }
        }
        "permission_denied" | "policy_disabled" | "sharing_disabled" | "policy_read_only" => {
            BotBrowserError::PermissionDenied(msg)
        }
        "locator_not_found" | "element_not_found" => BotBrowserError::LocatorNotFound(msg),
        "dialog_blocked" => {
            let (dialog_type, message) = outcome
                .facts
                .dialog_blocked
                .as_ref()
                .map(|d| (d.dialog_type.clone(), d.message.clone()))
                .unwrap_or_else(|| ("dialog".to_string(), msg));
            BotBrowserError::DialogBlocked { dialog_type, message }
        }
        "unsupported" | "unsupported_op" => BotBrowserError::Unsupported(msg),
        "cancelled" | "emergency_stop" => BotBrowserError::ControlCancelled(msg),
        _ => BotBrowserError::Cdp(format!("{code}: {msg}")),
    }
}

fn parse_extension_snapshot(outcome: &ExtCommandOutcome) -> BrowserSnapshot {
    let mut snap = outcome
        .data
        .as_ref()
        .map(|d| serde_json::from_value::<BrowserSnapshot>(d.clone()).unwrap_or_else(|_| parse_loose_snapshot(d)))
        .unwrap_or_default();
    if !outcome.facts.sanitized_url.is_empty() { snap.url = outcome.facts.sanitized_url.clone(); }
    if let Some(origin) = &outcome.facts.true_origin { snap.origin = origin.clone(); }
    if !outcome.facts.title.is_empty() { snap.title = outcome.facts.title.clone(); }
    if let Some(dialog) = &outcome.facts.dialog_blocked {
        snap.active_dialog = Some(format!("{}: {}", dialog.dialog_type, dialog.message));
    }
    for node in &mut snap.interactive_elements {
        if node.is_password || node.input_type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("password")) {
            node.is_password = true;
            if node.value.take().is_some() { snap.redacted_field_count = snap.redacted_field_count.saturating_add(1); }
        }
    }
    snap
}

fn str_field(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_str)).map(ToString::to_string)
}

fn parse_loose_rect(val: &Value) -> Option<ElementRect> {
    if let Ok(rect) = serde_json::from_value::<ElementRect>(val.clone()) {
        return Some(rect);
    }
    Some(ElementRect {
        x: val.get("x").and_then(Value::as_f64)?,
        y: val.get("y").and_then(Value::as_f64)?,
        width: val.get("width").or_else(|| val.get("w")).and_then(Value::as_f64)?,
        height: val.get("height").or_else(|| val.get("h")).and_then(Value::as_f64)?,
        device_pixel_ratio: val.get("device_pixel_ratio").or_else(|| val.get("dpr")).and_then(Value::as_f64).unwrap_or(1.0),
    })
}

fn parse_loose_snapshot(data: &Value) -> BrowserSnapshot {
    let elements = data
        .get("interactive_elements")
        .or_else(|| data.get("elements"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| DomNodeSnapshot {
                    ref_id: str_field(item, &["ref_id", "ref"]).unwrap_or_default(),
                    tag: str_field(item, &["tag"]).unwrap_or_else(|| "div".into()),
                    input_type: str_field(item, &["input_type", "type"]),
                    name: str_field(item, &["name"]),
                    id: str_field(item, &["id"]),
                    aria_label: str_field(item, &["aria_label"]),
                    placeholder: str_field(item, &["placeholder"]),
                    test_id: str_field(item, &["test_id"]),
                    role: str_field(item, &["role"]),
                    text: str_field(item, &["text"]).unwrap_or_default(),
                    value: str_field(item, &["value"]),
                    is_password: item.get("is_password").and_then(Value::as_bool).unwrap_or(false),
                    selector: str_field(item, &["selector"]).unwrap_or_default(),
                    frame_origin: str_field(item, &["frame_origin"]),
                    rect: item.get("rect").and_then(parse_loose_rect),
                    ..DomNodeSnapshot::default()
                })
                .collect()
        })
        .unwrap_or_default();
    BrowserSnapshot {
        url: str_field(data, &["url"]).unwrap_or_default(),
        origin: str_field(data, &["origin"]).unwrap_or_default(),
        title: str_field(data, &["title"]).unwrap_or_default(),
        text_excerpt: str_field(data, &["text_excerpt", "text"]).unwrap_or_default(),
        interactive_elements: elements,
        ..BrowserSnapshot::default()
    }
}
