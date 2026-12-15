use crate::error::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::remote_control_contracts::{
    RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
};
use parking_lot::{Mutex, RwLock};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{broadcast, watch};

/// Global monotonic counter bumped whenever the local user overrides remote/AI control
/// or invokes the "disconnect all" kill switch.
pub static USER_OVERRIDE_EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub enum ControlHubEvent {
    SessionStarted(RemoteSessionDto),
    SessionUpdated(RemoteSessionDto),
    SessionDisconnected { session_id: String },
    AllDisconnected { count: usize, override_epoch: u64 },
    HumanInputYielded { reason: String, override_epoch: u64 },
}

#[derive(Debug, Clone)]
struct TrackedSession {
    dto: RemoteSessionDto,
    acquired_epoch: u64,
}

fn is_exclusive_mode(mode: RemoteControlMode) -> bool {
    matches!(
        mode,
        RemoteControlMode::Desktop | RemoteControlMode::AiControl
    )
}

/// Prefix for `controller_id` on in-process Desktop human takeover sessions.
pub const LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX: &str = "desktop-human-takeover:";

/// Returns `true` when `dto` represents an in-process Desktop human takeover session
/// (excluded from external remote-control banners while still holding an exclusive local lease).
pub fn is_local_human_takeover_session(dto: &RemoteSessionDto) -> bool {
    dto.controller_id
        .starts_with(LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX)
        || dto.session_id.starts_with("cua-float-human-")
}

/// Returns `true` when `dto` represents an in-process local Desktop AI bot, local human
/// takeover, or local CLI IPC session rather than an external remote-control viewer, guest,
/// or remote MCP client.
pub fn is_local_in_process_session(dto: &RemoteSessionDto) -> bool {
    dto.controller_id.starts_with("desktop-local-ai:")
        || dto.controller_id.starts_with("local-cli:")
        || is_local_human_takeover_session(dto)
        || (dto.controller_kind == RemoteControllerKind::Cli
            && dto.session_id.starts_with("cli-"))
}

/// Cancellation/preemption token checked by in-flight remote or AI MCP operations.
#[derive(Debug, Clone)]
pub struct PreemptionToken {
    epoch: u64,
    rx: watch::Receiver<u64>,
    global_epoch: Option<&'static AtomicU64>,
}

impl PreemptionToken {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow() != self.epoch
            || self
                .global_epoch
                .is_some_and(|g| g.load(Ordering::SeqCst) != self.epoch)
    }

    pub fn check(&self) -> EngineResult<()> {
        if self.is_cancelled() {
            Err(RemoteEngineError::Preempted(format!(
                "user kill switch or override epoch bumped (token_epoch={})",
                self.epoch
            )))
        } else {
            Ok(())
        }
    }

    pub async fn cancelled(&mut self) {
        if self.is_cancelled() {
            return;
        }
        loop {
            if self.rx.changed().await.is_err() || self.is_cancelled() {
                return;
            }
        }
    }
}

/// Coordinates active remote-control / AI MCP / assist sessions and instant kill-switch preemption.
#[derive(Debug)]
pub struct RemoteControlHub {
    sessions: RwLock<BTreeMap<String, TrackedSession>>,
    override_epoch: AtomicU64,
    last_kill_switch_epoch: AtomicU64,
    global_epoch: Option<&'static AtomicU64>,
    epoch_lock: Mutex<()>,
    epoch_tx: watch::Sender<u64>,
    event_tx: broadcast::Sender<ControlHubEvent>,
}

impl Default for RemoteControlHub {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteControlHub {
    fn with_global_epoch(global_epoch: Option<&'static AtomicU64>) -> Self {
        let initial_epoch = global_epoch.map_or(0, |g| g.load(Ordering::SeqCst));
        let (epoch_tx, _) = watch::channel(initial_epoch);
        let (event_tx, _) = broadcast::channel(128);
        Self {
            sessions: RwLock::new(BTreeMap::new()),
            override_epoch: AtomicU64::new(initial_epoch),
            last_kill_switch_epoch: AtomicU64::new(0),
            global_epoch,
            epoch_lock: Mutex::new(()),
            epoch_tx,
            event_tx,
        }
    }

    pub fn new() -> Self {
        Self::with_global_epoch(None)
    }

    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<RemoteControlHub>> = OnceLock::new();
        Arc::clone(
            SHARED.get_or_init(|| Arc::new(Self::with_global_epoch(Some(&USER_OVERRIDE_EPOCH)))),
        )
    }

