//! Unified `ExtensionHub` managing authenticated Chrome extension sessions, sanitized tab
//! presence (75s TTL), bounded RPC command dispatch, `only_requester` multi-user group isolation,
//! bidirectional value-bound approval sync, policy sync, and emergency stop.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::extension_protocol::{
    EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS, EXTENSION_DEFAULT_POLICY,
    EXTENSION_DEFAULT_PRESENCE_TTL_MS, EXTENSION_MAX_PRESENCE_TABS, ExtApprovalDecision,
    ExtApprovalKind, ExtBrowserCommand, ExtResultFacts, ExtTabInfo, ExtWireFrame, NamespacedTabId,
    device_hash6, member_hash8,
};
use crate::types::{BotBrowserError, NormalizedOrigin};

const MAX_PENDING_APPROVALS_PER_MEMBER: usize = 64;

#[derive(Debug, Clone)]
pub struct ExtensionHubConfig {
    pub presence_ttl: Duration,
    pub default_command_timeout: Duration,
    pub outbound_channel_capacity: usize,
    pub event_channel_capacity: usize,
    pub max_pending_commands_per_session: usize,
}

impl Default for ExtensionHubConfig {
    fn default() -> Self {
        Self {
            presence_ttl: Duration::from_millis(EXTENSION_DEFAULT_PRESENCE_TTL_MS),
            default_command_timeout: Duration::from_millis(EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS),
            outbound_channel_capacity: 128,
            event_channel_capacity: 256,
            max_pending_commands_per_session: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionSessionRegistration {
    pub member_id: String,
    pub device_id: String,
    pub extension_id: String,
    pub extension_version: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSessionSummary {
    pub session_id: String,
    pub member_id: String,
    pub member_hash: String,
    pub device_id: String,
    pub device_hash: String,
    pub extension_id: String,
    pub extension_version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub connected_at_ms: i64,
    pub last_seen_ms: i64,
    pub share_enabled: bool,
    pub presence_fresh: bool,
    pub shared_tab_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespacedExtTab {
    pub namespaced_tab_id: String,
    pub session_id: String,
    pub member_id: String,
    pub device_id: String,
    pub device_hash: String,
    pub extension_id: String,
    pub tab: ExtTabInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingExtApproval {
    pub approval_id: String,
    pub session_id: String,
    pub member_id: String,
    pub kind: ExtApprovalKind,
    pub origin: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<u64>,
    pub summary: String,
    pub args_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtPolicyState {
    pub default_policy: String,
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    #[serde(default)]
    pub blocked_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_enabled: Option<bool>,
    pub revision: u64,
}

impl Default for ExtPolicyState {
    fn default() -> Self {
        Self {
            default_policy: EXTENSION_DEFAULT_POLICY.to_string(),
            allowed_origins: Vec::new(),
            blocked_origins: Vec::new(),
            share_enabled: None,
            revision: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtCommandOutcome {
    pub request_id: String,
    pub session_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub facts: ExtResultFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMemberStatus {
    pub member_id: String,
    pub connected: bool,
    pub sessions: Vec<ExtensionSessionSummary>,
    pub shared_tabs: Vec<NamespacedExtTab>,
    pub policy: ExtPolicyState,
    pub pending_approvals: Vec<PendingExtApproval>,
}

#[derive(Debug, Clone)]
pub enum ExtensionHubEvent {
    SessionConnected(ExtensionSessionSummary),
    SessionDisconnected { session_id: String, member_id: String, device_id: String },
    PresenceUpdated { session_id: String, member_id: String, share_enabled: bool, shared_tab_count: usize },
    ApprovalRequested(PendingExtApproval),
    ApprovalResolved {
        approval_id: String,
        member_id: String,
        kind: ExtApprovalKind,
        decision: ExtApprovalDecision,
        resolved_by: Option<String>,
        note: Option<String>,
    },
    PolicySynced { member_id: String, policy: ExtPolicyState },
    EmergencyStop { member_id: String, reason: String, initiated_by: Option<String>, affected_sessions: usize },
}

/// Returns `Some(member_id)` ONLY if `requesters` contains exactly ONE unique non-empty ID.
/// Multi-requester group turns always get `None` so personal Chrome tabs are never exposed.
pub fn only_requester(requesters: &[String]) -> Option<&str> {
    let mut single: Option<&str> = None;
    for raw in requesters {
        let trimmed = raw.trim();
        if trimmed.is_empty() { continue; }
        match single {
            None => single = Some(trimmed),
            Some(existing) if existing == trimmed => {}
            Some(_) => return None,
        }
    }
    single
}

struct SessionEntry {
    session_id: String,
    member_id: String,
    member_hash: String,
    device_id: String,
    device_hash: String,
    extension_id: String,
    extension_version: String,
    capabilities: Vec<String>,
    connected_at_ms: i64,
    last_seen_ms: i64,
    outbound_tx: mpsc::Sender<ExtWireFrame>,
    share_enabled: bool,
    tabs: Vec<ExtTabInfo>,
    active_tab_id: Option<u64>,
    presence_updated_at: Option<Instant>,
}

impl SessionEntry {
    fn is_presence_fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.presence_updated_at.is_some_and(|ts| now.saturating_duration_since(ts) <= ttl)
    }

    fn summary(&self, now: Instant, ttl: Duration) -> ExtensionSessionSummary {
        let fresh = self.is_presence_fresh(now, ttl);
        let active = fresh && self.share_enabled;
        ExtensionSessionSummary {
            session_id: self.session_id.clone(),
            member_id: self.member_id.clone(),
            member_hash: self.member_hash.clone(),
            device_id: self.device_id.clone(),
            device_hash: self.device_hash.clone(),
            extension_id: self.extension_id.clone(),
            extension_version: self.extension_version.clone(),
            capabilities: self.capabilities.clone(),
            connected_at_ms: self.connected_at_ms,
            last_seen_ms: self.last_seen_ms,
            share_enabled: self.share_enabled,
            presence_fresh: fresh,
            shared_tab_count: if active { self.tabs.len() } else { 0 },
            active_tab_id: if active { self.active_tab_id } else { None },
        }
    }
}

struct PendingCommandEntry {
    session_id: String,
    member_id: String,
    tx: oneshot::Sender<Result<ExtCommandOutcome, BotBrowserError>>,
}

struct HubInner {
    sessions: HashMap<String, SessionEntry>,
    pending_commands: HashMap<String, PendingCommandEntry>,
    pending_approvals: HashMap<String, PendingExtApproval>,
    policies: HashMap<String, ExtPolicyState>,
}

impl HubInner {
    fn session_mut(&mut self, sid: &str) -> Result<&mut SessionEntry, BotBrowserError> {
        self.sessions.get_mut(sid).ok_or_else(|| BotBrowserError::Cdp(format!("unknown extension session '{sid}'")))
    }

    fn touch_member_id(&mut self, sid: &str, now_ms: i64) -> Result<String, BotBrowserError> {
        let s = self.session_mut(sid)?;
        s.last_seen_ms = now_ms;
        Ok(s.member_id.clone())
    }

    fn member_senders(&self, member_id: &str, exclude: Option<&str>) -> Vec<mpsc::Sender<ExtWireFrame>> {
        self.sessions
            .values()
            .filter(|s| s.member_id == member_id && exclude.is_none_or(|ex| s.session_id != ex))
            .map(|s| s.outbound_tx.clone())
            .collect()
    }

    fn collect_member_tabs(&self, member_id: &str, now: Instant, ttl: Duration) -> Vec<NamespacedExtTab> {
        let mut out = Vec::new();
        for s in self.sessions.values().filter(|s| s.member_id == member_id && s.share_enabled && s.is_presence_fresh(now, ttl)) {
            for tab in &s.tabs {
                let ntid = NamespacedTabId { member_hash: s.member_hash.clone(), device_hash: s.device_hash.clone(), tab_id: tab.tab_id };
                out.push(NamespacedExtTab {
                    namespaced_tab_id: ntid.format_id(),
                    session_id: s.session_id.clone(),
                    member_id: s.member_id.clone(),
                    device_id: s.device_id.clone(),
                    device_hash: s.device_hash.clone(),
                    extension_id: s.extension_id.clone(),
                    tab: tab.clone(),
                });
            }
        }
        out.sort_by(|a, b| a.namespaced_tab_id.cmp(&b.namespaced_tab_id));
        out
    }

    fn drain_pending_commands<F: Fn(&PendingCommandEntry) -> bool>(&mut self, pred: F) -> Vec<oneshot::Sender<Result<ExtCommandOutcome, BotBrowserError>>> {
        let keys: Vec<String> = self.pending_commands.iter().filter(|(_, e)| pred(e)).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| self.pending_commands.remove(&k).map(|e| e.tx)).collect()
    }
}

/// Thread-safe registry and router for connected Chrome extension bridge sessions.
pub struct ExtensionHub {
    config: ExtensionHubConfig,
    inner: RwLock<HubInner>,
    events: broadcast::Sender<ExtensionHubEvent>,
}

impl std::fmt::Debug for ExtensionHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.inner.read();
        f.debug_struct("ExtensionHub")
            .field("active_sessions", &g.sessions.len())
            .field("pending_commands", &g.pending_commands.len())
            .field("pending_approvals", &g.pending_approvals.len())
            .finish()
    }
}

impl Default for ExtensionHub {
    fn default() -> Self { Self::new() }
}

impl ExtensionHub {
    pub fn new() -> Self { Self::with_config(ExtensionHubConfig::default()) }

    pub fn with_config(config: ExtensionHubConfig) -> Self {
        let (events, _) = broadcast::channel(config.event_channel_capacity.max(16));
        Self {
            config,
            inner: RwLock::new(HubInner {
                sessions: HashMap::new(),
                pending_commands: HashMap::new(),
                pending_approvals: HashMap::new(),
                policies: HashMap::new(),
            }),
            events,
        }
    }

    pub fn only_requester(requesters: &[String]) -> Option<&str> { only_requester(requesters) }
    pub fn config(&self) -> &ExtensionHubConfig { &self.config }
    pub fn subscribe_events(&self) -> broadcast::Receiver<ExtensionHubEvent> { self.events.subscribe() }
    pub fn active_session_count(&self) -> usize { self.inner.read().sessions.len() }

    pub fn register_session(&self, reg: ExtensionSessionRegistration) -> (String, mpsc::Receiver<ExtWireFrame>) {
        let session_id = format!("extsess-{}", Uuid::new_v4().simple());
        let (tx, rx) = mpsc::channel(self.config.outbound_channel_capacity.max(8));
        let now_ms = Utc::now().timestamp_millis();
        let entry = SessionEntry {
            session_id: session_id.clone(),
            member_hash: member_hash8(&reg.member_id),
            device_hash: device_hash6(&reg.device_id),
            member_id: reg.member_id.clone(),
            device_id: reg.device_id,
            extension_id: reg.extension_id,
            extension_version: reg.extension_version,
            capabilities: reg.capabilities,
            connected_at_ms: now_ms,
            last_seen_ms: now_ms,
            outbound_tx: tx.clone(),
            share_enabled: false,
            tabs: Vec::new(),
            active_tab_id: None,
            presence_updated_at: None,
        };
        let summary = entry.summary(Instant::now(), self.config.presence_ttl);
        let init_pol = {
            let mut g = self.inner.write();
            g.sessions.insert(session_id.clone(), entry);
            g.policies.get(&reg.member_id).filter(|p| p.revision > 0).cloned()
        };
        if let Some(p) = init_pol { send_control_frame_reliable(&tx, policy_to_frame(&p)); }
        let _ = self.events.send(ExtensionHubEvent::SessionConnected(summary));
        (session_id, rx)
    }

    pub fn unregister_session(&self, session_id: &str) -> bool {
        let (removed, senders) = {
            let mut g = self.inner.write();
            let Some(session) = g.sessions.remove(session_id) else { return false; };
            let senders = g.drain_pending_commands(|e| e.session_id == session_id);
            g.pending_approvals.retain(|_, a| a.session_id != session_id);
            (session, senders)
        };
        for tx in senders {
            let _ = tx.send(Err(BotBrowserError::Cdp(format!("extension session '{session_id}' disconnected"))));
        }
        let _ = self.events.send(ExtensionHubEvent::SessionDisconnected {
            session_id: removed.session_id, member_id: removed.member_id, device_id: removed.device_id,
        });
        true
    }

    pub fn disconnect_member_sessions(&self, member_id: &str) -> usize {
        let sids: Vec<String> = self.inner.read().sessions.values().filter(|s| s.member_id == member_id).map(|s| s.session_id.clone()).collect();
        sids.into_iter().filter(|sid| self.unregister_session(sid)).count()
    }

    /// Processes an inbound [`ExtWireFrame`] from an authenticated extension session.
    pub fn handle_incoming_frame(&self, session_id: &str, frame: ExtWireFrame) -> Result<(), BotBrowserError> {
        let now_ms = Utc::now().timestamp_millis();
        match frame {
            ExtWireFrame::Ping { timestamp_ms } => {
                let tx = {
                    let mut g = self.inner.write();
                    let s = g.session_mut(session_id)?;
                    s.last_seen_ms = now_ms;
                    s.outbound_tx.clone()
                };
                let _ = tx.try_send(ExtWireFrame::Pong { timestamp_ms });
                Ok(())
            }
            ExtWireFrame::Pong { .. } => {
                self.inner.write().session_mut(session_id)?.last_seen_ms = now_ms;
                Ok(())
            }
            ExtWireFrame::Presence { share_enabled, tabs, active_tab_id, .. } => {
                let clean: Vec<ExtTabInfo> = if share_enabled {
                    tabs.iter().filter_map(ExtTabInfo::sanitized).take(EXTENSION_MAX_PRESENCE_TABS).collect()
                } else { Vec::new() };
                let count = clean.len();
                let member_id = {
                    let mut g = self.inner.write();
                    let s = g.session_mut(session_id)?;
                    s.last_seen_ms = now_ms;
                    s.share_enabled = share_enabled;
                    s.tabs = clean;
                    s.active_tab_id = if share_enabled { active_tab_id } else { None };
                    s.presence_updated_at = Some(Instant::now());
                    s.member_id.clone()
                };
                let _ = self.events.send(ExtensionHubEvent::PresenceUpdated {
                    session_id: session_id.into(), member_id, share_enabled, shared_tab_count: count,
                });
                Ok(())
            }
            ExtWireFrame::Result { request_id, ok, data, error_code, error_message, facts } => {
                let pending = {
                    let mut g = self.inner.write();
                    g.session_mut(session_id)?.last_seen_ms = now_ms;
                    if !g.pending_commands.get(&request_id).is_some_and(|p| p.session_id == session_id) {
                        return Ok(());
                    }
                    g.pending_commands.remove(&request_id)
                };
                if let Some(entry) = pending {
                    let _ = entry.tx.send(Ok(ExtCommandOutcome {
                        request_id, session_id: session_id.into(), ok, data, error_code, error_message, facts: facts.sanitized(),
                    }));
                }
                Ok(())
            }
            ExtWireFrame::ApprovalRequested {
                approval_id, kind, origin, host, tab_id, summary, args_hash, request_id, created_at_ms, expires_at_ms,
            } => {
                if approval_id.trim().is_empty() {
                    return Err(BotBrowserError::Cdp("approval_requested missing approval_id".into()));
                }
                let canonical = NormalizedOrigin::parse(&origin).map(|o| o.as_str().to_string()).unwrap_or_else(|_| origin.trim().into());
                let resolved_host = if host.trim().is_empty() {
                    NormalizedOrigin::parse(&canonical).map(|o| o.host().to_string()).unwrap_or_default()
                } else { host.trim().to_string() };
                let rec = {
                    let mut g = self.inner.write();
                    let member_id = g.touch_member_id(session_id, now_ms)?;
                    if g.pending_approvals.values().filter(|a| a.member_id == member_id).count() >= MAX_PENDING_APPROVALS_PER_MEMBER {
                        if let Some(oldest) = g.pending_approvals.values().filter(|a| a.member_id == member_id).min_by_key(|a| a.created_at_ms).map(|a| a.approval_id.clone()) {
                            g.pending_approvals.remove(&oldest);
                        }
                    }
                    let rec = PendingExtApproval {
                        approval_id: approval_id.clone(), session_id: session_id.into(), member_id, kind, origin: canonical,
                        host: resolved_host, tab_id, summary, args_hash, request_id,
                        created_at_ms: if created_at_ms > 0 { created_at_ms } else { now_ms }, expires_at_ms,
                    };
                    g.pending_approvals.insert(approval_id, rec.clone());
                    rec
                };
                let _ = self.events.send(ExtensionHubEvent::ApprovalRequested(rec));
                Ok(())
            }
            ExtWireFrame::ApprovalResolved { approval_id, decision, args_hash, resolved_by, note, resolved_at_ms } => {
                let (removed, siblings) = {
                    let mut g = self.inner.write();
                    let member_id = g.touch_member_id(session_id, now_ms)?;
                    let Some(existing) = g.pending_approvals.get(&approval_id) else { return Ok(()); };
                    if existing.member_id != member_id {
                        return Err(BotBrowserError::PermissionDenied("cross-member approval resolution denied".into()));
                    }
                    existing.kind.validate_decision(decision)?;
                    if args_hash.as_deref().is_some_and(|p| !existing.args_hash.is_empty() && !p.is_empty() && p != existing.args_hash) {
                        return Err(BotBrowserError::PermissionDenied("approval args_hash mismatch".into()));
                    }
                    let removed = g.pending_approvals.remove(&approval_id).ok_or_else(|| BotBrowserError::CardNotFound(approval_id.clone()))?;
                    if decision == ExtApprovalDecision::Always && removed.kind == ExtApprovalKind::Site {
                        add_allowed_origin_locked(&mut g, &member_id, &removed.origin);
                    }
                    (removed, g.member_senders(&member_id, Some(session_id)))
                };
                let fwd = ExtWireFrame::ApprovalResolved {
                    approval_id: removed.approval_id.clone(), decision,
                    args_hash: if removed.args_hash.is_empty() { args_hash } else { Some(removed.args_hash.clone()) },
                    resolved_by: resolved_by.clone(), note: note.clone(),
                    resolved_at_ms: if resolved_at_ms > 0 { resolved_at_ms } else { now_ms },
                };
                broadcast_control_frames(&siblings, fwd);
                let _ = self.events.send(ExtensionHubEvent::ApprovalResolved {
                    approval_id: removed.approval_id, member_id: removed.member_id, kind: removed.kind, decision, resolved_by, note,
                });
                Ok(())
            }
            ExtWireFrame::PolicySync { default_policy, allowed_origins, blocked_origins, share_enabled, revision } => {
                let (member_id, policy, targets) = {
                    let mut g = self.inner.write();
                    let member_id = g.touch_member_id(session_id, now_ms)?;
                    let cur = g.policies.entry(member_id.clone()).or_default();
                    let inbound_sanitized = sanitize_policy_state(
                        &default_policy,
                        allowed_origins,
                        blocked_origins,
                        share_enabled,
                        revision,
                    );
                    let (next, weakened_attempt) = merge_inbound_extension_policy(cur, &inbound_sanitized);
                    *cur = next.clone();
                    // If the extension attempted to weaken host blocklists/default_policy, echo the
                    // authoritative host policy back to the sender as well as sibling sessions.
                    let exclude = (!weakened_attempt).then_some(session_id);
                    let targets = g.member_senders(&member_id, exclude);
                    (member_id, next, targets)
                };
                broadcast_control_frames(&targets, policy_to_frame(&policy));
                let _ = self.events.send(ExtensionHubEvent::PolicySynced { member_id, policy });
                Ok(())
            }
            ExtWireFrame::EmergencyStop { reason, initiated_by, .. } => {
                let member_id = self.inner.write().touch_member_id(session_id, now_ms)?;
                let msg = if reason.trim().is_empty() { "emergency stop triggered by browser extension".into() } else { reason };
                self.cancel_member_and_broadcast_stop(&member_id, msg, initiated_by.or_else(|| Some(format!("extension:{session_id}"))), Some(session_id));
                Ok(())
            }
            _ => Err(BotBrowserError::PermissionDenied("unexpected handshake or host-only frame from extension".into())),
        }
    }

    pub fn list_shared_tabs_for_member(&self, member_id: &str) -> Vec<NamespacedExtTab> {
        self.inner.read().collect_member_tabs(member_id, Instant::now(), self.config.presence_ttl)
    }

    pub fn list_shared_tabs_for_requesters(&self, requesters: &[String]) -> Vec<NamespacedExtTab> {
        only_requester(requesters).map(|m| self.list_shared_tabs_for_member(m)).unwrap_or_default()
    }

    pub fn resolve_namespaced_tab(&self, member_id: &str, namespaced_tab_id: &str) -> Result<(String, u64), BotBrowserError> {
        let parsed = NamespacedTabId::parse(namespaced_tab_id)
            .ok_or_else(|| BotBrowserError::InvalidOrigin(format!("invalid Chrome tab id '{namespaced_tab_id}'")))?;
        if parsed.member_hash != member_hash8(member_id) {
            return Err(BotBrowserError::PermissionDenied(format!("tab '{namespaced_tab_id}' does not belong to requester")));
        }
        let g = self.inner.read();
        let s = g.sessions.values().filter(|s| s.member_id == member_id && s.device_hash == parsed.device_hash).max_by_key(|s| s.last_seen_ms)
            .ok_or_else(|| BotBrowserError::Cdp(format!("no connected Chrome extension for device '{}'", parsed.device_hash)))?;
        Ok((s.session_id.clone(), parsed.tab_id))
    }

    pub fn member_status(&self, member_id: &str) -> ExtensionMemberStatus {
        let now = Instant::now();
        let g = self.inner.read();
        let mut sessions: Vec<_> = g.sessions.values().filter(|s| s.member_id == member_id).map(|s| s.summary(now, self.config.presence_ttl)).collect();
        sessions.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms));
        let shared_tabs = g.collect_member_tabs(member_id, now, self.config.presence_ttl);
        let policy = g.policies.get(member_id).cloned().unwrap_or_default();
        let mut pending_approvals: Vec<_> = g.pending_approvals.values().filter(|a| a.member_id == member_id).cloned().collect();
        pending_approvals.sort_by_key(|a| a.created_at_ms);
        ExtensionMemberStatus { member_id: member_id.into(), connected: !sessions.is_empty(), sessions, shared_tabs, policy, pending_approvals }
    }

    pub fn list_pending_approvals(&self, member_id: &str) -> Vec<PendingExtApproval> {
        let mut items: Vec<_> = self.inner.read().pending_approvals.values().filter(|a| a.member_id == member_id).cloned().collect();
        items.sort_by_key(|a| a.created_at_ms);
        items
    }

    pub fn policy_for_member(&self, member_id: &str) -> ExtPolicyState {
        self.inner.read().policies.get(member_id).cloned().unwrap_or_default()
    }

    pub async fn execute_command(
        &self,
        member_id: &str,
        session_id: Option<&str>,
        command: ExtBrowserCommand,
        timeout_override: Option<Duration>,
    ) -> Result<ExtCommandOutcome, BotBrowserError> {
        let timeout = timeout_override.unwrap_or(self.config.default_command_timeout);
        let op = command.op_name();
        let request_id = format!("extreq-{}", Uuid::new_v4().simple());

        let (target_sid, outbound_tx, rx) = {
            let mut g = self.inner.write();
            let chosen = if let Some(sid) = session_id {
                let s = g.sessions.get(sid).ok_or_else(|| BotBrowserError::Cdp(format!("extension session '{sid}' not connected")))?;
                if s.member_id != member_id {
                    return Err(BotBrowserError::PermissionDenied("session does not belong to member".into()));
                }
                (s.session_id.clone(), s.outbound_tx.clone())
            } else {
                let s = g.sessions.values().filter(|s| s.member_id == member_id).max_by_key(|s| (s.share_enabled, s.last_seen_ms))
                    .ok_or_else(|| BotBrowserError::Cdp(format!("no connected Chrome extension for '{member_id}'")))?;
                (s.session_id.clone(), s.outbound_tx.clone())
            };
            if g.pending_commands.values().filter(|p| p.session_id == chosen.0).count() >= self.config.max_pending_commands_per_session {
                return Err(BotBrowserError::Cdp(format!("extension session '{}' exceeded max in-flight commands", chosen.0)));
            }
            let (tx, rx) = oneshot::channel();
            g.pending_commands.insert(request_id.clone(), PendingCommandEntry { session_id: chosen.0.clone(), member_id: member_id.into(), tx });
            (chosen.0, chosen.1, rx)
        };

        let frame = ExtWireFrame::Command {
            request_id: request_id.clone(),
            command,
            timeout_ms: Some(timeout.as_millis().min(u64::MAX as u128) as u64),
            requester_id: Some(member_id.into()),
            task_id: None,
        };
        if let Err(err) = outbound_tx.try_send(frame) {
            self.inner.write().pending_commands.remove(&request_id);
            return Err(BotBrowserError::Cdp(format!("failed to send '{op}' to '{target_sid}': {err}")));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                self.inner.write().pending_commands.remove(&request_id);
                Err(BotBrowserError::Cdp(format!("command '{op}' aborted: session '{target_sid}' closed")))
            }
            Err(_) => {
                self.inner.write().pending_commands.remove(&request_id);
                Err(BotBrowserError::SidecarTimeout { method: format!("extension.{op}"), timeout_ms: timeout.as_millis() as u64 })
            }
        }
    }

    pub async fn execute_on_namespaced_tab(
        &self,
        member_id: &str,
        namespaced_tab_id: &str,
        command: ExtBrowserCommand,
        timeout_override: Option<Duration>,
    ) -> Result<ExtCommandOutcome, BotBrowserError> {
        let (sid, resolved_tid) = self.resolve_namespaced_tab(member_id, namespaced_tab_id)?;
        if command.tab_id().is_some_and(|tid| tid != resolved_tid) {
            return Err(BotBrowserError::PermissionDenied("command tab_id mismatches namespaced tab".into()));
        }
        self.execute_command(member_id, Some(&sid), command, timeout_override).await
    }

    pub async fn execute_command_for_requesters(
        &self,
        requesters: &[String],
        namespaced_tab_id: Option<&str>,
        command: ExtBrowserCommand,
        timeout_override: Option<Duration>,
    ) -> Result<ExtCommandOutcome, BotBrowserError> {
        let member_id = only_requester(requesters)
            .ok_or_else(|| BotBrowserError::PermissionDenied("personal Chrome extension access requires a single requester".into()))?;
        match namespaced_tab_id {
            Some(ntid) => self.execute_on_namespaced_tab(member_id, ntid, command, timeout_override).await,
            None => self.execute_command(member_id, None, command, timeout_override).await,
        }
    }

    /// Resolves a pending approval atomically; strictly rejects `"always"` on sensitive kinds.
    pub fn resolve_approval(
        &self,
        member_id: &str,
        approval_id: &str,
        decision: ExtApprovalDecision,
        resolved_by: Option<String>,
        note: Option<String>,
    ) -> Result<PendingExtApproval, BotBrowserError> {
        let now_ms = Utc::now().timestamp_millis();
        let (removed, targets, maybe_policy) = {
            let mut g = self.inner.write();
            let existing = g.pending_approvals.get(approval_id)
                .ok_or_else(|| BotBrowserError::CardNotFound(format!("approval '{approval_id}' not found")))?;
            if existing.member_id != member_id {
                return Err(BotBrowserError::PermissionDenied("cross-member approval resolution denied".into()));
            }
            existing.kind.validate_decision(decision)?;
            let removed = g.pending_approvals.remove(approval_id).ok_or_else(|| BotBrowserError::CardNotFound(approval_id.into()))?;
            let maybe_policy = (decision == ExtApprovalDecision::Always && removed.kind == ExtApprovalKind::Site)
                .then(|| add_allowed_origin_locked(&mut g, member_id, &removed.origin));
            (removed, g.member_senders(member_id, None), maybe_policy)
        };

        broadcast_control_frames(&targets, ExtWireFrame::ApprovalResolved {
            approval_id: removed.approval_id.clone(), decision,
            args_hash: (!removed.args_hash.is_empty()).then(|| removed.args_hash.clone()),
            resolved_by: resolved_by.clone(), note: note.clone(), resolved_at_ms: now_ms,
        });
        if let Some(policy) = maybe_policy {
            broadcast_control_frames(&targets, policy_to_frame(&policy));
            let _ = self.events.send(ExtensionHubEvent::PolicySynced { member_id: member_id.into(), policy });
        }
        let _ = self.events.send(ExtensionHubEvent::ApprovalResolved {
            approval_id: removed.approval_id.clone(), member_id: member_id.into(), kind: removed.kind, decision, resolved_by, note,
        });
        Ok(removed)
    }

    pub fn sync_policy(
        &self,
        member_id: &str,
        allowed_origins: Vec<String>,
        blocked_origins: Vec<String>,
        default_policy: Option<String>,
        share_enabled: Option<bool>,
    ) -> Result<ExtPolicyState, BotBrowserError> {
        let (policy, targets) = {
            let mut g = self.inner.write();
            let cur = g.policies.entry(member_id.into()).or_default();
            let next = sanitize_policy_state(
                default_policy.as_deref().unwrap_or(cur.default_policy.as_str()),
                allowed_origins, blocked_origins, share_enabled.or(cur.share_enabled), cur.revision.saturating_add(1),
            );
            *cur = next.clone();
            (next, g.member_senders(member_id, None))
        };
        broadcast_control_frames(&targets, policy_to_frame(&policy));
        let _ = self.events.send(ExtensionHubEvent::PolicySynced { member_id: member_id.into(), policy: policy.clone() });
        Ok(policy)
    }

    pub fn trigger_emergency_stop(&self, member_id: &str, reason: impl Into<String>, initiated_by: Option<String>) -> usize {
        self.cancel_member_and_broadcast_stop(member_id, reason.into(), initiated_by, None)
    }

    fn cancel_member_and_broadcast_stop(&self, member_id: &str, reason: String, initiated_by: Option<String>, exclude_sid: Option<&str>) -> usize {
        let now_ms = Utc::now().timestamp_millis();
        let (senders, targets, disabled_policy) = {
            let mut g = self.inner.write();
            let senders = g.drain_pending_commands(|e| e.member_id == member_id);
            g.pending_approvals.retain(|_, a| a.member_id != member_id);
            for s in g.sessions.values_mut().filter(|s| s.member_id == member_id) {
                s.share_enabled = false;
                s.tabs.clear();
                s.active_tab_id = None;
            }
            let pol = g.policies.entry(member_id.into()).or_default();
            pol.default_policy = "disabled".into();
            pol.share_enabled = Some(false);
            pol.revision = pol.revision.saturating_add(1);
            let disabled = pol.clone();
            (senders, g.member_senders(member_id, exclude_sid), disabled)
        };
        for tx in senders { let _ = tx.send(Err(BotBrowserError::ControlCancelled(reason.clone()))); }
        let affected = targets.len();
        broadcast_control_frames(&targets, ExtWireFrame::EmergencyStop { reason: reason.clone(), initiated_by: initiated_by.clone(), timestamp_ms: now_ms });
        broadcast_control_frames(&targets, policy_to_frame(&disabled_policy));
        let _ = self.events.send(ExtensionHubEvent::EmergencyStop { member_id: member_id.into(), reason, initiated_by, affected_sessions: affected });
        let _ = self.events.send(ExtensionHubEvent::PolicySynced { member_id: member_id.into(), policy: disabled_policy });
        affected
    }
}

/// Sends a critical control frame (`PolicySync`, `EmergencyStop`, `ApprovalResolved`) without
/// silently dropping it when the bounded outbound mpsc channel is temporarily full.
fn send_control_frame_reliable(tx: &mpsc::Sender<ExtWireFrame>, frame: ExtWireFrame) {
    match tx.try_send(frame) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Closed(_)) => {}
        Err(mpsc::error::TrySendError::Full(returned)) => {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let tx_owned = tx.clone();
                handle.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(5), tx_owned.send(returned)).await;
                });
            } else {
                // Non-Tokio synchronous fallback: spin briefly to yield to consumer thread.
                let mut pending = returned;
                for _ in 0..8 {
                    std::thread::yield_now();
                    match tx.try_send(pending) {
                        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => break,
                        Err(mpsc::error::TrySendError::Full(ret)) => pending = ret,
                    }
                }
            }
        }
    }
}

