//! Bridge between the Layer-1 Proactive Butler Engine and Living Moments (`FabushiFeedService`),
//! plus real-time `WorkflowRuntimeEvent` signal extraction.

use sha2::{Digest, Sha256};

use crate::feed::{
    FabushiFeedService, FeedError, FeedIconKind, FeedSeverity, FeedSignalKind,
};
use crate::proactive::gate::day_key_for_policy;
use crate::proactive::store::ProactiveStore;
use crate::proactive::types::{
    ButlerMomentArchetype, ButlerMomentDraft, ButlerMomentUpsertOutcome, DeliveryChannel,
    InterventionAction, ProactiveCommitment, ProactiveError, ProbeOutcome,
};
use crate::security::BotRuntimePolicy;
use crate::workflows::{WorkflowRunStatus, WorkflowRuntimeEvent};

const COALESCE_WINDOW_MS: i64 = 24 * 60 * 60 * 1_000;

/// Publishes or coalesces a curated butler Moment into `FabushiFeedService`, enforcing the bot's
/// daily Moment cap (coalesced updates on an active 24h living card do not consume an extra slot)
/// and recording the surfaced hash into `proactive_surfaced_log`.
#[allow(clippy::too_many_arguments)]
pub fn publish_butler_moment(
    feed: &FabushiFeedService,
    store: &ProactiveStore,
    policy: &BotRuntimePolicy,
    draft: ButlerMomentDraft,
    commitment_id: Option<&str>,
    category_key: &str,
    now_ms: i64,
) -> Result<Option<ButlerMomentUpsertOutcome>, ProactiveError> {
    if !policy.allow_autonomous_moments {
        return Ok(None);
    }

    let bot_id = draft.bot_id.trim().to_string();
    let day_key = day_key_for_policy(policy, now_ms);
    let will_coalesce = draft
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|key| feed.store().find_by_dedup_key(key).ok().flatten())
        .is_some_and(|existing| {
            !existing.dismissed && now_ms.saturating_sub(existing.created_at_ms) <= COALESCE_WINDOW_MS
        });

    if !will_coalesce {
        let ledger = store.get_or_init_budget(&bot_id, &day_key, now_ms)?;
        if ledger.moments_used >= policy.daily_moment_cap {
            return Ok(None);
        }
    }

    let summary_for_log = format!("{}: {}", draft.title.trim(), draft.body.trim());
    let dedup_hash = compute_moment_dedup_hash(&bot_id, draft.archetype, &draft.title, &draft.body);

    let outcome = match feed.upsert_butler_moment(draft) {
        Ok(ok) => ok,
        Err(FeedError::QualityRejected(_)) | Err(FeedError::RateLimited(_)) => return Ok(None),
        Err(err) => return Err(ProactiveError::Feed(err)),
    };

    if !outcome.coalesced {
        let _ = store.try_consume_budget(
            &bot_id,
            &day_key,
            0,
            policy.daily_proactive_token_cap,
            0,
            policy.daily_chat_nudge_cap,
            1,
            policy.daily_moment_cap,
            0,
            now_ms,
        )?;
    }

    let _ = store.record_surfaced(
        &bot_id,
        commitment_id,
        category_key,
        &dedup_hash,
        DeliveryChannel::Moments,
        &summary_for_log,
        now_ms,
    );

    Ok(Some(outcome))
}