    pub fn override_epoch(&self) -> u64 {
        let local = self.override_epoch.load(Ordering::SeqCst);
        match self.global_epoch {
            Some(g) => local.max(g.load(Ordering::SeqCst)),
            None => local,
        }
    }

    /// Monotonic override epoch recorded specifically by explicit `disconnect_all()` kill-switch
    /// invocations (distinct from ordinary single-session disconnects).
    pub fn last_kill_switch_epoch(&self) -> u64 {
        self.last_kill_switch_epoch.load(Ordering::SeqCst)
    }

    pub fn bump_user_override(&self) -> u64 {
        let _guard = self.epoch_lock.lock();
        let local = self.override_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let next = if let Some(global_epoch) = self.global_epoch {
            let global = global_epoch.fetch_add(1, Ordering::SeqCst) + 1;
            let max_epoch = global.max(local);
            self.override_epoch.store(max_epoch, Ordering::SeqCst);
            max_epoch
        } else {
            local
        };
        self.epoch_tx.send_replace(next);
        next
    }

    pub fn preemption_token(&self) -> PreemptionToken {
        let _guard = self.epoch_lock.lock();
        let rx = self.epoch_tx.subscribe();
        let local = *rx.borrow();
        let epoch = match self.global_epoch {
            Some(g) => local.max(g.load(Ordering::SeqCst)),
            None => local,
        };
        PreemptionToken {
            epoch,
            rx,
            global_epoch: self.global_epoch,
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ControlHubEvent> {
        self.event_tx.subscribe()
    }

    pub fn register_session(&self, mut session: RemoteSessionDto) -> RemoteSessionDto {
        let now = chrono::Utc::now().timestamp_millis();
        if session.started_at_ms == 0 {
            session.started_at_ms = now;
        }
        if session.last_activity_ms == 0 {
            session.last_activity_ms = now;
        }
        let mut guard = self.sessions.write();
        let acquired_epoch = self.override_epoch();
        guard.insert(
            session.session_id.clone(),
            TrackedSession {
                dto: session.clone(),
                acquired_epoch,
            },
        );
        tracing::info!(
            session_id = %session.session_id,
            controller_kind = session.controller_kind.as_str(),
            mode = session.mode.as_str(),
            acquired_epoch,
            active_sessions = guard.len(),
            "registered remote control session"
        );
        let _ = self
            .event_tx
            .send(ControlHubEvent::SessionStarted(session.clone()));
        session
    }

    /// Acquires an exclusive desktop/AI control lease with deterministic conflict checking.
    ///
    /// Inspects *all* existing sessions before performing any preemption or mutation so
    /// co-existing `Terminal`, `FileTransfer`, or `AiMcp` sessions can never mask an active
    /// exclusive human `Desktop` (or non-preemptable `AiControl`) lease.
    pub fn acquire_exclusive_lease(
        &self,
        session: RemoteSessionDto,
        allow_preempt_ai: bool,
    ) -> EngineResult<RemoteSessionDto> {
        if session.session_id.trim().is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id must not be empty when acquiring an exclusive remote lease".to_string(),
            ));
        }

        let mut guard = self.sessions.write();

        // Phase 1: Deterministically inspect ALL other sessions for un-preemptable exclusive conflicts.
        let blocking = guard
            .values()
            .map(|entry| &entry.dto)
            .filter(|existing| {
                existing.session_id != session.session_id && is_exclusive_mode(existing.mode)
            })
            .filter(|existing| {
                let can_preempt = allow_preempt_ai
                    && existing.controller_kind == RemoteControllerKind::AiMcp
                    && session.controller_kind != RemoteControllerKind::AiMcp;
                !can_preempt
            })
            .min_by(|a, b| {
                a.started_at_ms
                    .cmp(&b.started_at_ms)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });

        if let Some(existing) = blocking {
            tracing::warn!(
                requested_session_id = %session.session_id,
                requested_controller = session.controller_kind.as_str(),
                requested_mode = session.mode.as_str(),
                blocking_session_id = %existing.session_id,
                blocking_controller = existing.controller_kind.as_str(),
                blocking_mode = existing.mode.as_str(),
                allow_preempt_ai,
                "rejected exclusive remote lease: active exclusive controller holds device"
            );
            return Err(RemoteEngineError::SessionRejected(format!(
                "device already exclusively controlled by '{}' (session_id={}, kind={}, mode={}); disconnect the existing session before acquiring '{}'",
                existing.controller_name,
                existing.session_id,
                existing.controller_kind.as_str(),
                existing.mode.as_str(),
                session.session_id,
            )));
        }