fn broadcast_control_frames(targets: &[mpsc::Sender<ExtWireFrame>], frame: ExtWireFrame) {
    for tx in targets {
        send_control_frame_reliable(tx, frame.clone());
    }
}

fn policy_strictness_rank(policy: &str) -> u8 {
    match policy.trim() {
        "allow_read_only" => 0,
        "ask_on_new_site" => 1,
        "ask_every_time" => 2,
        "deny_unknown" => 3,
        "disabled" => 4,
        _ => 1,
    }
}

/// Merges an inbound extension `PolicySync` with the authoritative host policy so an untrusted or
/// stale extension can NEVER weaken host `default_policy`, drop host `blocked_origins`, allow a
/// host-blocked origin, or re-enable sharing after a host-enforced `disabled`/EmergencyStop state.
///
/// Returns `(merged_policy, rejected_weakening_attempt)`.
fn merge_inbound_extension_policy(
    host_cur: &ExtPolicyState,
    inbound: &ExtPolicyState,
) -> (ExtPolicyState, bool) {
    let next_rev = host_cur.revision.max(inbound.revision).saturating_add(1);
    let mut weakened = false;

    let default_policy = if host_cur.revision > 0
        && policy_strictness_rank(&inbound.default_policy) < policy_strictness_rank(&host_cur.default_policy)
    {
        weakened = true;
        host_cur.default_policy.clone()
    } else {
        inbound.default_policy.clone()
    };

    let mut blocked_set: HashSet<String> = host_cur.blocked_origins.iter().cloned().collect();
    let host_blocked_count = blocked_set.len();
    for b in &inbound.blocked_origins {
        blocked_set.insert(b.clone());
    }
    if host_blocked_count > 0
        && host_cur
            .blocked_origins
            .iter()
            .any(|hb| !inbound.blocked_origins.contains(hb))
    {
        weakened = true;
    }
    let mut blocked_origins: Vec<String> = blocked_set.iter().cloned().collect();
    blocked_origins.sort();

    let allowed_origins = if default_policy == "disabled" {
        if !inbound.allowed_origins.is_empty() && inbound.allowed_origins != host_cur.allowed_origins {
            weakened = true;
        }
        host_cur
            .allowed_origins
            .iter()
            .filter(|a| !blocked_set.contains(*a))
            .cloned()
            .collect()
    } else {
        let mut allowed = Vec::new();
        for a in &inbound.allowed_origins {
            if blocked_set.contains(a) {
                weakened = true;
            } else {
                allowed.push(a.clone());
            }
        }
        allowed.sort();
        allowed.dedup();
        allowed
    };

    let share_enabled = if default_policy == "disabled" {
        if inbound.share_enabled == Some(true) {
            weakened = true;
        }
        Some(false)
    } else if host_cur.revision > 0 && host_cur.share_enabled == Some(false) && inbound.share_enabled == Some(true) {
        weakened = true;
        Some(false)
    } else {
        inbound.share_enabled.or(host_cur.share_enabled)
    };

    (
        ExtPolicyState {
            default_policy,
            allowed_origins,
            blocked_origins,
            share_enabled,
            revision: next_rev,
        },
        weakened,
    )
}

