//! Offline sleep-time consolidation ("Dreaming") for the Fabushi Proactive Butler Engine.
//!
//! Runs during off-peak/idle hours at zero LLM tokens:
//! 1. Transitions overdue commitments (`expires_at_ms <= now`) to `AutoExpired`.
//! 2. Purges stale `proactive_surfaced_log` rows older than 30 days.
//! 3. Non-destructively checks L1 working memory health (`FabushiMemoryService`) and recent
//!    resolved commitments, publishing at most ONE quiet `SleepReflection` Moment if real
//!    milestones were achieved since the last consolidation (0 Moments when quiet).

use std::sync::Arc;

use crate::feed::{FabushiFeedService, FeedIconKind, FeedSeverity, FeedSignalKind};
use crate::memory::FabushiMemoryService;
use crate::proactive::gate::day_key_for_policy;
use crate::proactive::moments_bridge::publish_butler_moment;
use crate::proactive::store::ProactiveStore;
use crate::proactive::types::{
    ButlerMomentArchetype, ButlerMomentDraft, DreamingReport, ProactiveError,
};
use crate::security::BotPolicyStore;

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const SURFACED_LOG_RETENTION_DAYS: i64 = 30;

/// Executes one deterministic zero-token offline sleep-time consolidation pass.
pub fn run_dreaming_consolidation(
    store: &ProactiveStore,
    policy_store: &BotPolicyStore,
    feed: Option<&Arc<FabushiFeedService>>,
    memory: Option<&Arc<FabushiMemoryService>>,
    bot_id: Option<&str>,
    now_ms: i64,
) -> Result<DreamingReport, ProactiveError> {
    let (expired_commitments, pruned_logs) =
        store.prune_expired(now_ms, SURFACED_LOG_RETENTION_DAYS)?;

    let memory_lines = memory
        .and_then(|m| m.capture_frozen_snapshot().ok())
        .map(|snap| snap.memory_md.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);

    let since_ms = now_ms.saturating_sub(DAY_MS);
    let resolved = store.list_recently_resolved_commitments(bot_id, since_ms, 12)?;
    if resolved.is_empty() {
        return Ok(DreamingReport {
            expired_commitments,
            pruned_logs,
            published_moment_id: None,
            summary: format!(
                "Quiet dreaming pass: expired {expired_commitments} overdue commitments, pruned {pruned_logs} old logs (L1 memory lines: {memory_lines})."
            ),
        });
    }

    let target_bot = bot_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| resolved[0].bot_id.clone());
    let policy = policy_store.get_by_key(&target_bot);

    if !policy.dreaming_enabled || !policy.allow_autonomous_moments {
        return Ok(DreamingReport {
            expired_commitments,
            pruned_logs,
            published_moment_id: None,
            summary: format!(
                "Dreaming pruned {expired_commitments} expired commitments and {pruned_logs} logs (reflection publishing disabled by bot policy)."
            ),
        });
    }

    let Some(feed_svc) = feed else {
        return Ok(DreamingReport {
            expired_commitments,
            pruned_logs,
            published_moment_id: None,
            summary: format!(
                "Dreaming reviewed {} resolved commitments, expired {expired_commitments}, pruned {pruned_logs} (no feed service attached).",
                resolved.len()
            ),
        });
    };

    let day_key = day_key_for_policy(&policy, now_ms);
    let mut bullet_lines = Vec::new();
    for item in resolved.iter().take(4) {
        let note = item
            .last_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&item.goal);
        bullet_lines.push(format!("• {} — {}", item.title, note));
    }

    let title = format!("离线整理笔记 · 近期完成 {} 项跟进", resolved.len());
    let mut body = format!(
        "趁空闲帮你复盘整理了最近完成的事项，后续可随时复用：\n{}",
        bullet_lines.join("\n")
    );
    if expired_commitments > 0 {
        body.push_str(&format!(
            "\n另外顺手清理了 {expired_commitments} 条已过期的待办提醒。"
        ));
    }
    if memory_lines > 0 {
        body.push_str(&format!(
            "\n当前核心记忆笔记保持精简（{memory_lines} 行）。"
        ));
    }

    let draft = ButlerMomentDraft {
        bot_id: target_bot.clone(),
        bot_display_name: None,
        archetype: ButlerMomentArchetype::SleepReflection,
        title,
        body,
        dedup_key: Some(format!("proactive:dreaming:{target_bot}:{day_key}")),
        commitment_id: resolved.first().map(|c| c.id.clone()),
        tags: vec!["复盘".to_string(), "离线整理".to_string()],
        media_urls: Vec::new(),
        action_prompt: Some("展开看看昨晚整理的这几项进展，并帮我规划今天优先级。".to_string()),
        severity: FeedSeverity::Info,
        signal_kind: Some(FeedSignalKind::DigestBriefing),
        icon_kind: Some(FeedIconKind::SparkleInsight),
        why_shown: Some("butler:sleep_reflection".to_string()),
        target_chat_hint: resolved.first().and_then(|c| c.chat_id.clone()),
    };

    let published = publish_butler_moment(
        feed_svc,
        store,
        &policy,
        draft,
        None,
        "sleep_reflection",
        now_ms,
    )?;

    let post_id = published.map(|o| o.post.id);
    Ok(DreamingReport {
        expired_commitments,
        pruned_logs,
        published_moment_id: post_id.clone(),
        summary: format!(
            "Dreaming consolidated {} resolved commitments (expired={expired_commitments}, pruned={pruned_logs}, moment={}).",
            resolved.len(),
            post_id.as_deref().unwrap_or("none")
        ),
    })
}

impl crate::proactive::FabushiProactiveService {
    /// Executes one zero-token offline sleep-time consolidation ("dreaming") cycle.
    pub async fn run_dreaming_now(
        &self,
        bot_id: Option<&str>,
    ) -> Result<DreamingReport, ProactiveError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let report = run_dreaming_consolidation(
            &self.store,
            &self.policy_store,
            self.feed.as_ref(),
            self.memory.as_ref(),
            bot_id,
            now_ms,
        )?;
        if let Some(ref post_id) = report.published_moment_id {
            let target_bot = bot_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi")
                .to_string();
            let _ = self
                .events_tx
                .send(crate::proactive::types::ProactiveEvent::MomentPublished {
                    commitment_id: None,
                    bot_id: target_bot,
                    post_id: post_id.clone(),
                    archetype: ButlerMomentArchetype::SleepReflection,
                    coalesced: false,
                });
        }
        let _ = self.sync_next_wake_job();
        Ok(report)
    }
}
