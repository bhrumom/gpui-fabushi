//! Commitment evaluation pipeline, 4-way delivery dispatch, and post-evaluation lifecycle
//! transitions on [`crate::proactive::FabushiProactiveService`].

use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::proactive::gate::{self, DeliveryGateInput};
use crate::proactive::types::{
    ButlerMomentArchetype, CommitmentStatus, DeliveryChannel, EvaluationReport, InterventionAction,
    MAX_CONSECUTIVE_FAILURES, MIN_CHECK_INTERVAL_SECS, OccurrenceKind, ProactiveCommitment,
    ProactiveError, ProactiveEvent, ProactiveTurnDecision, ProactiveTurnRequest, ProbeOutcome,
    Tier0ProbeKind,
};
use crate::proactive::{
    FabushiProactiveService, SURFACED_DEDUP_WINDOW_MS, moments_bridge, normalize_json_string,
    watchers,
};
use crate::security::BotRuntimePolicy;

impl FabushiProactiveService {
    /// Evaluates one commitment end-to-end: Tier-0 probe → Tier-1 Horvitz/PRISM/GUM gate →
    /// optional Tier-2 LLM turn → 4-way delivery → lifecycle & backoff update.
    pub async fn evaluate_commitment_now(&self, id: &str) -> Result<EvaluationReport, ProactiveError> {
        let started_ms = Utc::now().timestamp_millis();
        let mut commitment = self
            .store
            .get_commitment(id)?
            .ok_or_else(|| ProactiveError::NotFound(id.to_string()))?;

        if commitment.status.is_terminal() {
            return Ok(EvaluationReport {
                commitment,
                tier_reached: 0,
                outcome_kind: "already_terminal".to_string(),
                delivery_channel: DeliveryChannel::Silent,
                tokens_used: 0,
                detail: Some("commitment already in terminal state".to_string()),
                published_post_id: None,
            });
        }

        if commitment.expires_at_ms.is_some_and(|exp| exp <= started_ms) {
            commitment.status = CommitmentStatus::AutoExpired;
            commitment.updated_at_ms = started_ms;
            let saved = self.store.update_commitment(&commitment)?;
            self.record_run(
                &saved,
                0,
                "auto_expired",
                DeliveryChannel::Silent,
                0,
                0,
                None,
                started_ms,
            );
            let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
                commitment: saved.clone(),
            });
            let _ = self.sync_next_wake_job();
            return Ok(EvaluationReport {
                commitment: saved,
                tier_reached: 0,
                outcome_kind: "auto_expired".to_string(),
                delivery_channel: DeliveryChannel::Silent,
                tokens_used: 0,
                detail: Some("commitment reached expires_at_ms".to_string()),
                published_post_id: None,
            });
        }

        let _ = self.store.transition_status(
            &commitment.id,
            None,
            CommitmentStatus::Evaluating,
            started_ms,
        )?;

        let probe_backend = self.probe_backend.read().clone();
        let probe_outcome = watchers::run_tier0_probe(
            &commitment,
            &self.state_db,
            probe_backend.as_ref(),
            started_ms,
        )
        .await;

        let now_ms = Utc::now().timestamp_millis();
        let policy = self.policy_store.get_by_key(&commitment.bot_id);
        let day_key = gate::day_key_for_policy(&policy, now_ms);
        let _ = self
            .store
            .record_tier0_check(&commitment.bot_id, &day_key, now_ms);
        let ledger = self
            .store
            .get_or_init_budget(&commitment.bot_id, &day_key, now_ms)?;
        let budget = self.build_budget_snapshot(&commitment.bot_id, &policy, &ledger, now_ms)?;

        let dedup_hash = compute_outcome_dedup_hash(&commitment.id, &probe_outcome);
        let already_surfaced = self.store.has_active_surfaced_hash(
            &commitment.bot_id,
            &dedup_hash,
            now_ms.saturating_sub(SURFACED_DEDUP_WINDOW_MS),
        )?;
        let category_key = commitment
            .coalesce_key
            .clone()
            .unwrap_or_else(|| commitment.kind.as_str().to_string());
        let category_suppressed =
            self.store
                .is_category_suppressed(&commitment.bot_id, &category_key, now_ms)?;
        let foreground_chat_active = self
            .foreground_active_bots
            .read()
            .contains(commitment.bot_id.as_str());

        let (urgency, value_score, acceptance_prob) =
            derive_signal_scores(&commitment, &probe_outcome);
        let deadline_within_secs = commitment
            .expires_at_ms
            .map(|exp| exp.saturating_sub(now_ms).max(0) as u64 / 1_000);

        let gate_decision = gate::evaluate_delivery_gate(&DeliveryGateInput {
            commitment: &commitment,
            probe_outcome: &probe_outcome,
            policy: &policy,
            budget: &budget,
            last_chat_nudge_at_ms: ledger.last_chat_nudge_at_ms,
            already_surfaced,
            category_suppressed,
            foreground_chat_active,
            now_ms,
            urgency,
            value_score,
            acceptance_prob,
            deadline_within_secs,
        });

        let mut tier_reached: u8 = match probe_outcome {
            ProbeOutcome::NoChange { .. }
            | ProbeOutcome::Unavailable { .. }
            | ProbeOutcome::TransientError { .. } => 0,
            _ => 1,
        };
        let mut final_channel = gate_decision.channel;
        let mut tokens_used = 0u64;
        let mut turn_decision: Option<ProactiveTurnDecision> = None;

        if gate_decision.needs_tier2_llm {
            let executor_opt = self.turn_executor.read().clone();
            if let Some(executor) = executor_opt {
                let remaining = budget.tokens_cap.saturating_sub(budget.tokens_used);
                if remaining > 0 {
                    let req = ProactiveTurnRequest {
                        commitment: commitment.clone(),
                        probe_outcome: probe_outcome.clone(),
                        budget_remaining_tokens: remaining,
                        quiet_hours_active: gate_decision.quiet_hours_active,
                        suggested_channel: gate_decision.channel,
                    };
                    match executor.execute_proactive_turn(req).await {
                        Ok(dec) => {
                            tier_reached = 2;
                            tokens_used = dec.tokens_used;
                            let total = self.store.record_tier2_tokens(
                                &commitment.bot_id,
                                &day_key,
                                tokens_used,
                                Utc::now().timestamp_millis(),
                            )?;
                            if total >= policy.daily_proactive_token_cap {
                                let _ = self.events_tx.send(ProactiveEvent::BudgetExhausted {
                                    bot_id: commitment.bot_id.clone(),
                                    day_key: day_key.clone(),
                                    reason: "daily_proactive_token_cap_reached".to_string(),
                                });
                            }
                            if let Some(ref scratch) = dec.updated_scratch_json {
                                if let Ok(norm) = normalize_json_string(Some(scratch), "{}") {
                                    commitment.scratch_json = norm;
                                }
                            }
                            final_channel = clamp_turn_channel(
                                dec.channel,
                                &probe_outcome,
                                gate_decision.quiet_hours_active,
                                urgency,
                            );
                            turn_decision = Some(dec);
                        }
                        Err(ProactiveError::Unavailable(reason)) => {
                            tracing::debug!(
                                commitment_id = %commitment.id,
                                reason = %reason,
                                "Tier-2 proactive executor unavailable; staying on Tier-1 channel"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(
                                commitment_id = %commitment.id,
                                error = %err,
                                "Tier-2 proactive turn failed; staying on Tier-1 channel"
                            );
                        }
                    }
                } else {
                    let _ = self.events_tx.send(ProactiveEvent::BudgetExhausted {
                        bot_id: commitment.bot_id.clone(),
                        day_key: day_key.clone(),
                        reason: "daily_proactive_token_cap_reached".to_string(),
                    });
                }
            }
        }

        let delivered_at_ms = Utc::now().timestamp_millis();
        let (delivered_channel, published_post_id) = self.deliver_outcome(
            &commitment,
            &probe_outcome,
            turn_decision.as_ref(),
            &policy,
            &day_key,
            &category_key,
            &dedup_hash,
            final_channel,
            urgency,
            delivered_at_ms,
        )?;

        self.apply_post_eval_lifecycle(
            &mut commitment,
            &probe_outcome,
            turn_decision.as_ref(),
            delivered_at_ms,
        )?;

        let duration_ms = delivered_at_ms.saturating_sub(started_ms).max(0) as u64;
        let detail = Some(gate_decision.reason);
        self.record_run(
            &commitment,
            tier_reached,
            probe_outcome.outcome_kind_str(),
            delivered_channel,
            tokens_used,
            duration_ms,
            detail.clone(),
            delivered_at_ms,
        );
        let _ = self.events_tx.send(ProactiveEvent::CommitmentChanged {
            commitment: commitment.clone(),
        });
        let _ = self.sync_next_wake_job();

        Ok(EvaluationReport {
            commitment,
            tier_reached,
            outcome_kind: probe_outcome.outcome_kind_str().to_string(),
            delivery_channel: delivered_channel,
            tokens_used,
            detail,
            published_post_id,
        })
    }

    /// Evaluates all currently due active commitments (up to 16 per wake) and re-arms `proactive:tick`.
    pub async fn run_due_commitments(&self) -> Result<Vec<EvaluationReport>, ProactiveError> {
        let now_ms = Utc::now().timestamp_millis();
        let due = self.store.list_due_commitments(now_ms, 16)?;
        let mut reports = Vec::with_capacity(due.len());
        for item in due {
            match self.evaluate_commitment_now(&item.id).await {
                Ok(rep) => reports.push(rep),
                Err(err) => {
                    tracing::warn!(
                        commitment_id = %item.id,
                        error = %err,
                        "failed evaluating due proactive commitment"
                    );
                }
            }
        }
        let _ = self.sync_next_wake_job();
        Ok(reports)
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_outcome(
        &self,
        commitment: &ProactiveCommitment,
        outcome: &ProbeOutcome,
        turn_decision: Option<&ProactiveTurnDecision>,
        policy: &BotRuntimePolicy,
        day_key: &str,
        category_key: &str,
        dedup_hash: &str,
        channel: DeliveryChannel,
        urgency: u8,
        now_ms: i64,
    ) -> Result<(DeliveryChannel, Option<String>), ProactiveError> {
        let title = turn_decision
            .and_then(|d| d.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&commitment.title)
            .to_string();
        let body = turn_decision
            .and_then(|d| d.body.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| summarize_probe_outcome(commitment, outcome));

        match channel {
            DeliveryChannel::Silent => Ok((DeliveryChannel::Silent, None)),
            DeliveryChannel::InterventionCard => {
                let (last_state, reason, recommendation, actions) = match outcome {
                    ProbeOutcome::NeedsUserIntervention {
                        last_verified_state,
                        reason,
                        recommendation,
                        actions,
                        ..
                    } => (
                        last_verified_state.clone(),
                        reason.clone(),
                        recommendation.clone(),
                        actions.clone(),
                    ),
                    _ => (
                        body.clone(),
                        turn_decision
                            .and_then(|d| d.body.clone())
                            .unwrap_or_else(|| body.clone()),
                        turn_decision
                            .and_then(|d| d.recommendation.clone())
                            .unwrap_or_else(|| "Review state and choose how to proceed.".to_string()),
                        turn_decision
                            .filter(|d| !d.intervention_actions.is_empty())
                            .map(|d| d.intervention_actions.clone())
                            .unwrap_or_else(|| {
                                InterventionAction::default_reauth_actions(&commitment.id)
                            }),
                    ),
                };
                let _ = self.store.record_surfaced(
                    &commitment.bot_id,
                    Some(&commitment.id),
                    category_key,
                    dedup_hash,
                    DeliveryChannel::InterventionCard,
                    &reason,
                    now_ms,
                );
                let _ = self.events_tx.send(ProactiveEvent::InterventionCard {
                    commitment_id: commitment.id.clone(),
                    bot_id: commitment.bot_id.clone(),
                    chat_id: commitment.chat_id.clone(),
                    title,
                    last_verified_state: last_state,
                    reason,
                    recommendation,
                    actions,
                    created_at_ms: now_ms,
                });
                Ok((DeliveryChannel::InterventionCard, None))
            }
            DeliveryChannel::ProactiveChat => {
                let consumed = self.store.try_consume_budget(
                    &commitment.bot_id,
                    day_key,
                    0,
                    policy.daily_proactive_token_cap,
                    1,
                    policy.daily_chat_nudge_cap,
                    0,
                    policy.daily_moment_cap,
                    0,
                    now_ms,
                )?;
                if !consumed {
                    let _ = self.events_tx.send(ProactiveEvent::BudgetExhausted {
                        bot_id: commitment.bot_id.clone(),
                        day_key: day_key.to_string(),
                        reason: "daily_chat_nudge_cap_reached".to_string(),
                    });
                    return self.deliver_as_moment(
                        commitment,
                        outcome,
                        turn_decision,
                        policy,
                        category_key,
                        now_ms,
                    );
                }
                let _ = self.store.record_surfaced(
                    &commitment.bot_id,
                    Some(&commitment.id),
                    category_key,
                    dedup_hash,
                    DeliveryChannel::ProactiveChat,
                    &body,
                    now_ms,
                );
                let _ = self.events_tx.send(ProactiveEvent::ChatMessage {
                    commitment_id: Some(commitment.id.clone()),
                    bot_id: commitment.bot_id.clone(),
                    chat_id: commitment.chat_id.clone(),
                    title,
                    body,
                    recommendation: turn_decision.and_then(|d| d.recommendation.clone()),
                    urgency,
                    created_at_ms: now_ms,
                });
                Ok((DeliveryChannel::ProactiveChat, None))
            }
            DeliveryChannel::Moments => self.deliver_as_moment(
                commitment,
                outcome,
                turn_decision,
                policy,
                category_key,
                now_ms,
            ),
        }
    }

    fn deliver_as_moment(
        &self,
        commitment: &ProactiveCommitment,
        outcome: &ProbeOutcome,
        turn_decision: Option<&ProactiveTurnDecision>,
        policy: &BotRuntimePolicy,
        category_key: &str,
        now_ms: i64,
    ) -> Result<(DeliveryChannel, Option<String>), ProactiveError> {
        let Some(ref feed) = self.feed else {
            return Ok((DeliveryChannel::Silent, None));
        };
        let archetype = turn_decision
            .and_then(|d| d.archetype)
            .unwrap_or(match outcome {
                ProbeOutcome::Completed { .. } => ButlerMomentArchetype::MilestoneArtifact,
                ProbeOutcome::NeedsUserIntervention { .. } => {
                    ButlerMomentArchetype::InterventionNotice
                }
                _ => ButlerMomentArchetype::QuietObservation,
            });
        let draft = moments_bridge::format_butler_moment_for_outcome(
            commitment,
            outcome,
            archetype,
            turn_decision.and_then(|d| d.title.as_deref()),
            turn_decision.and_then(|d| d.body.as_deref()),
            turn_decision.map(|d| d.tags.clone()).unwrap_or_default(),
            turn_decision
                .map(|d| d.media_urls.clone())
                .unwrap_or_default(),
            turn_decision.and_then(|d| d.action_prompt.clone()),
        );
        let Some(published) = moments_bridge::publish_butler_moment(
            feed,
            &self.store,
            policy,
            draft,
            Some(&commitment.id),
            category_key,
            now_ms,
        )?
        else {
            return Ok((DeliveryChannel::Silent, None));
        };
        let post_id = published.post.id.clone();
        let _ = self.events_tx.send(ProactiveEvent::MomentPublished {
            commitment_id: Some(commitment.id.clone()),
            bot_id: commitment.bot_id.clone(),
            post_id: post_id.clone(),
            archetype,
            coalesced: published.coalesced,
        });
        Ok((DeliveryChannel::Moments, Some(post_id)))
    }

    fn apply_post_eval_lifecycle(
        &self,
        commitment: &mut ProactiveCommitment,
        outcome: &ProbeOutcome,
        turn_decision: Option<&ProactiveTurnDecision>,
        now_ms: i64,
    ) -> Result<(), ProactiveError> {
        commitment.check_count = commitment.check_count.saturating_add(1);
        commitment.last_checked_at_ms = Some(now_ms);
        if let Some(fp) = outcome.fingerprint() {
            commitment.last_seen_fingerprint = Some(fp.to_string());
        }
        commitment.last_summary = Some(
            turn_decision
                .and_then(|d| d.body.clone())
                .unwrap_or_else(|| summarize_probe_outcome(commitment, outcome)),
        );

        let waiting_user = matches!(outcome, ProbeOutcome::NeedsUserIntervention { .. })
            || turn_decision.is_some_and(|d| d.waiting_user);
        let resolved = matches!(outcome, ProbeOutcome::Completed { .. })
            || turn_decision.is_some_and(|d| d.resolve);

        if waiting_user {
            commitment.status = CommitmentStatus::WaitingUser;
            commitment.backoff_step = 0;
            commitment.consecutive_failures = 0;
        } else if resolved {
            commitment.consecutive_failures = 0;
            commitment.backoff_step = 0;
            if commitment.occurrence == OccurrenceKind::Once {
                let _ = self.store.atomic_retire_once(&commitment.id, now_ms)?;
                commitment.status = CommitmentStatus::Resolved;
            } else {
                let wait_secs = turn_decision
                    .and_then(|d| d.next_check_in_secs)
                    .unwrap_or(commitment.probe.interval_secs)
                    .max(MIN_CHECK_INTERVAL_SECS);
                commitment.status = CommitmentStatus::Scheduled;
                commitment.next_check_at_ms =
                    now_ms.saturating_add(i64::try_from(wait_secs).unwrap_or(300) * 1_000);
            }
        } else if matches!(
            outcome,
            ProbeOutcome::Unavailable { .. } | ProbeOutcome::TransientError { .. }
        ) {
            commitment.consecutive_failures = commitment.consecutive_failures.saturating_add(1);
            if commitment.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                commitment.status = CommitmentStatus::Failed;
            } else {
                let wait_secs = gate::compute_next_backoff_secs(
                    commitment.probe.interval_secs,
                    commitment.backoff_step,
                );
                commitment.backoff_step = commitment.backoff_step.saturating_add(1).min(4);
                commitment.status = CommitmentStatus::Scheduled;
                commitment.next_check_at_ms =
                    now_ms.saturating_add(i64::try_from(wait_secs).unwrap_or(300) * 1_000);
            }
        } else if matches!(outcome, ProbeOutcome::NoChange { .. }) {
            commitment.consecutive_failures = 0;
            let wait_secs = gate::compute_next_backoff_secs(
                commitment.probe.interval_secs,
                commitment.backoff_step,
            );
            commitment.backoff_step = commitment.backoff_step.saturating_add(1).min(4);
            commitment.status = CommitmentStatus::Watching;
            commitment.next_check_at_ms =
                now_ms.saturating_add(i64::try_from(wait_secs).unwrap_or(300) * 1_000);
        } else {
            commitment.consecutive_failures = 0;
            commitment.backoff_step = 0;
            if commitment.occurrence == OccurrenceKind::Once
                && commitment.probe.kind == Tier0ProbeKind::None
                && turn_decision.and_then(|d| d.next_check_in_secs).is_none()
            {
                let _ = self.store.atomic_retire_once(&commitment.id, now_ms)?;
                commitment.status = CommitmentStatus::Resolved;
            } else {
                let wait_secs = turn_decision
                    .and_then(|d| d.next_check_in_secs)
                    .unwrap_or(commitment.probe.interval_secs)
                    .max(MIN_CHECK_INTERVAL_SECS);
                commitment.status = CommitmentStatus::Watching;
                commitment.next_check_at_ms =
                    now_ms.saturating_add(i64::try_from(wait_secs).unwrap_or(300) * 1_000);
            }
        }

        if commitment.status.is_active() && commitment.check_count >= commitment.max_checks {
            commitment.status = CommitmentStatus::AutoExpired;
        }
        commitment.updated_at_ms = now_ms;
        self.store.update_commitment(commitment)?;
        Ok(())
    }
}

