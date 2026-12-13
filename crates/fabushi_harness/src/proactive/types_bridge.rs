//! Event, probe outcome, Tier-2 turn executor, Living Moments draft, and evaluation report types
//! re-exported through [`crate::proactive::types`].

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::feed::{FeedIconKind, FeedPost, FeedSeverity, FeedSignalKind};
use crate::proactive::types::{
    ButlerMomentArchetype, DeliveryChannel, InterventionAction, ProactiveCommitment, ProactiveError,
};

/// Unified Layer-1 broadcast events emitted by [`crate::proactive::FabushiProactiveService`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProactiveEvent {
    CommitmentChanged {
        commitment: ProactiveCommitment,
    },
    ChatMessage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commitment_id: Option<String>,
        bot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
        title: String,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommendation: Option<String>,
        urgency: u8,
        created_at_ms: i64,
    },
    InterventionCard {
        commitment_id: String,
        bot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
        title: String,
        last_verified_state: String,
        reason: String,
        recommendation: String,
        actions: Vec<InterventionAction>,
        created_at_ms: i64,
    },
    MomentPublished {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commitment_id: Option<String>,
        bot_id: String,
        post_id: String,
        archetype: ButlerMomentArchetype,
        coalesced: bool,
    },
    BudgetExhausted {
        bot_id: String,
        day_key: String,
        reason: String,
    },
}

/// Structured output returned by a deterministic Tier-0 watcher probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProbeOutcome {
    NoChange {
        fingerprint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    MaterialDelta {
        fingerprint: String,
        summary: String,
        urgency_hint: u8,
        #[serde(default)]
        evidence: Vec<String>,
    },
    Completed {
        fingerprint: String,
        summary: String,
        #[serde(default)]
        artifact_paths: Vec<String>,
    },
    NeedsUserIntervention {
        fingerprint: String,
        last_verified_state: String,
        reason: String,
        recommendation: String,
        actions: Vec<InterventionAction>,
    },
    Unavailable {
        reason: String,
    },
    TransientError {
        reason: String,
    },
}

impl ProbeOutcome {
    pub fn outcome_kind_str(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "no_change",
            Self::MaterialDelta { .. } => "material_delta",
            Self::Completed { .. } => "completed",
            Self::NeedsUserIntervention { .. } => "needs_user_intervention",
            Self::Unavailable { .. } => "unavailable",
            Self::TransientError { .. } => "transient_error",
        }
    }

    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::NoChange { fingerprint, .. }
            | Self::MaterialDelta { fingerprint, .. }
            | Self::Completed { fingerprint, .. }
            | Self::NeedsUserIntervention { fingerprint, .. } => Some(fingerprint.as_str()),
            Self::Unavailable { .. } | Self::TransientError { .. } => None,
        }
    }
}

/// Request handed to a real Layer-2 [`ProactiveTurnExecutor`] during Tier-2 escalation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProactiveTurnRequest {
    pub commitment: ProactiveCommitment,
    pub probe_outcome: ProbeOutcome,
    pub budget_remaining_tokens: u64,
    pub quiet_hours_active: bool,
    pub suggested_channel: DeliveryChannel,
}

/// Structured decision returned by a real [`ProactiveTurnExecutor`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProactiveTurnDecision {
    pub channel: DeliveryChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ButlerMomentArchetype>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub media_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_in_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_scratch_json: Option<String>,
    #[serde(default)]
    pub resolve: bool,
    #[serde(default)]
    pub waiting_user: bool,
    #[serde(default)]
    pub intervention_actions: Vec<InterventionAction>,
    #[serde(default)]
    pub tokens_used: u64,
}

/// Layer-2 LLM executor bridge invoked ONLY when Tier-0/Tier-1 gate escalates to Tier-2.
#[async_trait]
pub trait ProactiveTurnExecutor: Send + Sync {
    async fn execute_proactive_turn(
        &self,
        request: ProactiveTurnRequest,
    ) -> Result<ProactiveTurnDecision, ProactiveError>;
}

/// Input payload shared between `proactive::moments_bridge` and `FabushiFeedService::upsert_butler_moment`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ButlerMomentDraft {
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_display_name: Option<String>,
    pub archetype: ButlerMomentArchetype,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub media_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default)]
    pub severity: FeedSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_kind: Option<FeedSignalKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_kind: Option<FeedIconKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_shown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
}

/// Result returned by [`crate::feed::FabushiFeedService::upsert_butler_moment`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButlerMomentUpsertOutcome {
    pub post: FeedPost,
    pub coalesced: bool,
}

/// Report produced by a single [`crate::proactive::FabushiProactiveService::evaluate_commitment_now`] run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluationReport {
    pub commitment: ProactiveCommitment,
    pub tier_reached: u8,
    pub outcome_kind: String,
    pub delivery_channel: DeliveryChannel,
    pub tokens_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_post_id: Option<String>,
}

/// Summary produced by [`crate::proactive::FabushiProactiveService::run_dreaming_now`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamingReport {
    pub expired_commitments: u32,
    pub pruned_logs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_moment_id: Option<String>,
    pub summary: String,
}