/// Builds a concise, warm, non-plumbing butler [`ButlerMomentDraft`] from a commitment and probe outcome.
#[allow(clippy::too_many_arguments)]
pub fn format_butler_moment_for_outcome(
    commitment: &ProactiveCommitment,
    outcome: &ProbeOutcome,
    archetype: ButlerMomentArchetype,
    override_title: Option<&str>,
    override_body: Option<&str>,
    extra_tags: Vec<String>,
    media_urls: Vec<String>,
    action_prompt: Option<String>,
) -> ButlerMomentDraft {
    let title = override_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| commitment.title.clone());

    let body = override_body
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match outcome {
            ProbeOutcome::Completed {
                summary,
                artifact_paths,
                ..
            } => {
                if artifact_paths.is_empty() {
                    summary.clone()
                } else {
                    format!("{summary}\n产物 / Artifacts: {}", artifact_paths.join(", "))
                }
            }
            ProbeOutcome::MaterialDelta { summary, .. } => summary.clone(),
            ProbeOutcome::NeedsUserIntervention {
                last_verified_state,
                reason,
                recommendation,
                ..
            } => format!(
                "{reason}\n上次已确认状态：{last_verified_state}\n建议：{recommendation}"
            ),
            ProbeOutcome::NoChange { detail, .. } => detail
                .clone()
                .unwrap_or_else(|| commitment.goal.clone()),
            ProbeOutcome::Unavailable { reason } | ProbeOutcome::TransientError { reason } => {
                reason.clone()
            }
        });

    let severity = match outcome {
        ProbeOutcome::NeedsUserIntervention { .. } => FeedSeverity::High,
        ProbeOutcome::MaterialDelta { urgency_hint, .. } if *urgency_hint >= 4 => FeedSeverity::High,
        ProbeOutcome::Completed { .. } => FeedSeverity::Normal,
        _ => FeedSeverity::Info,
    };
    let dedup_key = commitment
        .coalesce_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(format!("proactive:commitment:{}", commitment.id)));

    let mut tags = extra_tags;
    if tags.is_empty() {
        tags.push(commitment.kind.as_str().to_string());
    }

    ButlerMomentDraft {
        bot_id: commitment.bot_id.clone(),
        bot_display_name: None,
        archetype,
        title,
        body,
        dedup_key,
        commitment_id: Some(commitment.id.clone()),
        tags,
        media_urls,
        action_prompt: action_prompt.or_else(|| {
            Some(format!(
                "跟我展开聊聊「{}」的最新进展和下一步安排。",
                commitment.title
            ))
        }),
        severity,
        signal_kind: None,
        icon_kind: None,
        why_shown: None,
        target_chat_hint: commitment.chat_id.clone(),
    }
}

/// Normalized signal extracted from a live [`WorkflowRuntimeEvent`] for 4-way proactive routing.
#[derive(Debug, Clone)]
pub struct WorkflowProactiveSignal {
    pub bot_id: String,
    pub chat_id: Option<String>,
    pub workflow_id: String,
    pub dedup_key: String,
    pub title: String,
    pub body: String,
    pub recommendation: String,
    pub urgency: u8,
    pub value_score: f32,
    pub archetype: ButlerMomentArchetype,
    pub severity: FeedSeverity,
    pub signal_kind: FeedSignalKind,
    pub icon_kind: FeedIconKind,
    pub needs_intervention: bool,
    pub deliver_to_chat_requested: bool,
    pub actions: Vec<InterventionAction>,
}

/// Extracts a structured proactive signal from a [`WorkflowRuntimeEvent`] (returns `None` for clean no-op skips).
pub fn extract_workflow_signal(event: &WorkflowRuntimeEvent) -> Option<WorkflowProactiveSignal> {
    match event {
        WorkflowRuntimeEvent::RunCompleted {
            workflow_id,
            workflow_name,
            owner_bot_id,
            target_chat_id,
            deliver_to_chat,
            output_summary,
            report,
            ..
        } => {
            if report.status == WorkflowRunStatus::Skipped || !report.should_deliver_notification() {
                return None;
            }
            let bot_id = resolve_bot_id(owner_bot_id.as_deref());
            let summary = non_empty_or(output_summary, "任务已完成并整理好最新结果。");
            Some(WorkflowProactiveSignal {
                bot_id,
                chat_id: target_chat_id.map(|id| id.to_string()),
                workflow_id: workflow_id.clone(),
                dedup_key: format!("proactive:workflow:{workflow_id}"),
                title: format!("已完成：{workflow_name}"),
                body: summary,
                recommendation: "如需调整参数或继续下一步，可直接点开对话告诉我。".to_string(),
                urgency: if *deliver_to_chat { 4 } else { 2 },
                value_score: 0.78,
                archetype: ButlerMomentArchetype::MilestoneArtifact,
                severity: FeedSeverity::Normal,
                signal_kind: FeedSignalKind::WorkflowAlert,
                icon_kind: FeedIconKind::ChecklistTask,
                needs_intervention: false,
                deliver_to_chat_requested: *deliver_to_chat,
                actions: Vec::new(),
            })
        }
        WorkflowRuntimeEvent::RunFailed {
            workflow_id,
            workflow_name,
            owner_bot_id,
            target_chat_id,
            deliver_to_chat,
            output_summary,
            report,
            ..
        } => {
            let bot_id = resolve_bot_id(owner_bot_id.as_deref());
            let err_detail = report
                .error
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(output_summary.as_str());
            let body = non_empty_or(err_detail, "执行中断，已保留现场未盲目重试。");
            Some(WorkflowProactiveSignal {
                bot_id,
                chat_id: target_chat_id.map(|id| id.to_string()),
                workflow_id: workflow_id.clone(),
                dedup_key: format!("proactive:workflow:{workflow_id}:failed"),
                title: format!("需要留意：{workflow_name} 执行异常"),
                body,
                recommendation: "建议先查看失败节点与日志，确认无误后再决定是否重新运行。".to_string(),
                urgency: 4,
                value_score: 0.85,
                archetype: ButlerMomentArchetype::InterventionNotice,
                severity: FeedSeverity::High,
                signal_kind: FeedSignalKind::WorkflowAlert,
                icon_kind: FeedIconKind::WorkflowAlert,
                needs_intervention: false,
                deliver_to_chat_requested: *deliver_to_chat,
                actions: Vec::new(),
            })
        }
        WorkflowRuntimeEvent::CheckpointRequired {
            workflow_id,
            workflow_name,
            owner_bot_id,
            target_chat_id,
            deliver_to_chat,
            run_id,
            reason,
            ..
        } => {
            let bot_id = resolve_bot_id(owner_bot_id.as_deref());
            let clean_reason = non_empty_or(reason, "需要你完成授权或确认后继续执行。");
            Some(WorkflowProactiveSignal {
                bot_id,
                chat_id: target_chat_id.map(|id| id.to_string()),
                workflow_id: workflow_id.clone(),
                dedup_key: format!("proactive:workflow:{workflow_id}:checkpoint:{run_id}"),
                title: format!("等待确认：{workflow_name}"),
                body: clean_reason,
                recommendation: "已安全暂停且未重复消耗资源；完成授权或确认后可一键继续。".to_string(),
                urgency: 5,
                value_score: 0.95,
                archetype: ButlerMomentArchetype::InterventionNotice,
                severity: FeedSeverity::Urgent,
                signal_kind: FeedSignalKind::ActionRequired,
                icon_kind: FeedIconKind::SecurityKey,
                needs_intervention: true,
                deliver_to_chat_requested: *deliver_to_chat,
                actions: InterventionAction::default_reauth_actions(run_id),
            })
        }
    }
}

