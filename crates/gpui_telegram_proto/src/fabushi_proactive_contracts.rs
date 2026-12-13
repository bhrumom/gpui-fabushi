//! Canonical Wire Contracts for Fabushi Proactive Butler (`/api/v1/fabushi/proactive/*`).
//!
//! Shared across `gpui_telegram_server`, `gpui_telegram_client`, `gpui_telegram_cli`, and
//! `gpui_telegram_desktop` for proactive commitments, Tier-0 probes, per-bot restraint
//! policies, daily token/nudge/Moment budgets, check run telemetry, user feedback, and
//! sleep-time dreaming consolidation.

use serde::{Deserialize, Serialize};

/// Canonical HTTP API prefix for Fabushi Proactive Butler endpoints.
pub const FABUSHI_PROACTIVE_API_PREFIX: &str = "/api/v1/fabushi/proactive";

fn default_true() -> bool {
    true
}

fn default_quiet_hours_start_hour() -> u8 {
    23
}

fn default_quiet_hours_end_hour() -> u8 {
    8
}

fn default_quiet_hours_tz() -> String {
    "UTC".to_string()
}

fn default_daily_proactive_token_cap() -> u64 {
    30_000
}

fn default_daily_chat_nudge_cap() -> u32 {
    4
}

fn default_daily_moment_cap() -> u32 {
    3
}

fn default_min_chat_cooldown_secs() -> u64 {
    1_800
}

fn default_probe_kind() -> String {
    "none".to_string()
}

fn default_probe_interval_secs() -> u64 {
    300
}

fn default_commitment_kind() -> String {
    "follow_up".to_string()
}

fn default_occurrence() -> String {
    "once".to_string()
}

fn default_commitment_status() -> String {
    "scheduled".to_string()
}

fn default_priority() -> u8 {
    3
}

fn default_max_checks() -> u32 {
    24
}

/// Per-bot proactive butler restraint, quiet-hours, and budget policy wire DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactivePolicyDto {
    #[serde(default)]
    pub bot_id: String,
    #[serde(default = "default_true")]
    pub proactive_enabled: bool,
    #[serde(default = "default_true")]
    pub proactive_idle_only: bool,
    #[serde(default = "default_true")]
    pub quiet_hours_enabled: bool,
    #[serde(default = "default_quiet_hours_start_hour")]
    pub quiet_hours_start_hour: u8,
    #[serde(default = "default_quiet_hours_end_hour")]
    pub quiet_hours_end_hour: u8,
    #[serde(default = "default_quiet_hours_tz")]
    pub quiet_hours_tz: String,
    #[serde(default = "default_daily_proactive_token_cap")]
    pub daily_proactive_token_cap: u64,
    #[serde(default = "default_daily_chat_nudge_cap")]
    pub daily_chat_nudge_cap: u32,
    #[serde(default = "default_daily_moment_cap")]
    pub daily_moment_cap: u32,
    #[serde(default = "default_min_chat_cooldown_secs")]
    pub min_chat_cooldown_secs: u64,
    #[serde(default = "default_true")]
    pub dreaming_enabled: bool,
    #[serde(default = "default_true")]
    pub allow_autonomous_moments: bool,
}

impl Default for FabushiProactivePolicyDto {
    fn default() -> Self {
        Self {
            bot_id: String::new(),
            proactive_enabled: true,
            proactive_idle_only: true,
            quiet_hours_enabled: true,
            quiet_hours_start_hour: default_quiet_hours_start_hour(),
            quiet_hours_end_hour: default_quiet_hours_end_hour(),
            quiet_hours_tz: default_quiet_hours_tz(),
            daily_proactive_token_cap: default_daily_proactive_token_cap(),
            daily_chat_nudge_cap: default_daily_chat_nudge_cap(),
            daily_moment_cap: default_daily_moment_cap(),
            min_chat_cooldown_secs: default_min_chat_cooldown_secs(),
            dreaming_enabled: true,
            allow_autonomous_moments: true,
        }
    }
}