        // Phase 2: Only after confirming zero blocking conflicts, preempt AI sessions if authorized.
        if allow_preempt_ai && session.controller_kind != RemoteControllerKind::AiMcp {
            let mut evicted: Vec<(i64, String)> = guard
                .values()
                .filter(|entry| {
                    entry.dto.session_id != session.session_id
                        && entry.dto.controller_kind == RemoteControllerKind::AiMcp
                })
                .map(|entry| (entry.dto.started_at_ms, entry.dto.session_id.clone()))
                .collect();
            evicted.sort();
            if !evicted.is_empty() {
                let evicted_ids: Vec<String> = evicted.into_iter().map(|(_, id)| id).collect();
                for id in &evicted_ids {
                    guard.remove(id);
                    let _ = self.event_tx.send(ControlHubEvent::SessionDisconnected {
                        session_id: id.clone(),
                    });
                }
                let next_epoch = self.bump_user_override();
                for preserved in guard.values_mut() {
                    preserved.acquired_epoch = next_epoch;
                }
                tracing::info!(
                    preempting_session_id = %session.session_id,
                    preempting_controller = session.controller_kind.as_str(),
                    evicted_count = evicted_ids.len(),
                    evicted_sessions = ?evicted_ids,
                    override_epoch = next_epoch,
                    "human controller preempted active AI MCP session(s)"
                );
            }
        }