fn resolve_bot_id(owner_bot_id: Option<&str>) -> String {
    owner_bot_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("fabushi")
        .to_string()
}

fn non_empty_or(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn compute_moment_dedup_hash(
    bot_id: &str,
    archetype: ButlerMomentArchetype,
    title: &str,
    body: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bot_id.as_bytes());
    hasher.update(b"|");
    hasher.update(archetype.as_str().as_bytes());
    hasher.update(b"|");
    hasher.update(title.trim().as_bytes());
    hasher.update(b"|");
    hasher.update(body.trim().as_bytes());
    hex::encode(hasher.finalize())
}

/// Appends an evolving milestone delta onto an existing butler Moment card without duplicating text.
pub(crate) fn coalesce_butler_body(existing: &str, update: &str, zh: bool) -> String {
    use crate::feed::moments_types::MAX_MOMENT_BODY_CHARS;

    let (a, b) = (existing.trim(), update.trim());
    if a.is_empty() || a == b {
        return b.chars().take(MAX_MOMENT_BODY_CHARS).collect();
    }
    if a.contains(b) {
        return a.chars().take(MAX_MOMENT_BODY_CHARS).collect();
    }
    let sep = if zh { "\n\n— 更新：" } else { "\n\n— Update: " };
    format!("{a}{sep}{b}")
        .chars()
        .take(MAX_MOMENT_BODY_CHARS)
        .collect()
}

/// Persists an accepted butler Moment audit row into `autonomous_publish_audit`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_butler_audit(
    store: &crate::feed::store::FeedStore,
    author_id: &str,
    bot_id: Option<i64>,
    title: &str,
    archetype: &str,
    tags: &[String],
    plumbing_penalty: f32,
    now_ms: i64,
) {
    use crate::feed::reco_engine::{AutonomousValueBreakdown, AutonomousValueDecision};
    use crate::feed::reco_store::AutonomousPublishAuditRow;

    let decision = AutonomousValueDecision {
        accepted: true,
        expected_value: 0.85,
        threshold: 0.50,
        reject_reason: None,
        breakdown: AutonomousValueBreakdown {
            plumbing_penalty,
            utility_score: 0.85,
            inferred_archetype: archetype.to_string(),
            ..Default::default()
        },
        matched_interests: tags.iter().take(4).cloned().collect(),
        recommendation_reason: format!("butler:{archetype}"),
    };
    let row = AutonomousPublishAuditRow::from_decision(author_id, bot_id, title, &decision, now_ms);
    let _ = store.record_autonomous_publish_audit(&row);
}