/// Deterministic zero-token Tier-0 probe specification attached to a commitment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveProbeDto {
    /// `"none" | "file_path" | "http_endpoint" | "workflow_run" | "activity_topic" | "terminal_process" | "browser_tab" | "custom_host"`
    #[serde(default = "default_probe_kind")]
    pub kind: String,
    #[serde(default)]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_pattern: Option<String>,
    #[serde(default = "default_probe_interval_secs")]
    pub interval_secs: u64,
}

impl Default for FabushiProactiveProbeDto {
    fn default() -> Self {
        Self {
            kind: default_probe_kind(),
            target: String::new(),
            expected_pattern: None,
            interval_secs: default_probe_interval_secs(),
        }
    }
}

/// Wire representation of a durable proactive butler commitment / watcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveCommitmentDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub goal: String,
    /// `"watch_job" | "follow_up" | "reminder" | "routine" | "ambient_goal"`
    #[serde(default = "default_commitment_kind")]
    pub kind: String,
    /// `"once" | "recurring"`
    #[serde(default = "default_occurrence")]
    pub occurrence: String,
    /// `"scheduled" | "watching" | "evaluating" | "waiting_user" | "snoozed" | "resolved" | "auto_expired" | "cancelled" | "failed"`
    #[serde(default = "default_commitment_status")]
    pub status: String,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub probe: FabushiProactiveProbeDto,
    #[serde(default)]
    pub next_check_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    #[serde(default)]
    pub check_count: u32,
    #[serde(default = "default_max_checks")]
    pub max_checks: u32,
    #[serde(default)]
    pub backoff_step: u32,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for FabushiProactiveCommitmentDto {
    fn default() -> Self {
        Self {
            id: String::new(),
            bot_id: String::new(),
            chat_id: None,
            title: String::new(),
            goal: String::new(),
            kind: default_commitment_kind(),
            occurrence: default_occurrence(),
            status: default_commitment_status(),
            priority: default_priority(),
            probe: FabushiProactiveProbeDto::default(),
            next_check_at_ms: 0,
            expires_at_ms: None,
            last_checked_at_ms: None,
            last_summary: None,
            coalesce_key: None,
            check_count: 0,
            max_checks: default_max_checks(),
            backoff_step: 0,
            consecutive_failures: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }
}

/// Request payload for `POST /api/v1/fabushi/proactive/commitments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveCreateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub title: String,
    pub goal: String,
    #[serde(default = "default_commitment_kind")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<FabushiProactiveProbeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_in_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_checks: Option<u32>,
}

impl Default for FabushiProactiveCreateRequest {
    fn default() -> Self {
        Self {
            bot_id: None,
            chat_id: None,
            title: String::new(),
            goal: String::new(),
            kind: default_commitment_kind(),
            occurrence: None,
            priority: None,
            probe: None,
            check_in_secs: None,
            next_check_at_ms: None,
            expires_in_secs: None,
            coalesce_key: None,
            max_checks: None,
        }
    }
}

/// Request payload for `POST /api/v1/fabushi/proactive/commitments/{id}/snooze`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveSnoozeRequest {
    pub duration_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request payload for `POST /api/v1/fabushi/proactive/feedback`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveFeedbackRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_hash: Option<String>,
    /// `"accepted" | "dismissed" | "snoozed" | "muted_topic"`
    pub feedback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_days: Option<u32>,
}

/// Response payload for `POST /api/v1/fabushi/proactive/feedback`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveFeedbackResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub recorded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppression_expires_at_ms: Option<i64>,
}

/// Daily proactive token, nudge, and Moment budget telemetry snapshot for a bot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveBudgetDto {
    #[serde(default)]
    pub bot_id: String,
    #[serde(default)]
    pub day_key: String,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub tokens_cap: u64,
    #[serde(default)]
    pub chat_nudges_used: u32,
    #[serde(default)]
    pub chat_nudges_cap: u32,
    #[serde(default)]
    pub moments_used: u32,
    #[serde(default)]
    pub moments_cap: u32,
    #[serde(default)]
    pub tier0_checks: u32,
    #[serde(default)]
    pub tier2_llm_wakes: u32,
    #[serde(default)]
    pub quiet_hours_active: bool,
    #[serde(default)]
    pub active_commitments: u32,
    #[serde(default)]
    pub waiting_user_commitments: u32,
}

