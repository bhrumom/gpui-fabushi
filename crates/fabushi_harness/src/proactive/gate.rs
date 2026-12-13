//! Pure-Rust zero-token Horvitz + PRISM + GUM delivery gating, quiet-hours evaluation,
//! and exponential backoff calculation for the Fabushi Proactive Butler Engine.

use chrono::{TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::proactive::types::{
    DeliveryChannel, MIN_CHECK_INTERVAL_SECS, ProactiveBudgetSnapshot, ProactiveCommitment,
    ProbeOutcome,
};
use crate::scheduler::parse_timezone;
use crate::security::BotRuntimePolicy;

const CHAT_EU_THRESHOLD: f32 = 0.20;
const MOMENT_EU_THRESHOLD: f32 = 0.12;
const PRISM_UNCERTAINTY_LOW: f32 = 0.04;
const PRISM_UNCERTAINTY_HIGH: f32 = 0.25;
const MAX_BACKOFF_SECS: u64 = 3_600;

/// Inputs supplied to the deterministic Tier-1 [`evaluate_delivery_gate`] decision engine.
#[derive(Debug, Clone)]
pub struct DeliveryGateInput<'a> {
    pub commitment: &'a ProactiveCommitment,
    pub probe_outcome: &'a ProbeOutcome,
    pub policy: &'a BotRuntimePolicy,
    pub budget: &'a ProactiveBudgetSnapshot,
    pub last_chat_nudge_at_ms: Option<i64>,
    pub already_surfaced: bool,
    pub category_suppressed: bool,
    pub foreground_chat_active: bool,
    pub now_ms: i64,
    /// Urgency on a 1..=5 scale (`5` = critical/emergency, breaks expiring suppression).
    pub urgency: u8,
    /// Estimated objective value of the update in `[0.0, 1.0]`.
    pub value_score: f32,
    /// Estimated probability `[0.0, 1.0]` the user welcomes this update right now.
    pub acceptance_prob: f32,
    /// Optional time remaining until a hard deadline (seconds).
    pub deadline_within_secs: Option<u64>,
}

/// Deterministic decision produced by [`evaluate_delivery_gate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeliveryGateDecision {
    pub channel: DeliveryChannel,
    pub needs_tier2_llm: bool,
    pub chat_eu: f32,
    pub moment_eu: f32,
    pub disruption_cost: f32,
    pub quiet_hours_active: bool,
    pub reason: String,
}

/// Evaluates whether `now_ms` falls inside the bot's configured timezone-aware quiet hours window.
pub fn is_quiet_hours_active(policy: &BotRuntimePolicy, now_ms: i64) -> bool {
    if !policy.quiet_hours_enabled {
        return false;
    }
    let start = policy.quiet_hours_start_hour.min(23);
    let end = policy.quiet_hours_end_hour.min(23);
    if start == end {
        return false;
    }
    let tz: Tz = parse_timezone(Some(&policy.quiet_hours_tz)).unwrap_or(Tz::UTC);
    let utc = Utc
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Utc::now);
    let local_hour = utc.with_timezone(&tz).hour() as u8;
    if start > end {
        // Overnight window, e.g. 23:00 -> 08:00
        local_hour >= start || local_hour < end
    } else {
        // Same-day window, e.g. 13:00 -> 15:00
        local_hour >= start && local_hour < end
    }
}

/// Formats `YYYY-MM-DD` for daily budget accounting in the policy's configured IANA timezone.
pub fn day_key_for_policy(policy: &BotRuntimePolicy, now_ms: i64) -> String {
    let tz: Tz = parse_timezone(Some(&policy.quiet_hours_tz)).unwrap_or(Tz::UTC);
    let utc = Utc
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Utc::now);
    utc.with_timezone(&tz).format("%Y-%m-%d").to_string()
}