        let mut session = session;
        let now = chrono::Utc::now().timestamp_millis();
        if session.started_at_ms == 0 {
            session.started_at_ms = now;
        }
        if session.last_activity_ms == 0 {
            session.last_activity_ms = now;
        }
        let acquired_epoch = self.override_epoch();
        guard.insert(
            session.session_id.clone(),
            TrackedSession {
                dto: session.clone(),
                acquired_epoch,
            },
        );
        tracing::info!(
            session_id = %session.session_id,
            controller_kind = session.controller_kind.as_str(),
            mode = session.mode.as_str(),
            acquired_epoch,
            active_sessions = guard.len(),
            "acquired exclusive remote control lease"
        );
        let _ = self
            .event_tx
            .send(ControlHubEvent::SessionStarted(session.clone()));
        Ok(session)
    }

    /// Verifies that a privileged remote-control action is authorized by an active, non-preempted
    /// session lease and matches the current `override_epoch` when supplied.
    pub fn verify_control_lease(
        &self,
        session_id: Option<&str>,
        expected_epoch: Option<u64>,
    ) -> EngineResult<u64> {
        let current_epoch = self.override_epoch();
        if let Some(expected) = expected_epoch {
            if expected != current_epoch {
                tracing::warn!(
                    session_id = session_id.unwrap_or("<unspecified>"),
                    caller_epoch = expected,
                    current_epoch,
                    "blocked privileged remote action: stale override_epoch"
                );
                return Err(RemoteEngineError::Preempted(format!(
                    "caller override_epoch ({expected}) does not match current override_epoch ({current_epoch}); re-register session after user override or kill switch"
                )));
            }
        }

        let guard = self.sessions.read();
        if let Some(sid) = session_id {
            let trimmed = sid.trim();
            if trimmed.is_empty() {
                return Err(RemoteEngineError::InvalidArgument(
                    "session_id must not be empty".to_string(),
                ));
            }
            let Some(entry) = guard.get(trimmed) else {
                tracing::warn!(
                    session_id = trimmed,
                    current_epoch,
                    active_sessions = guard.len(),
                    "blocked privileged remote action: session not active"
                );
                return Err(RemoteEngineError::Preempted(format!(
                    "session '{trimmed}' is not active (disconnected or preempted at override_epoch={current_epoch}); acquire a fresh lease before sending control actions"
                )));
            };
            if entry.acquired_epoch != current_epoch {
                tracing::warn!(
                    session_id = trimmed,
                    session_epoch = entry.acquired_epoch,
                    current_epoch,
                    "blocked privileged remote action: session preempted by user override"
                );
                return Err(RemoteEngineError::Preempted(format!(
                    "session '{trimmed}' (epoch={}) was preempted by user override (current override_epoch={current_epoch}); re-acquire lease to resume",
                    entry.acquired_epoch
                )));
            }
            return Ok(current_epoch);
        }

        if guard.is_empty() {
            tracing::warn!(
                current_epoch,
                "blocked privileged remote action: no active remote control session"
            );
            return Err(RemoteEngineError::Preempted(format!(
                "no active remote control lease (override_epoch={current_epoch}); register or acquire a session via sessions.register / sessions.acquire_lease first"
            )));
        }

        if !guard
            .values()
            .any(|entry| entry.acquired_epoch == current_epoch)
        {
            tracing::warn!(
                current_epoch,
                stale_sessions = guard.len(),
                "blocked privileged remote action: all active sessions preempted by override_epoch bump"
            );
            return Err(RemoteEngineError::Preempted(format!(
                "all {} active session(s) were preempted by user override (current override_epoch={current_epoch}); re-register or re-acquire lease to resume",
                guard.len()
            )));
        }

        Ok(current_epoch)
    }

    /// Atomically verifies `override_epoch` and active session leases under a single read lock,
    /// succeeding when no session is currently registered (eliminates TOCTOU races between
    /// checking `!list_sessions().is_empty()` and calling `verify_control_lease`).
    pub fn verify_control_lease_if_any_active(&self, expected_epoch: Option<u64>) -> EngineResult<u64> {
        let current_epoch = self.override_epoch();
        if let Some(expected) = expected_epoch {
            if expected != current_epoch {
                return Err(RemoteEngineError::Preempted(format!(
                    "caller override_epoch ({expected}) does not match current override_epoch ({current_epoch}); re-register session after user override or kill switch"
                )));
            }
        }
        let guard = self.sessions.read();
        if guard.is_empty() {
            return Ok(current_epoch);
        }
        if !guard
            .values()
            .any(|entry| entry.acquired_epoch == current_epoch)
        {
            return Err(RemoteEngineError::Preempted(format!(
                "all {} active session(s) were preempted by user override (current override_epoch={current_epoch}); re-register or re-acquire lease to resume",
                guard.len()
            )));
        }
        Ok(current_epoch)
    }

    pub fn touch_session(
        &self,
        session_id: &str,
        active_tool: Option<String>,
        rtt_ms: Option<u32>,
        fps: Option<u32>,
    ) -> bool {
        let mut guard = self.sessions.write();
        let Some(entry) = guard.get_mut(session_id) else {
            return false;
        };
        let sess = &mut entry.dto;
        sess.last_activity_ms = chrono::Utc::now().timestamp_millis();
        if active_tool.is_some() {
            sess.active_tool = active_tool;
        }
        if rtt_ms.is_some() {
            sess.rtt_ms = rtt_ms;
        }
        if fps.is_some() {
            sess.fps = fps;
        }
        let _ = self
            .event_tx
            .send(ControlHubEvent::SessionUpdated(sess.clone()));
        true
    }

    pub fn list_sessions(&self) -> Vec<RemoteSessionDto> {
        let mut list: Vec<_> = self
            .sessions
            .read()
            .values()
            .map(|e| e.dto.clone())
            .collect();
        list.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        list
    }

    /// Lists only genuine external/remote sessions (excluding local in-process Desktop AI and CLI).
    pub fn active_remote_sessions(&self) -> Vec<RemoteSessionDto> {
        self.list_sessions()
            .into_iter()
            .filter(|s| !is_local_in_process_session(s))
            .collect()
    }

    /// Returns the number of genuine external/remote sessions currently active on this host.
    pub fn active_remote_count(&self) -> usize {
        self.sessions
            .read()
            .values()
            .filter(|e| !is_local_in_process_session(&e.dto))
            .count()
    }

    /// Returns the blocking session ID if an external human remote-control session
    /// (`OwnDevice` / `AssistGuest` with exclusive `Desktop` mode) is actively controlling this host.
    pub fn has_active_remote_human_desktop_session(&self) -> Option<String> {
        let guard = self.sessions.read();
        guard
            .values()
            .map(|e| &e.dto)
            .find(|s| {
                !is_local_in_process_session(s)
                    && matches!(
                        s.controller_kind,
                        RemoteControllerKind::OwnDevice | RemoteControllerKind::AssistGuest
                    )
                    && s.mode == RemoteControlMode::Desktop
            })
            .map(|s| s.session_id.clone())
    }

    /// Returns the active session ID if a local in-process Desktop human takeover session
    /// currently holds control on this host (excluded from remote-control banners, but still
    /// tracked for local AI preemption).
    pub fn has_active_local_human_takeover(&self) -> Option<String> {
        let guard = self.sessions.read();
        guard
            .values()
            .map(|e| &e.dto)
            .find(|s| is_local_human_takeover_session(s))
            .map(|s| s.session_id.clone())
    }

    pub fn get_session(&self, session_id: &str) -> Option<RemoteSessionDto> {
        self.sessions.read().get(session_id).map(|e| e.dto.clone())
    }

    pub fn get_session_with_epoch(&self, session_id: &str) -> Option<(RemoteSessionDto, u64)> {
        self.sessions
            .read()
            .get(session_id)
            .map(|e| (e.dto.clone(), e.acquired_epoch))
    }

    pub fn active_count(&self) -> usize {
        self.sessions.read().len()
    }

    pub fn disconnect_session(&self, session_id: &str) -> bool {
        let removed = self.sessions.write().remove(session_id).is_some();
        if removed {
            let epoch = self.bump_user_override();
            tracing::info!(
                session_id,
                override_epoch = epoch,
                "disconnected remote control session and bumped override_epoch"
            );
            let _ = self.event_tx.send(ControlHubEvent::SessionDisconnected {
                session_id: session_id.to_string(),
            });
        }
        removed
    }

    /// Removes a short-lived ephemeral local IPC/CLI session without bumping `override_epoch`
    /// or cancelling active preemption tokens.
    pub fn finish_ephemeral_session(&self, session_id: &str) -> bool {
        let removed = self.sessions.write().remove(session_id).is_some();
        if removed {
            let _ = self.event_tx.send(ControlHubEvent::SessionDisconnected {
                session_id: session_id.to_string(),
            });
        }
        removed
    }

    /// Releases a single-op ephemeral AI control lease without emitting `SessionDisconnected`
    /// or bumping `override_epoch`, preserving session-scoped AX snapshots across multi-step turns.
    pub fn release_ephemeral_lease_without_disconnect(&self, session_id: &str) -> bool {
        self.sessions.write().remove(session_id).is_some()
    }

    /// Tears down any active sessions across an account boundary (logout / account switch)
    /// without engaging the persistent user kill-switch flag on the next signed-in account.
    pub fn clear_sessions_for_account_teardown(&self) -> usize {
        let removed_ids: Vec<String> = {
            let mut guard = self.sessions.write();
            let ids: Vec<String> = guard.keys().cloned().collect();
            guard.clear();
            ids
        };
        let count = removed_ids.len();
        if count > 0 {
            let epoch = self.bump_user_override();
            tracing::info!(
                disconnected_count = count,
                override_epoch = epoch,
                "cleared active remote control sessions for account teardown"
            );
            for session_id in removed_ids {
                let _ = self
                    .event_tx
                    .send(ControlHubEvent::SessionDisconnected { session_id });
            }
        }
        count
    }

    pub fn disconnect_all(&self) -> usize {
        let count = {
            let mut guard = self.sessions.write();
            let n = guard.len();
            guard.clear();
            n
        };
        let epoch = self.bump_user_override();
        self.last_kill_switch_epoch.store(epoch, Ordering::SeqCst);
        tracing::warn!(
            disconnected_count = count,
            override_epoch = epoch,
            "kill switch invoked: disconnected all remote control sessions"
        );
        let _ = self.event_tx.send(ControlHubEvent::AllDisconnected {
            count,
            override_epoch: epoch,
        });
        count
    }

    /// Preempts active AI MCP sessions when passive human input (key/click/scroll/drag or
    /// qualified pointer motion) triggers automatic human-priority yield.
    pub fn preempt_by_human_input(&self, reason: &str) -> u64 {
        let evicted_ids: Vec<String> = {
            let mut guard = self.sessions.write();
            let ids: Vec<String> = guard
                .values()
                .filter(|entry| entry.dto.controller_kind == RemoteControllerKind::AiMcp)
                .map(|entry| entry.dto.session_id.clone())
                .collect();
            for id in &ids {
                guard.remove(id);
            }
            ids
        };
        let epoch = self.bump_user_override();
        for session_id in &evicted_ids {
            let _ = self.event_tx.send(ControlHubEvent::SessionDisconnected {
                session_id: session_id.clone(),
            });
        }
        tracing::info!(
            reason,
            evicted_ai_sessions = evicted_ids.len(),
            override_epoch = epoch,
            "human input arbiter preempted active AI control"
        );
        let _ = self.event_tx.send(ControlHubEvent::HumanInputYielded {
            reason: reason.to_string(),
            override_epoch: epoch,
        });
        epoch
    }
}