fn policy_to_frame(p: &ExtPolicyState) -> ExtWireFrame {
    ExtWireFrame::PolicySync {
        default_policy: p.default_policy.clone(), allowed_origins: p.allowed_origins.clone(),
        blocked_origins: p.blocked_origins.clone(), share_enabled: p.share_enabled, revision: p.revision,
    }
}

fn sanitize_policy_state(default_policy: &str, allowed_origins: Vec<String>, blocked_origins: Vec<String>, share_enabled: Option<bool>, revision: u64) -> ExtPolicyState {
    let trimmed = default_policy.trim();
    let safe_default = match trimmed {
        "ask_on_new_site" | "ask_every_time" | "allow_read_only" | "disabled" | "deny_unknown" => trimmed,
        _ => EXTENSION_DEFAULT_POLICY,
    };
    let safe_share = if safe_default == "disabled" { Some(false) } else { share_enabled };
    let blocked = normalize_origin_list(blocked_origins);
    let blocked_set: HashSet<&str> = blocked.iter().map(String::as_str).collect();
    let allowed = normalize_origin_list(allowed_origins)
        .into_iter()
        .filter(|o| !blocked_set.contains(o.as_str()))
        .collect();
    ExtPolicyState {
        default_policy: safe_default.into(),
        allowed_origins: allowed,
        blocked_origins: blocked,
        share_enabled: safe_share,
        revision,
    }
}

fn normalize_origin_rule_str(raw: &str) -> Option<String> {
    browser_policy::normalize_origin_rule(raw).ok().or_else(|| NormalizedOrigin::parse(raw).ok().map(|o| o.as_str().to_string()))
}

fn normalize_origin_list(raw_list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw_list {
        if let Some(clean) = normalize_origin_rule_str(&item) { if seen.insert(clean.clone()) { out.push(clean); } }
    }
    out.sort();
    out
}

fn add_allowed_origin_locked(g: &mut HubInner, member_id: &str, origin: &str) -> ExtPolicyState {
    let policy = g.policies.entry(member_id.into()).or_default();
    if let Some(clean) = normalize_origin_rule_str(origin) {
        if !policy.allowed_origins.contains(&clean) {
            policy.allowed_origins.push(clean.clone());
            policy.allowed_origins.sort();
            policy.blocked_origins.retain(|b| b != &clean);
            policy.revision = policy.revision.saturating_add(1);
        }
    }
    policy.clone()
}
