//! Core domain types, commitment models, and error taxonomy for the Layer-1
//! Fabushi Proactive Butler Engine (`fabushi_harness::proactive`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::feed::FeedError;
use crate::scheduler::SchedulerError;
use crate::storage::StorageError;

pub use crate::proactive::types_bridge::{
    ButlerMomentDraft, ButlerMomentUpsertOutcome, DreamingReport, EvaluationReport,
    ProactiveEvent, ProactiveTurnDecision, ProactiveTurnExecutor, ProactiveTurnRequest,
    ProbeOutcome,
};

/// Default maximum probe evaluations before a commitment automatically expires.
pub const DEFAULT_MAX_CHECKS: u32 = 24;
/// Hard ceiling on per-commitment `max_checks` accepted from tools/APIs.
pub const MAX_ALLOWED_CHECKS: u32 = 100;
/// Minimum check interval (seconds) between deterministic Tier-0 probes.
pub const MIN_CHECK_INTERVAL_SECS: u64 = 60;
/// Default Tier-0 check interval (5 minutes).
pub const DEFAULT_CHECK_INTERVAL_SECS: u64 = 300;
/// Hard ceiling on concurrent active commitments per bot (prevents runaway self-scheduling).
pub const MAX_ACTIVE_COMMITMENTS_PER_BOT: u32 = 32;
/// Maximum consecutive probe errors before tripping the commitment circuit breaker.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// Errors returned by [`crate::proactive::FabushiProactiveService`] and its SQLite store.
#[derive(Debug, Error)]
pub enum ProactiveError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("scheduler error: {0}")]
    Scheduler(#[from] SchedulerError),
    #[error("feed error: {0}")]
    Feed(#[from] FeedError),
    #[error("invalid proactive argument: {0}")]
    InvalidArgument(String),
    #[error("proactive commitment `{0}` not found")]
    NotFound(String),
    #[error("proactive limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("proactive budget exhausted: {0}")]
    BudgetExhausted(String),
    #[error("proactive backend unavailable: {0}")]
    Unavailable(String),
}

/// High-level category of a durable prospective commitment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentKind {
    #[default]
    WatchJob,
    FollowUp,
    Reminder,
    Routine,
    AmbientGoal,
}

impl CommitmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WatchJob => "watch_job",
            Self::FollowUp => "follow_up",
            Self::Reminder => "reminder",
            Self::Routine => "routine",
            Self::AmbientGoal => "ambient_goal",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "watch_job" | "watch" | "job" => Self::WatchJob,
            "follow_up" | "followup" => Self::FollowUp,
            "reminder" | "remind" => Self::Reminder,
            "routine" | "cron" | "recurring" => Self::Routine,
            "ambient_goal" | "ambient" | "goal" => Self::AmbientGoal,
            _ => Self::WatchJob,
        }
    }
}

/// Durable lifecycle state of a [`ProactiveCommitment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentStatus {
    #[default]
    Scheduled,
    Watching,
    Evaluating,
    WaitingUser,
    Snoozed,
    Resolved,
    AutoExpired,
    Cancelled,
    Failed,
}

impl CommitmentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Watching => "watching",
            Self::Evaluating => "evaluating",
            Self::WaitingUser => "waiting_user",
            Self::Snoozed => "snoozed",
            Self::Resolved => "resolved",
            Self::AutoExpired => "auto_expired",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scheduled" => Self::Scheduled,
            "watching" => Self::Watching,
            "evaluating" => Self::Evaluating,
            "waiting_user" => Self::WaitingUser,
            "snoozed" => Self::Snoozed,
            "resolved" => Self::Resolved,
            "auto_expired" => Self::AutoExpired,
            "cancelled" | "canceled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Scheduled,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Scheduled
                | Self::Watching
                | Self::Evaluating
                | Self::WaitingUser
                | Self::Snoozed
        )
    }

    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }
}

/// Whether a commitment retires atomically after one satisfaction (`Once`) or repeats (`Recurring`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceKind {
    #[default]
    Once,
    Recurring,
}

