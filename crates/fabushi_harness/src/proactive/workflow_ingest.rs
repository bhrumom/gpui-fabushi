//! Real-time [`WorkflowRuntimeEvent`] ingestion into the 4-way Proactive Butler delivery gate
//! and Living Moments coalescing surface.

use chrono::Utc;

use crate::proactive::evaluator::sha256_str;
use crate::proactive::gate::{self, DeliveryGateInput};
use crate::proactive::types::{
    ButlerMomentDraft, CommitmentKind, CommitmentStatus, DeliveryChannel, OccurrenceKind,
    ProactiveCommitment, ProactiveError, ProactiveEvent, ProbeOutcome, Tier0ProbeSpec,
};
use crate::proactive::{FabushiProactiveService, SURFACED_DEDUP_WINDOW_MS, moments_bridge};
use crate::security::BotRuntimePolicy;
use crate::workflows::WorkflowRuntimeEvent;

impl FabushiProactiveService {
    /// Routes a live [`WorkflowRuntimeEvent`] through the Horvitz/quiet-hours/budget gate into
    /// `InterventionCard`, `ProactiveChat`, and/or Living Moments in real time (zero LLM tokens).
    pub fn ingest_workflow_event(
        &self,
        event: &WorkflowRuntimeEvent,
    ) -> Result<DeliveryChannel, ProactiveError> {
        let Some(sig) = moments_bridge::extract_workflow_signal(event) else {
            return Ok(DeliveryChannel::Silent);
        };
        let now_ms = Utc::now().timestamp_millis();
        let policy = self.policy_store.get_by_key(&sig.bot_id);
        if !policy.proactive_enabled {
            return Ok(DeliveryChannel::Silent);
        }

        let day_key = gate::day_key_for_policy(&policy, now_ms);
        let ledger = self
            .store
            .get_or_init_budget(&sig.bot_id, &day_key, now_ms)?;
        let budget = self.build_budget_snapshot(&sig.bot_id, &policy, &ledger, now_ms)?;
        let dedup_hash = sha256_str(&format!("wf:{}:{}:{}", sig.workflow_id, sig.title, sig.body));
        if self.store.has_active_surfaced_hash(
            &sig.bot_id,
            &dedup_hash,
            now_ms.saturating_sub(SURFACED_DEDUP_WINDOW_MS),
        )? {
            return Ok(DeliveryChannel::Silent);
        }

        if sig.needs_intervention {
            let _ = self.store.record_surfaced(
                &sig.bot_id,
                None,
                &sig.workflow_id,
                &dedup_hash,
                DeliveryChannel::InterventionCard,
                &sig.body,
                now_ms,
            );
            let _ = self.events_tx.send(ProactiveEvent::InterventionCard {
                commitment_id: sig.workflow_id.clone(),
                bot_id: sig.bot_id.clone(),
                chat_id: sig.chat_id.clone(),
                title: sig.title.clone(),
                last_verified_state: sig.body.clone(),
                reason: sig.body.clone(),
                recommendation: sig.recommendation.clone(),
                actions: sig.actions.clone(),
                created_at_ms: now_ms,
            });
            self.publish_workflow_moment(&sig, &policy, now_ms)?;
            return Ok(DeliveryChannel::InterventionCard);
        }

        let synthetic_commitment = ProactiveCommitment {
            id: format!("wf_evt_{}", sig.workflow_id),
            bot_id: sig.bot_id.clone(),
            chat_id: sig.chat_id.clone(),
            title: sig.title.clone(),
            goal: sig.body.clone(),
            kind: CommitmentKind::Routine,
            occurrence: OccurrenceKind::Recurring,
            status: CommitmentStatus::Watching,
            priority: sig.urgency,
            probe: Tier0ProbeSpec::default(),
            next_check_at_ms: now_ms,
            expires_at_ms: None,
            last_checked_at_ms: None,
            last_seen_fingerprint: None,
            last_summary: None,
            scratch_json: "{}".to_string(),
            evidence_refs_json: "[]".to_string(),
            coalesce_key: Some(sig.dedup_key.clone()),
            check_count: 0,
            max_checks: 1,
            backoff_step: 0,
            consecutive_failures: 0,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let outcome = ProbeOutcome::Completed {
            fingerprint: dedup_hash.clone(),
            summary: sig.body.clone(),
            artifact_paths: Vec::new(),
        };
        let foreground = self
            .foreground_active_bots
            .read()
            .contains(sig.bot_id.as_str());
        let decision = gate::evaluate_delivery_gate(&DeliveryGateInput {
            commitment: &synthetic_commitment,
            probe_outcome: &outcome,
            policy: &policy,
            budget: &budget,
            last_chat_nudge_at_ms: ledger.last_chat_nudge_at_ms,
            already_surfaced: false,
            category_suppressed: self.store.is_category_suppressed(
                &sig.bot_id,
                &sig.workflow_id,
                now_ms,
            )?,
            foreground_chat_active: foreground,
            now_ms,
            urgency: sig.urgency,
            value_score: sig.value_score,
            acceptance_prob: if sig.deliver_to_chat_requested {
                0.90
            } else {
                0.72
            },
            deadline_within_secs: None,
        });

        match decision.channel {
            DeliveryChannel::ProactiveChat => {
                let consumed = self.store.try_consume_budget(
                    &sig.bot_id,
                    &day_key,
                    0,
                    policy.daily_proactive_token_cap,
                    1,
                    policy.daily_chat_nudge_cap,
                    0,
                    policy.daily_moment_cap,
                    0,
                    now_ms,
                )?;
                if consumed {
                    let _ = self.store.record_surfaced(
                        &sig.bot_id,
                        None,
                        &sig.workflow_id,
                        &dedup_hash,
                        DeliveryChannel::ProactiveChat,
                        &sig.body,
                        now_ms,
                    );
                    let _ = self.events_tx.send(ProactiveEvent::ChatMessage {
                        commitment_id: None,
                        bot_id: sig.bot_id.clone(),
                        chat_id: sig.chat_id.clone(),
                        title: sig.title.clone(),
                        body: sig.body.clone(),
                        recommendation: Some(sig.recommendation.clone()),
                        urgency: sig.urgency,
                        created_at_ms: now_ms,
                    });
                    // Mirror verified milestone into Living Moments as well.
                    let _ = self.publish_workflow_moment(&sig, &policy, now_ms);
                    Ok(DeliveryChannel::ProactiveChat)
                } else {
                    self.publish_workflow_moment(&sig, &policy, now_ms)?;
                    Ok(DeliveryChannel::Moments)
                }
            }
            DeliveryChannel::Moments => {
                self.publish_workflow_moment(&sig, &policy, now_ms)?;
                Ok(DeliveryChannel::Moments)
            }
            DeliveryChannel::InterventionCard => {
                let _ = self.events_tx.send(ProactiveEvent::InterventionCard {
                    commitment_id: sig.workflow_id.clone(),
                    bot_id: sig.bot_id.clone(),
                    chat_id: sig.chat_id.clone(),
                    title: sig.title.clone(),
                    last_verified_state: sig.body.clone(),
                    reason: sig.body.clone(),
                    recommendation: sig.recommendation.clone(),
                    actions: sig.actions.clone(),
                    created_at_ms: now_ms,
                });
                Ok(DeliveryChannel::InterventionCard)
            }
            DeliveryChannel::Silent => Ok(DeliveryChannel::Silent),
        }
    }

    fn publish_workflow_moment(
        &self,
        sig: &moments_bridge::WorkflowProactiveSignal,
        policy: &BotRuntimePolicy,
        now_ms: i64,
    ) -> Result<Option<String>, ProactiveError> {
        let Some(ref feed) = self.feed else {
            return Ok(None);
        };
        let draft = ButlerMomentDraft {
            bot_id: sig.bot_id.clone(),
            bot_display_name: None,
            archetype: sig.archetype,
            title: sig.title.clone(),
            body: sig.body.clone(),
            dedup_key: Some(sig.dedup_key.clone()),
            commitment_id: None,
            tags: vec!["工作流".to_string(), sig.workflow_id.clone()],
            media_urls: Vec::new(),
            action_prompt: Some(format!("展开查看「{}」的详情并决定下一步。", sig.title)),
            severity: sig.severity,
            signal_kind: Some(sig.signal_kind),
            icon_kind: Some(sig.icon_kind),
            why_shown: Some(format!("butler:workflow:{}", sig.workflow_id)),
            target_chat_hint: sig.chat_id.clone(),
        };
        let Some(published) = moments_bridge::publish_butler_moment(
            feed,
            &self.store,
            policy,
            draft,
            None,
            &sig.workflow_id,
            now_ms,
        )?
        else {
            return Ok(None);
        };
        let post_id = published.post.id.clone();
        let _ = self.events_tx.send(ProactiveEvent::MomentPublished {
            commitment_id: None,
            bot_id: sig.bot_id.clone(),
            post_id: post_id.clone(),
            archetype: sig.archetype,
            coalesced: published.coalesced,
        });
        Ok(Some(post_id))
    }
}
