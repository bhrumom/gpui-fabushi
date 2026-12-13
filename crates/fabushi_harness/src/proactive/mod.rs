//! Layer-1 Fabushi Proactive Butler Engine (`fabushi_harness::proactive`).
//!
//! Unifies durable prospective commitments (SQLite v12), deterministic 0-token Tier-0
//! watchers, pure-Rust Horvitz + PRISM + GUM delivery gating, living Moments coalescing,
//! nightly sleep-time dreaming consolidation, and trust-boundary-hardened progressive tools
//! on top of the single shared [`crate::scheduler::FabushiScheduler`].

pub mod dreaming;
mod evaluator;
pub mod gate;
pub mod moments_bridge;
pub mod scheduler_bridge;
pub mod schema;
pub mod store;
mod store_ledger;
pub mod tools;
pub mod types;
pub mod types_bridge;
pub mod watchers;
mod workflow_ingest;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_service;

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::RwLock;
use tokio::sync::broadcast;
use uuid::Uuid;

pub use gate::{
    DeliveryGateDecision, DeliveryGateInput, compute_next_backoff_secs, day_key_for_policy,
    evaluate_delivery_gate, is_quiet_hours_active,
};
pub use scheduler_bridge::{
    PROACTIVE_DREAMING_JOB_ID, PROACTIVE_JOB_PREFIX, PROACTIVE_TICK_JOB_ID,
    ProactiveSchedulerExecutor,
};
pub use store::{BudgetLedgerRow, ProactiveStore};
pub use tools::{
    PROACTIVE_TOOL_NAMES, PROACTIVE_TOOL_SCENE_NAME, ProactiveToolContext, ProactiveToolSpec,
    execute_proactive_tool, is_proactive_tool, proactive_tool_specs,
    register_proactive_tools_into_catalog,
};
pub use types::{
    ButlerMomentArchetype, ButlerMomentDraft, ButlerMomentUpsertOutcome, CommitmentKind,
    CommitmentStatus, CreateCommitmentInput, DEFAULT_CHECK_INTERVAL_SECS, DEFAULT_MAX_CHECKS,
    DeliveryChannel, DreamingReport, EvaluationReport, InterventionAction,
    MAX_ACTIVE_COMMITMENTS_PER_BOT, MAX_ALLOWED_CHECKS, MAX_CONSECUTIVE_FAILURES,
    MIN_CHECK_INTERVAL_SECS, OccurrenceKind, ProactiveBudgetSnapshot, ProactiveCheckRun,
    ProactiveCommitment, ProactiveError, ProactiveEvent, ProactiveFeedbackKind,
    ProactiveTurnDecision, ProactiveTurnExecutor, ProactiveTurnRequest, ProbeOutcome,
    Tier0ProbeKind, Tier0ProbeSpec, UpdateCommitmentPatch,
};
pub use watchers::{ProactiveProbeBackend, run_tier0_probe};

use crate::feed::FabushiFeedService;
use crate::memory::FabushiMemoryService;
use crate::scheduler::FabushiScheduler;
use crate::security::{BotPolicyStore, BotRuntimePolicy};
use crate::storage::FabushiStateDb;

const EVENT_CHANNEL_CAPACITY: usize = 128;
pub(crate) const SURFACED_DEDUP_WINDOW_MS: i64 = 24 * 60 * 60 * 1_000;

/// Single Layer-1 Proactive Butler Engine shared across Desktop, Server, Agent, and CLI.
pub struct FabushiProactiveService {
    pub(crate) state_db: Arc<FabushiStateDb>,
    pub(crate) store: ProactiveStore,
    pub(crate) scheduler: Arc<FabushiScheduler>,
    pub(crate) policy_store: Arc<BotPolicyStore>,
    pub(crate) feed: Option<Arc<FabushiFeedService>>,
    pub(crate) memory: Option<Arc<FabushiMemoryService>>,
    pub(crate) probe_backend: RwLock<Option<Arc<dyn ProactiveProbeBackend>>>,
    pub(crate) turn_executor: RwLock<Option<Arc<dyn ProactiveTurnExecutor>>>,
    pub(crate) foreground_active_bots: RwLock<HashSet<String>>,
    pub(crate) events_tx: broadcast::Sender<ProactiveEvent>,
}