impl OccurrenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Recurring => "recurring",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "recurring" | "repeat" | "repeating" => Self::Recurring,
            _ => Self::Once,
        }
    }
}

/// Deterministic zero-LLM Tier-0 probe mechanism attached to a commitment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier0ProbeKind {
    #[default]
    None,
    FilePath,
    HttpEndpoint,
    WorkflowRun,
    ActivityTopic,
    TerminalProcess,
    BrowserTab,
    CustomHost,
}

impl Tier0ProbeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FilePath => "file_path",
            Self::HttpEndpoint => "http_endpoint",
            Self::WorkflowRun => "workflow_run",
            Self::ActivityTopic => "activity_topic",
            Self::TerminalProcess => "terminal_process",
            Self::BrowserTab => "browser_tab",
            Self::CustomHost => "custom_host",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "file_path" | "file" => Self::FilePath,
            "http_endpoint" | "http" | "url" => Self::HttpEndpoint,
            "workflow_run" | "workflow" => Self::WorkflowRun,
            "activity_topic" | "activity" => Self::ActivityTopic,
            "terminal_process" | "terminal" | "process" => Self::TerminalProcess,
            "browser_tab" | "browser" => Self::BrowserTab,
            "custom_host" | "host" => Self::CustomHost,
            _ => Self::None,
        }
    }
}

/// Configuration for a zero-LLM Tier-0 probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier0ProbeSpec {
    #[serde(default)]
    pub kind: Tier0ProbeKind,
    #[serde(default)]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_pattern: Option<String>,
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
}

fn default_interval_secs() -> u64 {
    DEFAULT_CHECK_INTERVAL_SECS
}

impl Default for Tier0ProbeSpec {
    fn default() -> Self {
        Self {
            kind: Tier0ProbeKind::None,
            target: String::new(),
            expected_pattern: None,
            interval_secs: DEFAULT_CHECK_INTERVAL_SECS,
        }
    }
}

/// Curated editorial archetype for butler-authored Living Moments ("动态").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButlerMomentArchetype {
    #[default]
    MilestoneArtifact,
    QuietObservation,
    SleepReflection,
    SoftProposal,
    InterventionNotice,
}

impl ButlerMomentArchetype {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MilestoneArtifact => "milestone_artifact",
            Self::QuietObservation => "quiet_observation",
            Self::SleepReflection => "sleep_reflection",
            Self::SoftProposal => "soft_proposal",
            Self::InterventionNotice => "intervention_notice",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "milestone_artifact" | "milestone" => Self::MilestoneArtifact,
            "quiet_observation" | "observation" => Self::QuietObservation,
            "sleep_reflection" | "dreaming" | "reflection" => Self::SleepReflection,
            "soft_proposal" | "proposal" => Self::SoftProposal,
            "intervention_notice" | "intervention" => Self::InterventionNotice,
            _ => Self::QuietObservation,
        }
    }
}

/// Four-way delivery surface chosen by the Horvitz + PRISM + GUM decision gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryChannel {
    #[default]
    Silent,
    Moments,
    ProactiveChat,
    InterventionCard,
}

impl DeliveryChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Moments => "moments",
            Self::ProactiveChat => "proactive_chat",
            Self::InterventionCard => "intervention_card",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "moments" => Self::Moments,
            "proactive_chat" | "chat" => Self::ProactiveChat,
            "intervention_card" | "intervention" => Self::InterventionCard,
            _ => Self::Silent,
        }
    }
}

/// Explicit user feedback action recorded in `proactive_surfaced_log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProactiveFeedbackKind {
    Accepted,
    Dismissed,
    Snoozed,
    MutedTopic,
}

impl ProactiveFeedbackKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Dismissed => "dismissed",
            Self::Snoozed => "snoozed",
            Self::MutedTopic => "muted_topic",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "accepted" | "accept" | "act" | "helpful" => Some(Self::Accepted),
            "dismissed" | "dismiss" | "less_like_this" => Some(Self::Dismissed),
            "snoozed" | "snooze" => Some(Self::Snoozed),
            "muted_topic" | "mute_topic" | "mute" => Some(Self::MutedTopic),
            _ => None,
        }
    }
}