/// Computes exponential backoff (`base * 2^min(step, 4)`) bounded to `[60s, 3600s]`.
pub fn compute_next_backoff_secs(base_interval_secs: u64, backoff_step: u32) -> u64 {
    let base = base_interval_secs.max(MIN_CHECK_INTERVAL_SECS);
    let multiplier = 1u64 << backoff_step.min(4);
    base.saturating_mul(multiplier).min(MAX_BACKOFF_SECS)
}

/// Pure-Rust zero-token Horvitz expected-utility + PRISM uncertainty + GUM token-bucket gate.
pub fn evaluate_delivery_gate(input: &DeliveryGateInput<'_>) -> DeliveryGateDecision {
    let quiet_hours_active = is_quiet_hours_active(input.policy, input.now_ms);
    let urgency = input.urgency.clamp(1, 5);
    let value_score = input.value_score.clamp(0.0, 1.0);
    let acceptance_prob = input.acceptance_prob.clamp(0.0, 1.0);

    // 1. Global per-bot proactive switch.
    if !input.policy.proactive_enabled {
        return silent_decision(quiet_hours_active, "proactive_disabled");
    }

    // 2. Surfaced-log dedup prevents repeating already-delivered updates.
    if input.already_surfaced {
        return silent_decision(quiet_hours_active, "already_surfaced");
    }

    // 3. Tier-0 outcome fast-paths (0 LLM tokens!).
    match input.probe_outcome {
        ProbeOutcome::NoChange { .. } => {
            return silent_decision(quiet_hours_active, "tier0_no_change");
        }
        ProbeOutcome::Unavailable { .. } => {
            return silent_decision(quiet_hours_active, "probe_unavailable");
        }
        ProbeOutcome::TransientError { .. } => {
            return silent_decision(quiet_hours_active, "probe_transient_error");
        }
        ProbeOutcome::NeedsUserIntervention { .. } => {
            // Never blind retry auth/takeover/approval blocks.
            let moments_ok = input.policy.allow_autonomous_moments
                && input.budget.moments_used < input.budget.moments_cap;
            if quiet_hours_active && urgency < 4 && moments_ok {
                return DeliveryGateDecision {
                    channel: DeliveryChannel::Moments,
                    needs_tier2_llm: false,
                    chat_eu: 0.0,
                    moment_eu: 0.80,
                    disruption_cost: 0.55,
                    quiet_hours_active,
                    reason: "needs_user_intervention_quiet_moment".to_string(),
                };
            }
            return DeliveryGateDecision {
                channel: DeliveryChannel::InterventionCard,
                needs_tier2_llm: false,
                chat_eu: 1.0,
                moment_eu: 0.80,
                disruption_cost: if quiet_hours_active { 0.55 } else { 0.15 },
                quiet_hours_active,
                reason: "needs_user_intervention".to_string(),
            };
        }
        ProbeOutcome::MaterialDelta { .. } | ProbeOutcome::Completed { .. } => {}
    }

    // 4. Expiring per-category suppression (broken only by urgency == 5 escalation).
    if input.category_suppressed && urgency < 5 {
        return silent_decision(quiet_hours_active, "category_suppressed_expiring");
    }

    // 5. Horvitz Expected Utility + GUM token-bucket cooldown + foreground idle-only yield.
    let urgency_factor: f32 = match urgency {
        1 => 0.65,
        2 => 0.85,
        3 => 1.00,
        4 => 1.25,
        _ => 1.50,
    };
    let deadline_boost: f32 = match input.deadline_within_secs {
        Some(secs) if secs <= 3_600 => 0.25,
        Some(secs) if secs <= 14_400 => 0.12,
        _ => 0.0,
    };
    let cooldown_ms = i64::try_from(input.policy.min_chat_cooldown_secs)
        .unwrap_or(i64::MAX / 1_000)
        .saturating_mul(1_000);
    let cooldown_active = input
        .last_chat_nudge_at_ms
        .is_some_and(|last| cooldown_ms > 0 && input.now_ms.saturating_sub(last) < cooldown_ms);

    let mut disruption_cost: f32 = 0.15;
    if quiet_hours_active {
        disruption_cost += 0.55;
    }
    if input.foreground_chat_active && input.policy.proactive_idle_only {
        disruption_cost += 0.35;
    }
    if cooldown_active {
        disruption_cost += 0.45;
    }

    let chat_eu =
        value_score * acceptance_prob * urgency_factor + deadline_boost - (1.0 - acceptance_prob) * 0.35
            - disruption_cost;
    let moment_eu = value_score * acceptance_prob * 0.85 - (1.0 - acceptance_prob) * 0.10;

    // 6. Enforce hard daily budget caps.
    let chat_budget_ok = input.budget.chat_nudges_used < input.budget.chat_nudges_cap;
    let moment_budget_ok = input.policy.allow_autonomous_moments
        && input.budget.moments_used < input.budget.moments_cap;
    let tokens_budget_ok = input.budget.tokens_used < input.budget.tokens_cap;

    let (channel, reason) = if chat_budget_ok && chat_eu > CHAT_EU_THRESHOLD && chat_eu >= moment_eu
    {
        (DeliveryChannel::ProactiveChat, "horvitz_chat_eu_positive")
    } else if moment_budget_ok && moment_eu >= MOMENT_EU_THRESHOLD {
        let why = if quiet_hours_active {
            "quiet_hours_routed_to_moments"
        } else if cooldown_active {
            "gum_cooldown_routed_to_moments"
        } else if input.foreground_chat_active && input.policy.proactive_idle_only {
            "foreground_active_routed_to_moments"
        } else if !chat_budget_ok && chat_eu > CHAT_EU_THRESHOLD {
            "chat_cap_reached_routed_to_moments"
        } else {
            "peripheral_moments_eu_preferred"
        };
        (DeliveryChannel::Moments, why)
    } else if chat_budget_ok && chat_eu > CHAT_EU_THRESHOLD {
        (DeliveryChannel::ProactiveChat, "horvitz_chat_fallback")
    } else if !chat_budget_ok && !moment_budget_ok && (chat_eu > CHAT_EU_THRESHOLD || moment_eu >= MOMENT_EU_THRESHOLD) {
        (DeliveryChannel::Silent, "daily_delivery_caps_exhausted")
    } else {
        (DeliveryChannel::Silent, "below_expected_utility_threshold")
    };

    // 7. PRISM uncertainty band: invoke Tier-2 LLM ONLY when there is a real MaterialDelta
    //    requiring synthesis/judgment AND daily token budget remains. Deterministic Completed
    //    milestones and NoChange ticks stay strictly at 0 tokens!
    let in_prism_uncertainty = (chat_eu >= PRISM_UNCERTAINTY_LOW && chat_eu <= PRISM_UNCERTAINTY_HIGH)
        || (moment_eu >= PRISM_UNCERTAINTY_LOW && moment_eu <= PRISM_UNCERTAINTY_HIGH);
    let is_material_delta = matches!(input.probe_outcome, ProbeOutcome::MaterialDelta { .. });
    let commitment_wants_reasoning = !input.commitment.goal.trim().is_empty();
    let needs_tier2_llm = tokens_budget_ok
        && is_material_delta
        && commitment_wants_reasoning
        && (channel != DeliveryChannel::Silent || in_prism_uncertainty);

    DeliveryGateDecision {
        channel,
        needs_tier2_llm,
        chat_eu,
        moment_eu,
        disruption_cost,
        quiet_hours_active,
        reason: reason.to_string(),
    }
}

fn silent_decision(quiet_hours_active: bool, reason: &str) -> DeliveryGateDecision {
    DeliveryGateDecision {
        channel: DeliveryChannel::Silent,
        needs_tier2_llm: false,
        chat_eu: 0.0,
        moment_eu: 0.0,
        disruption_cost: if quiet_hours_active { 0.55 } else { 0.15 },
        quiet_hours_active,
        reason: reason.to_string(),
    }
}