impl std::fmt::Debug for FabushiProactiveService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiProactiveService")
            .field("has_feed", &self.feed.is_some())
            .field("has_memory", &self.memory.is_some())
            .field("has_probe_backend", &self.probe_backend.read().is_some())
            .field("has_turn_executor", &self.turn_executor.read().is_some())
            .finish()
    }
}

impl FabushiProactiveService {
    pub fn new(
        state_db: Arc<FabushiStateDb>,
        scheduler: Arc<FabushiScheduler>,
        policy_store: Arc<BotPolicyStore>,
        feed: Option<Arc<FabushiFeedService>>,
        memory: Option<Arc<FabushiMemoryService>>,
    ) -> Self {
        let store = ProactiveStore::new(Arc::clone(&state_db));
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            state_db,
            store,
            scheduler,
            policy_store,
            feed,
            memory,
            probe_backend: RwLock::new(None),
            turn_executor: RwLock::new(None),
            foreground_active_bots: RwLock::new(HashSet::new()),
            events_tx,
        }
    }

    pub fn with_probe_backend(self, backend: Arc<dyn ProactiveProbeBackend>) -> Self {
        *self.probe_backend.write() = Some(backend);
        self
    }

    pub fn with_turn_executor(self, executor: Arc<dyn ProactiveTurnExecutor>) -> Self {
        *self.turn_executor.write() = Some(executor);
        self
    }

    pub fn set_probe_backend(&self, backend: Option<Arc<dyn ProactiveProbeBackend>>) {
        *self.probe_backend.write() = backend;
    }

    pub fn set_turn_executor(&self, executor: Option<Arc<dyn ProactiveTurnExecutor>>) {
        *self.turn_executor.write() = executor;
    }

    /// Marks whether a bot's foreground chat is currently active (used by `proactive_idle_only`).
    pub fn set_foreground_chat_active(&self, bot_id: &str, active: bool) {
        let key = bot_id.trim();
        if key.is_empty() {
            return;
        }
        let mut guard = self.foreground_active_bots.write();
        if active {
            guard.insert(key.to_string());
        } else {
            guard.remove(key);
        }
    }

    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    pub fn store(&self) -> &ProactiveStore {
        &self.store
    }

    pub fn scheduler(&self) -> &Arc<FabushiScheduler> {
        &self.scheduler
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ProactiveEvent> {
        self.events_tx.subscribe()
    }

    /// Registers `"proactive:"` on the shared `FabushiScheduler`, arms `proactive:tick` &
    /// `proactive:dreaming`, and ensures the timing wheel is running.
    pub fn start_scheduler(self: &Arc<Self>) -> Result<(), ProactiveError> {
        scheduler_bridge::register_and_start(self)
    }

    /// Re-arms `proactive:tick` to the earliest due active commitment (or pauses when empty).
    pub fn sync_next_wake_job(&self) -> Result<Option<i64>, ProactiveError> {
        scheduler_bridge::sync_next_wake_job(&self.scheduler, &self.store)
    }

    /// Creates a new durable commitment enforcing per-bot active caps, cadence bounds, and TTLs.
    pub fn create_commitment(
        &self,
        input: CreateCommitmentInput,
    ) -> Result<ProactiveCommitment, ProactiveError> {
        let bot_id = input.bot_id.trim();
        let title = input.title.trim();
        let goal = input.goal.trim();
        if bot_id.is_empty() || title.is_empty() || goal.is_empty() {
            return Err(ProactiveError::InvalidArgument(
                "bot_id, title, and goal must be non-empty".to_string(),
            ));
        }

        let (active_count, _) = self.store.count_active_commitments(bot_id)?;
        if active_count >= MAX_ACTIVE_COMMITMENTS_PER_BOT {
            return Err(ProactiveError::LimitExceeded(format!(
                "bot `{bot_id}` already has {active_count}/{MAX_ACTIVE_COMMITMENTS_PER_BOT} active proactive commitments"
            )));
        }

        let now_ms = Utc::now().timestamp_millis();
        let mut probe = input.probe.unwrap_or_default();
        probe.target = probe.target.trim().to_string();
        probe.expected_pattern = probe
            .expected_pattern
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if probe.interval_secs < MIN_CHECK_INTERVAL_SECS {
            return Err(ProactiveError::InvalidArgument(format!(
                "probe.interval_secs must be >= {MIN_CHECK_INTERVAL_SECS}"
            )));
        }

        let max_checks = input.max_checks.unwrap_or(DEFAULT_MAX_CHECKS);
        if max_checks == 0 || max_checks > MAX_ALLOWED_CHECKS {
            return Err(ProactiveError::InvalidArgument(format!(
                "max_checks must be between 1 and {MAX_ALLOWED_CHECKS}"
            )));
        }

        let next_check_at_ms = if let Some(explicit) = input.next_check_at_ms {
            explicit
        } else {
            let secs = input.check_in_secs.unwrap_or(probe.interval_secs);
            now_ms.saturating_add(i64::try_from(secs).unwrap_or(300).saturating_mul(1_000))
        };
        let expires_at_ms = input.expires_at_ms.or_else(|| {
            input.expires_in_secs.map(|s| {
                now_ms.saturating_add(i64::try_from(s).unwrap_or(86_400).saturating_mul(1_000))
            })
        });
        let scratch_json = normalize_json_string(input.scratch_json.as_deref(), "{}")?;
        let evidence_refs_json = normalize_json_string(input.evidence_refs_json.as_deref(), "[]")?;

        let commitment = ProactiveCommitment {
            id: format!("pcmt_{}", Uuid::new_v4().simple()),
            bot_id: bot_id.to_string(),
            chat_id: input
                .chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            title: title.chars().take(160).collect(),
            goal: goal.chars().take(1_200).collect(),
            kind: input.kind,
            occurrence: input.occurrence,
            status: CommitmentStatus::Scheduled,
            priority: input.priority.unwrap_or(3).clamp(1, 5),
            probe,
            next_check_at_ms,
            expires_at_ms,
            last_checked_at_ms: None,
            last_seen_fingerprint: None,
            last_summary: None,
            scratch_json,
            evidence_refs_json,
            coalesce_key: input
                .coalesce_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            check_count: 0,
            max_checks,
            backoff_step: 0,
            consecutive_failures: 0,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };

        let saved = self.store.create_commitment(&commitment)?;
        let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
            commitment: saved.clone(),
        });
        let _ = self.sync_next_wake_job();
        Ok(saved)
    }

    pub fn list_commitments(
        &self,
        bot_id: Option<&str>,
        include_closed: bool,
        limit: usize,
    ) -> Result<Vec<ProactiveCommitment>, ProactiveError> {
        self.store.list_commitments(bot_id, include_closed, limit)
    }

    pub fn get_commitment(&self, id: &str) -> Result<Option<ProactiveCommitment>, ProactiveError> {
        self.store.get_commitment(id)
    }

    /// Applies mutable field updates (including `scratch_json`) while preserving immutable `goal`.
    pub fn update_commitment(
        &self,
        id: &str,
        patch: UpdateCommitmentPatch,
    ) -> Result<ProactiveCommitment, ProactiveError> {
        let mut current = self
            .store
            .get_commitment(id)?
            .ok_or_else(|| ProactiveError::NotFound(id.to_string()))?;

        if let Some(title) = patch.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                return Err(ProactiveError::InvalidArgument(
                    "title cannot be empty".to_string(),
                ));
            }
            current.title = trimmed.chars().take(160).collect();
        }
        if let Some(priority) = patch.priority {
            current.priority = priority.clamp(1, 5);
        }
        if let Some(mut probe) = patch.probe {
            if probe.interval_secs < MIN_CHECK_INTERVAL_SECS {
                return Err(ProactiveError::InvalidArgument(format!(
                    "probe.interval_secs must be >= {MIN_CHECK_INTERVAL_SECS}"
                )));
            }
            probe.target = probe.target.trim().to_string();
            current.probe = probe;
        }
        if let Some(next_ms) = patch.next_check_at_ms {
            current.next_check_at_ms = next_ms;
        }
        if let Some(exp_opt) = patch.expires_at_ms {
            current.expires_at_ms = exp_opt;
        }
        if let Some(scratch) = patch.scratch_json {
            current.scratch_json = normalize_json_string(Some(&scratch), "{}")?;
        }
        if let Some(ev) = patch.evidence_refs_json {
            current.evidence_refs_json = normalize_json_string(Some(&ev), "[]")?;
        }
        if let Some(ck) = patch.coalesce_key {
            current.coalesce_key = ck
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if let Some(mc) = patch.max_checks {
            if mc == 0 || mc > MAX_ALLOWED_CHECKS {
                return Err(ProactiveError::InvalidArgument(format!(
                    "max_checks must be between 1 and {MAX_ALLOWED_CHECKS}"
                )));
            }
            current.max_checks = mc;
        }
        if let Some(sum_opt) = patch.last_summary {
            current.last_summary = sum_opt;
        }
        current.updated_at_ms = Utc::now().timestamp_millis();

        let saved = self.store.update_commitment(&current)?;
        let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
            commitment: saved.clone(),
        });
        let _ = self.sync_next_wake_job();
        Ok(saved)
    }

    pub fn snooze_commitment(
        &self,
        id: &str,
        duration_secs: u64,
    ) -> Result<ProactiveCommitment, ProactiveError> {
        let now_ms = Utc::now().timestamp_millis();
        let snoozed = self
            .store
            .snooze_commitment(id, duration_secs, now_ms)?
            .ok_or_else(|| ProactiveError::NotFound(id.to_string()))?;
        let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
            commitment: snoozed.clone(),
        });
        let _ = self.sync_next_wake_job();
        Ok(snoozed)
    }

    pub fn cancel_commitment(&self, id: &str) -> Result<ProactiveCommitment, ProactiveError> {
        let now_ms = Utc::now().timestamp_millis();
        let cancelled = self
            .store
            .cancel_commitment(id, now_ms)?
            .ok_or_else(|| ProactiveError::NotFound(id.to_string()))?;
        let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
            commitment: cancelled.clone(),
        });
        let _ = self.sync_next_wake_job();
        Ok(cancelled)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_feedback(
        &self,
        bot_id: &str,
        commitment_id: Option<&str>,
        dedup_hash: Option<&str>,
        category_key: Option<&str>,
        feedback: ProactiveFeedbackKind,
        suppress_days: Option<u32>,
    ) -> Result<usize, ProactiveError> {
        let now_ms = Utc::now().timestamp_millis();
        self.store.record_user_feedback(
            bot_id.trim(),
            commitment_id,
            dedup_hash,
            category_key,
            feedback,
            suppress_days,
            now_ms,
        )
    }

    pub fn get_policy(&self, bot_id: &str) -> BotRuntimePolicy {
        self.policy_store.get_by_key(bot_id)
    }

    pub fn update_policy(
        &self,
        bot_id: &str,
        mutate: impl FnOnce(&mut BotRuntimePolicy),
    ) -> Result<BotRuntimePolicy, ProactiveError> {
        Ok(self.policy_store.update_by_key(bot_id, mutate)?)
    }

    pub fn save_policy(
        &self,
        bot_id: &str,
        policy: BotRuntimePolicy,
    ) -> Result<BotRuntimePolicy, ProactiveError> {
        Ok(self.policy_store.save_by_key(bot_id, policy)?)
    }

    pub fn get_budget_snapshot(
        &self,
        bot_id: &str,
    ) -> Result<ProactiveBudgetSnapshot, ProactiveError> {
        let now_ms = Utc::now().timestamp_millis();
        let policy = self.policy_store.get_by_key(bot_id);
        let day_key = gate::day_key_for_policy(&policy, now_ms);
        let ledger = self
            .store
            .get_or_init_budget(bot_id.trim(), &day_key, now_ms)?;
        self.build_budget_snapshot(bot_id.trim(), &policy, &ledger, now_ms)
    }

    pub fn list_recent_runs(
        &self,
        bot_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ProactiveCheckRun>, ProactiveError> {
        self.store.list_recent_check_runs(bot_id, limit)
    }

    /// Builds a compact, token-light system prompt block summarizing active commitments,
    /// quiet-hours posture, and butler restraint / safe re-auth rules for `bot_id`.
    pub fn build_butler_system_prompt_hint(&self, bot_id: &str) -> String {
        let now_ms = Utc::now().timestamp_millis();
        let policy = self.policy_store.get_by_key(bot_id);
        let quiet = gate::is_quiet_hours_active(&policy, now_ms);
        let active = self
            .store
            .list_commitments(Some(bot_id), false, 5)
            .unwrap_or_default();
        let (active_count, waiting_count) = self
            .store
            .count_active_commitments(bot_id)
            .unwrap_or((active.len() as u32, 0));

        let mut out = format!(
            "[FABUSHI_BUTLER_CONTEXT]\nproactive={} quiet_hours={:02}:00-{:02}:00({}) quiet_now={} active_commitments={} waiting_user={}\n",
            if policy.proactive_enabled { "on" } else { "off" },
            policy.quiet_hours_start_hour,
            policy.quiet_hours_end_hour,
            policy.quiet_hours_tz,
            quiet,
            active_count,
            waiting_count,
        );
        if !active.is_empty() {
            out.push_str("open_agenda:\n");
            for item in active.iter().take(3) {
                out.push_str(&format!(
                    "- [{}|{}] {}\n",
                    item.id,
                    item.status.as_str(),
                    item.title
                ));
            }
        }
        out.push_str(
            "rules: Use `fabushi_proactive_schedule` for long-running/unfinished tasks instead of polling in-turn; keep mutable notes in `scratch_json` separate from `goal`; never blindly retry expired logins/OAuth/GPU runs — pause and hand back safely with exact last verified state.\n[/FABUSHI_BUTLER_CONTEXT]",
        );
        out
    }

    pub(crate) fn build_budget_snapshot(
        &self,
        bot_id: &str,
        policy: &BotRuntimePolicy,
        ledger: &BudgetLedgerRow,
        now_ms: i64,
    ) -> Result<ProactiveBudgetSnapshot, ProactiveError> {
        let (active_commitments, waiting_user_commitments) =
            self.store.count_active_commitments(bot_id)?;
        Ok(ProactiveBudgetSnapshot {
            bot_id: bot_id.to_string(),
            day_key: ledger.day_key.clone(),
            tokens_used: ledger.tokens_used,
            tokens_cap: policy.daily_proactive_token_cap,
            chat_nudges_used: ledger.chat_nudges_used,
            chat_nudges_cap: policy.daily_chat_nudge_cap,
            moments_used: ledger.moments_used,
            moments_cap: policy.daily_moment_cap,
            tier0_checks: ledger.tier0_checks,
            tier2_llm_wakes: ledger.tier2_llm_wakes,
            quiet_hours_active: gate::is_quiet_hours_active(policy, now_ms),
            active_commitments,
            waiting_user_commitments,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_run(
        &self,
        commitment: &ProactiveCommitment,
        tier_reached: u8,
        outcome_kind: &str,
        delivery_channel: DeliveryChannel,
        tokens_used: u64,
        duration_ms: u64,
        detail: Option<String>,
        created_at_ms: i64,
    ) {
        let run = ProactiveCheckRun {
            id: format!("prun_{}", Uuid::new_v4().simple()),
            commitment_id: commitment.id.clone(),
            bot_id: commitment.bot_id.clone(),
            tier_reached,
            outcome_kind: outcome_kind.to_string(),
            delivery_channel,
            tokens_used,
            duration_ms,
            detail,
            created_at_ms,
        };
        let _ = self.store.record_check_run(&run);
    }
}

pub(crate) fn normalize_json_string(
    raw: Option<&str>,
    default_val: &str,
) -> Result<String, ProactiveError> {
    let text = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_val);
    let parsed: serde_json::Value = serde_json::from_str(text)?;
    Ok(serde_json::to_string(&parsed)?)
}