fn derive_signal_scores(commitment: &ProactiveCommitment, outcome: &ProbeOutcome) -> (u8, f32, f32) {
    match outcome {
        ProbeOutcome::Completed { .. } => (commitment.priority.max(3).clamp(1, 5), 0.90, 0.88),
        ProbeOutcome::NeedsUserIntervention { .. } => {
            (commitment.priority.max(4).clamp(1, 5), 0.95, 0.92)
        }
        ProbeOutcome::MaterialDelta { urgency_hint, .. } => {
            let urg = (*urgency_hint).max(commitment.priority).clamp(1, 5);
            let val = 0.55 + (f32::from(urg) * 0.08);
            (urg, val.min(0.95), 0.78)
        }
        _ => (commitment.priority.clamp(1, 5), 0.0, 0.5),
    }
}

fn clamp_turn_channel(
    requested: DeliveryChannel,
    outcome: &ProbeOutcome,
    quiet_hours: bool,
    urgency: u8,
) -> DeliveryChannel {
    if quiet_hours
        && requested == DeliveryChannel::ProactiveChat
        && !matches!(outcome, ProbeOutcome::NeedsUserIntervention { .. })
        && urgency < 5
    {
        return DeliveryChannel::Moments;
    }
    requested
}

fn summarize_probe_outcome(commitment: &ProactiveCommitment, outcome: &ProbeOutcome) -> String {
    match outcome {
        ProbeOutcome::NoChange { detail, .. } => detail
            .clone()
            .unwrap_or_else(|| "No material change detected.".to_string()),
        ProbeOutcome::MaterialDelta { summary, .. } => summary.clone(),
        ProbeOutcome::Completed { summary, .. } => summary.clone(),
        ProbeOutcome::NeedsUserIntervention { reason, .. } => reason.clone(),
        ProbeOutcome::Unavailable { reason } | ProbeOutcome::TransientError { reason } => {
            format!("{}: {reason}", commitment.title)
        }
    }
}

fn compute_outcome_dedup_hash(commitment_id: &str, outcome: &ProbeOutcome) -> String {
    let key = format!(
        "{}|{}|{}",
        commitment_id,
        outcome.outcome_kind_str(),
        outcome.fingerprint().unwrap_or("")
    );
    sha256_str(&key)
}

pub(crate) fn sha256_str(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}