/// Single check-run audit entry showing Tier-0/1/2 progression and delivery channel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveCheckRunDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub commitment_id: String,
    #[serde(default)]
    pub bot_id: String,
    #[serde(default)]
    pub tier_reached: u8,
    #[serde(default)]
    pub outcome_kind: String,
    #[serde(default)]
    pub delivery_channel: String,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
}

/// Response payload for `GET /api/v1/fabushi/proactive/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveStatusResponse {
    #[serde(default)]
    pub policy: FabushiProactivePolicyDto,
    #[serde(default)]
    pub budget: FabushiProactiveBudgetDto,
    #[serde(default)]
    pub commitments: Vec<FabushiProactiveCommitmentDto>,
    #[serde(default)]
    pub recent_runs: Vec<FabushiProactiveCheckRunDto>,
}

/// Response payload for `GET /api/v1/fabushi/proactive/commitments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveListResponse {
    #[serde(default)]
    pub commitments: Vec<FabushiProactiveCommitmentDto>,
}

/// Response payload for commitment creation, snooze, and cancellation endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveCommitmentResponse {
    #[serde(default)]
    pub commitment: FabushiProactiveCommitmentDto,
}

/// Response payload for `GET` and `PUT /api/v1/fabushi/proactive/policy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactivePolicyResponse {
    #[serde(default)]
    pub policy: FabushiProactivePolicyDto,
}