/// Actionable button rendered on an [`ProactiveEvent::InterventionCard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterventionAction {
    pub id: String,
    pub label: String,
    pub action_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<String>,
}

impl InterventionAction {
    pub fn default_reauth_actions(commitment_id: &str) -> Vec<Self> {
        let payload = Some(serde_json::json!({ "commitment_id": commitment_id }).to_string());
        vec![
            Self {
                id: format!("act_reauth_{commitment_id}"),
                label: "重新授权并继续 / Re-authorize & Resume".to_string(),
                action_kind: "reauth_resume".to_string(),
                payload_json: payload.clone(),
            },
            Self {
                id: format!("act_inspect_{commitment_id}"),
                label: "立即查看 / Inspect Now".to_string(),
                action_kind: "inspect_now".to_string(),
                payload_json: payload.clone(),
            },
            Self {
                id: format!("act_snooze_{commitment_id}"),
                label: "1小时后提醒 / Snooze 1h".to_string(),
                action_kind: "snooze_1h".to_string(),
                payload_json: payload.clone(),
            },
            Self {
                id: format!("act_cancel_{commitment_id}"),
                label: "取消跟进 / Cancel Watch".to_string(),
                action_kind: "cancel_watch".to_string(),
                payload_json: payload,
            },
        ]
    }
}

/// Durable prospective commitment persisted in `proactive_commitments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProactiveCommitment {
    pub id: String,
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub title: String,
    /// Immutable standing objective; mutable LLM working notes belong strictly in `scratch_json`.
    pub goal: String,
    pub kind: CommitmentKind,
    pub occurrence: OccurrenceKind,
    pub status: CommitmentStatus,
    pub priority: u8,
    pub probe: Tier0ProbeSpec,
    pub next_check_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    pub scratch_json: String,
    pub evidence_refs_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    pub check_count: u32,
    pub max_checks: u32,
    pub backoff_step: u32,
    pub consecutive_failures: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Input payload for creating a new [`ProactiveCommitment`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateCommitmentInput {
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub kind: CommitmentKind,
    #[serde(default)]
    pub occurrence: OccurrenceKind,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub probe: Option<Tier0ProbeSpec>,
    #[serde(default)]
    pub next_check_at_ms: Option<i64>,
    #[serde(default)]
    pub check_in_secs: Option<u64>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
    #[serde(default)]
    pub coalesce_key: Option<String>,
    #[serde(default)]
    pub max_checks: Option<u32>,
    #[serde(default)]
    pub scratch_json: Option<String>,
    #[serde(default)]
    pub evidence_refs_json: Option<String>,
}

/// Partial update patch for an existing commitment (never overwrites immutable `goal`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCommitmentPatch {
    pub title: Option<String>,
    pub priority: Option<u8>,
    pub probe: Option<Tier0ProbeSpec>,
    pub next_check_at_ms: Option<i64>,
    pub expires_at_ms: Option<Option<i64>>,
    pub scratch_json: Option<String>,
    pub evidence_refs_json: Option<String>,
    pub coalesce_key: Option<Option<String>>,
    pub max_checks: Option<u32>,
    pub last_summary: Option<Option<String>>,
}

/// Real-time per-bot daily budget & agenda health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProactiveBudgetSnapshot {
    pub bot_id: String,
    pub day_key: String,
    pub tokens_used: u64,
    pub tokens_cap: u64,
    pub chat_nudges_used: u32,
    pub chat_nudges_cap: u32,
    pub moments_used: u32,
    pub moments_cap: u32,
    pub tier0_checks: u32,
    pub tier2_llm_wakes: u32,
    pub quiet_hours_active: bool,
    pub active_commitments: u32,
    pub waiting_user_commitments: u32,
}

/// Persisted execution telemetry row from `proactive_check_runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProactiveCheckRun {
    pub id: String,
    pub commitment_id: String,
    pub bot_id: String,
    pub tier_reached: u8,
    pub outcome_kind: String,
    pub delivery_channel: DeliveryChannel,
    pub tokens_used: u64,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub created_at_ms: i64,
}