/// Response payload for `POST /api/v1/fabushi/proactive/commitments/{id}/trigger`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveTriggerResponse {
    #[serde(default)]
    pub commitment: FabushiProactiveCommitmentDto,
    #[serde(default)]
    pub tier_reached: u8,
    #[serde(default)]
    pub outcome_kind: String,
    #[serde(default)]
    pub delivery_channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Response payload for `POST /api/v1/fabushi/proactive/dreaming`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProactiveDreamingResponse {
    #[serde(default)]
    pub expired_commitments: u32,
    #[serde(default)]
    pub pruned_logs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_moment_id: Option<String>,
    #[serde(default)]
    pub summary: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proactive_contracts_full_roundtrip_serde() {
        let policy = FabushiProactivePolicyDto {
            bot_id: "bot:777000".to_string(),
            proactive_enabled: true,
            proactive_idle_only: true,
            quiet_hours_enabled: true,
            quiet_hours_start_hour: 22,
            quiet_hours_end_hour: 7,
            quiet_hours_tz: "Asia/Shanghai".to_string(),
            daily_proactive_token_cap: 45_000,
            daily_chat_nudge_cap: 5,
            daily_moment_cap: 4,
            min_chat_cooldown_secs: 1_200,
            dreaming_enabled: true,
            allow_autonomous_moments: true,
        };
        let probe = FabushiProactiveProbeDto {
            kind: "http_endpoint".to_string(),
            target: "https://status.example.com/health".to_string(),
            expected_pattern: Some("ok".to_string()),
            interval_secs: 180,
        };
        let commitment = FabushiProactiveCommitmentDto {
            id: "pcmt_1".to_string(),
            bot_id: "bot:777000".to_string(),
            chat_id: Some("chat:42".to_string()),
            title: "Watch release pipeline".to_string(),
            goal: "Notify once v2.62.0 artifact publishing finishes".to_string(),
            kind: "watch_job".to_string(),
            occurrence: "once".to_string(),
            status: "watching".to_string(),
            priority: 4,
            probe: probe.clone(),
            next_check_at_ms: 1_765_000_180_000,
            expires_at_ms: Some(1_765_086_400_000),
            last_checked_at_ms: Some(1_765_000_000_000),
            last_summary: Some("Build still running on macOS runner".to_string()),
            coalesce_key: Some("release:v2.62.0".to_string()),
            check_count: 3,
            max_checks: 24,
            backoff_step: 1,
            consecutive_failures: 0,
            created_at_ms: 1_764_999_000_000,
            updated_at_ms: 1_765_000_000_000,
        };
        let budget = FabushiProactiveBudgetDto {
            bot_id: "bot:777000".to_string(),
            day_key: "2026-12-13".to_string(),
            tokens_used: 4_200,
            tokens_cap: 45_000,
            chat_nudges_used: 1,
            chat_nudges_cap: 5,
            moments_used: 2,
            moments_cap: 4,
            tier0_checks: 18,
            tier2_llm_wakes: 2,
            quiet_hours_active: false,
            active_commitments: 2,
            waiting_user_commitments: 0,
        };
        let run = FabushiProactiveCheckRunDto {
            id: "prun_1".to_string(),
            commitment_id: "pcmt_1".to_string(),
            bot_id: "bot:777000".to_string(),
            tier_reached: 0,
            outcome_kind: "no_change".to_string(),
            delivery_channel: "silent".to_string(),
            tokens_used: 0,
            duration_ms: 37,
            detail: Some("ETag unchanged".to_string()),
            created_at_ms: 1_765_000_000_000,
        };

        let status = FabushiProactiveStatusResponse {
            policy: policy.clone(),
            budget,
            commitments: vec![commitment.clone()],
            recent_runs: vec![run],
        };
        let raw_status = serde_json::to_string(&status).expect("serialize status");
        let parsed_status: FabushiProactiveStatusResponse =
            serde_json::from_str(&raw_status).expect("deserialize status");
        assert_eq!(parsed_status, status);

        let create_req = FabushiProactiveCreateRequest {
            bot_id: Some("bot:777000".to_string()),
            chat_id: Some("chat:42".to_string()),
            title: "Watch video render".to_string(),
            goal: "Track final 20s MP4 output and post milestone".to_string(),
            kind: "watch_job".to_string(),
            occurrence: Some("once".to_string()),
            priority: Some(4),
            probe: Some(probe),
            check_in_secs: Some(120),
            next_check_at_ms: None,
            expires_in_secs: Some(7_200),
            coalesce_key: Some("video:promo-1".to_string()),
            max_checks: Some(16),
        };
        let parsed_create: FabushiProactiveCreateRequest =
            serde_json::from_str(&serde_json::to_string(&create_req).unwrap()).unwrap();
        assert_eq!(parsed_create, create_req);

        let snooze_req = FabushiProactiveSnoozeRequest {
            duration_secs: 3_600,
            reason: Some("In a meeting".to_string()),
        };
        let parsed_snooze: FabushiProactiveSnoozeRequest =
            serde_json::from_str(&serde_json::to_string(&snooze_req).unwrap()).unwrap();
        assert_eq!(parsed_snooze, snooze_req);

        let fb_req = FabushiProactiveFeedbackRequest {
            bot_id: Some("bot:777000".to_string()),
            commitment_id: Some("pcmt_1".to_string()),
            post_id: Some("fpost_9".to_string()),
            dedup_hash: Some("sha256:abc".to_string()),
            feedback: "muted_topic".to_string(),
            suppress_days: Some(7),
        };
        let parsed_fb: FabushiProactiveFeedbackRequest =
            serde_json::from_str(&serde_json::to_string(&fb_req).unwrap()).unwrap();
        assert_eq!(parsed_fb, fb_req);

        let fb_resp = FabushiProactiveFeedbackResponse {
            ok: true,
            recorded: true,
            commitment_id: Some("pcmt_1".to_string()),
            suppression_expires_at_ms: Some(1_765_604_800_000),
        };
        let parsed_fb_resp: FabushiProactiveFeedbackResponse =
            serde_json::from_str(&serde_json::to_string(&fb_resp).unwrap()).unwrap();
        assert_eq!(parsed_fb_resp, fb_resp);

        let list_resp = FabushiProactiveListResponse {
            commitments: vec![commitment.clone()],
        };
        let parsed_list: FabushiProactiveListResponse =
            serde_json::from_str(&serde_json::to_string(&list_resp).unwrap()).unwrap();
        assert_eq!(parsed_list, list_resp);

        let cmt_resp = FabushiProactiveCommitmentResponse {
            commitment: commitment.clone(),
        };
        let parsed_cmt: FabushiProactiveCommitmentResponse =
            serde_json::from_str(&serde_json::to_string(&cmt_resp).unwrap()).unwrap();
        assert_eq!(parsed_cmt, cmt_resp);

        let policy_resp = FabushiProactivePolicyResponse { policy };
        let parsed_pol: FabushiProactivePolicyResponse =
            serde_json::from_str(&serde_json::to_string(&policy_resp).unwrap()).unwrap();
        assert_eq!(parsed_pol, policy_resp);

        let trigger_resp = FabushiProactiveTriggerResponse {
            commitment,
            tier_reached: 2,
            outcome_kind: "completed".to_string(),
            delivery_channel: "moments".to_string(),
            detail: Some("Published coalesced milestone card".to_string()),
        };
        let parsed_trigger: FabushiProactiveTriggerResponse =
            serde_json::from_str(&serde_json::to_string(&trigger_resp).unwrap()).unwrap();
        assert_eq!(parsed_trigger, trigger_resp);

        let dreaming_resp = FabushiProactiveDreamingResponse {
            expired_commitments: 2,
            pruned_logs: 14,
            published_moment_id: Some("fpost_dream_1".to_string()),
            summary: "Consolidated 2 completed milestones into a quiet nightly note.".to_string(),
        };
        let parsed_dreaming: FabushiProactiveDreamingResponse =
            serde_json::from_str(&serde_json::to_string(&dreaming_resp).unwrap()).unwrap();
        assert_eq!(parsed_dreaming, dreaming_resp);
    }

    #[test]
    fn proactive_contracts_defaults_are_backward_compatible() {
        let policy: FabushiProactivePolicyDto = serde_json::from_str("{}").expect("empty policy");
        assert!(policy.proactive_enabled);
        assert!(policy.proactive_idle_only);
        assert!(policy.quiet_hours_enabled);
        assert_eq!(policy.quiet_hours_start_hour, 23);
        assert_eq!(policy.quiet_hours_end_hour, 8);
        assert_eq!(policy.quiet_hours_tz, "UTC");
        assert_eq!(policy.daily_proactive_token_cap, 30_000);
        assert_eq!(policy.daily_chat_nudge_cap, 4);
        assert_eq!(policy.daily_moment_cap, 3);
        assert_eq!(policy.min_chat_cooldown_secs, 1_800);
        assert!(policy.dreaming_enabled);
        assert!(policy.allow_autonomous_moments);
        assert_eq!(policy, FabushiProactivePolicyDto::default());

        let probe: FabushiProactiveProbeDto = serde_json::from_str("{}").expect("empty probe");
        assert_eq!(probe.kind, "none");
        assert_eq!(probe.interval_secs, 300);
        assert_eq!(probe, FabushiProactiveProbeDto::default());

        let commitment: FabushiProactiveCommitmentDto =
            serde_json::from_str(r#"{"id":"pcmt_min","title":"Check build"}"#)
                .expect("minimal commitment");
        assert_eq!(commitment.kind, "follow_up");
        assert_eq!(commitment.occurrence, "once");
        assert_eq!(commitment.status, "scheduled");
        assert_eq!(commitment.priority, 3);
        assert_eq!(commitment.max_checks, 24);
        assert_eq!(commitment.probe.kind, "none");

        let create_req: FabushiProactiveCreateRequest =
            serde_json::from_str(r#"{"title":"Follow up","goal":"Confirm deploy"}"#)
                .expect("minimal create request");
        assert_eq!(create_req.kind, "follow_up");
        assert_eq!(create_req.bot_id, None);
        assert_eq!(create_req.probe, None);
        let serialized_create = serde_json::to_string(&create_req).unwrap();
        assert!(!serialized_create.contains("coalesce_key"));
        assert!(!serialized_create.contains("max_checks"));

        let status: FabushiProactiveStatusResponse =
            serde_json::from_str("{}").expect("empty status response");
        assert!(status.commitments.is_empty());
        assert!(status.recent_runs.is_empty());
        assert!(status.policy.proactive_enabled);

        let dreaming: FabushiProactiveDreamingResponse =
            serde_json::from_str("{}").expect("empty dreaming response");
        assert_eq!(dreaming.expired_commitments, 0);
        assert_eq!(dreaming.published_moment_id, None);
    }
}
