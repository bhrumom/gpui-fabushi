//! Structured multi-source proactive signals, deterministic operational signal surfacing,
//! and concrete-evidence presence checks for Fabushi Proactive Intelligence Feed v2.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::feed::cards::{
    FeedAttachmentCard, FeedCardTone, FeedIconKind, FeedSeverity, FeedSignalKind,
    build_deadline_attachment_card, canonical_action_label, sanitize_attachment_cards,
    validate_and_normalize_feed_link,
};
use crate::feed::generator::extract_url_domain;
use crate::feed::types::{
    DEFAULT_FEED_BRIEF, FeedActionKind, FeedBrief, FeedExternalContext, FeedPost, FeedSourceLink,
    FeedTriggerKind, LEGACY_DEFAULT_FEED_BRIEF,
};
use crate::memory::FabushiMemoryService;

/// Structured proactive signal harvested from a real workspace store, workflow engine,
/// scheduler, bot thread, MCP connector, or external feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSignalItem {
    pub id: String,
    pub signal_kind: FeedSignalKind,
    pub severity: FeedSeverity,
    pub icon_kind: FeedIconKind,
    pub source_origin: String,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub observed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
    #[serde(default)]
    pub suggested_action: FeedActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub attachment_cards: Vec<FeedAttachmentCard>,
    #[serde(default)]
    pub direct_surface_eligible: bool,
}

/// Returns `true` when `brief_text` is empty or matches either the v2 or legacy v1 system default.
pub fn is_default_brief(brief_text: &str) -> bool {
    let norm = normalize_ws(brief_text);
    norm.is_empty()
        || norm.eq_ignore_ascii_case(&normalize_ws(DEFAULT_FEED_BRIEF))
        || norm.eq_ignore_ascii_case(&normalize_ws(LEGACY_DEFAULT_FEED_BRIEF))
}

/// Infers whether the user prefers Simplified Chinese for feed copy and canonical CTA labels.
pub fn prefers_chinese(
    external: &FeedExternalContext,
    brief: &FeedBrief,
    topic_instruction: Option<&str>,
) -> bool {
    if let Some(lang) = external
        .preferred_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return lang.to_ascii_lowercase().starts_with("zh");
    }
    if let Some(topic) = topic_instruction {
        if contains_cjk(topic) {
            return true;
        }
    }
    if !is_default_brief(&brief.brief_text) && contains_cjk(&brief.brief_text) {
        return true;
    }
    if external
        .signals
        .iter()
        .any(|s| contains_cjk(&s.title) || contains_cjk(&s.summary))
    {
        return true;
    }
    external.memory_highlights.iter().any(|m| contains_cjk(m))
        || external.active_entities.iter().any(|e| contains_cjk(e))
}

/// Returns `true` iff at least one real concrete evidence source exists for synthesis.
///
/// Prevents calling the LLM on an empty default workspace (which previously forced the model
/// to hallucinate generic communication etiquette tips).
pub fn has_concrete_evidence(
    external: &FeedExternalContext,
    memory: Option<&FabushiMemoryService>,
    brief: &FeedBrief,
    topic_instruction: Option<&str>,
) -> bool {
    if topic_instruction
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if !external.signals.is_empty()
        || !external.web_snippets.is_empty()
        || !external.mcp_snippets.is_empty()
        || !external.active_tasks.is_empty()
        || !external.active_goals.is_empty()
        || !external.active_schedules.is_empty()
        || !external.memory_highlights.is_empty()
        || !external.active_entities.is_empty()
        || !external.user_profile_summary.trim().is_empty()
    {
        return true;
    }
    if !is_default_brief(&brief.brief_text) {
        return true;
    }
    if let Some(mem_svc) = memory {
        if let Ok(frozen) = mem_svc.capture_frozen_snapshot() {
            if !frozen.user_md.trim().is_empty() || !frozen.memory_md.trim().is_empty() {
                return true;
            }
        }
        if let Ok(hits) = mem_svc.search_memory(&brief.brief_text, None, 2) {
            if !hits.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Deterministically materializes a `direct_surface_eligible` operational [`FeedSignalItem`]
/// into a grounded [`FeedPost`] with structured `Deadline`/`Status` cards and canonical CTA.
pub fn materialize_operational_signal_post(
    signal: &FeedSignalItem,
    prefers_zh: bool,
    now_ms: i64,
) -> Option<FeedPost> {
    if !signal.direct_surface_eligible {
        return None;
    }
    let title = signal.title.trim();
    let summary = signal.summary.trim();
    if title.is_empty() || summary.is_empty() {
        return None;
    }

    let valid_url = signal
        .url
        .as_deref()
        .and_then(validate_and_normalize_feed_link);
    let mut source_links = Vec::new();
    if let Some(ref norm) = valid_url {
        let domain = if norm.starts_with("fabushi://") {
            "fabushi".to_string()
        } else {
            extract_url_domain(norm)
        };
        let label = if !signal.source_origin.trim().is_empty() {
            signal.source_origin.trim().to_string()
        } else if !domain.is_empty() {
            domain.clone()
        } else {
            title.to_string()
        };
        source_links.push(FeedSourceLink {
            label,
            url: norm.clone(),
            domain,
        });
    }

    let mut attachment_cards = sanitize_attachment_cards(signal.attachment_cards.clone(), None, now_ms);
    if let Some(due_ms) = signal.deadline_at_ms.filter(|&ms| ms > 0) {
        let has_deadline_card = attachment_cards
            .iter()
            .any(|c| matches!(c, FeedAttachmentCard::Deadline { .. }));
        if !has_deadline_card {
            attachment_cards.insert(
                0,
                build_deadline_attachment_card(title, summary, due_ms, now_ms, valid_url.clone()),
            );
        }
    } else if attachment_cards.is_empty()
        && matches!(
            signal.signal_kind,
            FeedSignalKind::WorkflowAlert
                | FeedSignalKind::ActionRequired
                | FeedSignalKind::ConnectorHealth
        )
    {
        let (badge, tone) = default_status_badge_and_tone(signal.signal_kind, signal.severity, prefers_zh);
        attachment_cards.push(FeedAttachmentCard::Status {
            badge_label: badge.to_string(),
            title: title.to_string(),
            subtitle: truncate_chars(summary, 140),
            meta_left: clean_opt_str(&signal.source_origin),
            meta_right: None,
            tone,
            action_url: valid_url.clone(),
        });
    }

    let action_kind = signal.suggested_action;
    let action_label = canonical_action_label(action_kind, prefers_zh).to_string();
    let action_prompt = signal
        .suggested_action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if prefers_zh {
                Some(format!("帮我处理「{title}」：{summary}"))
            } else {
                Some(format!("Help me resolve \"{title}\": {summary}"))
            }
        });

    let dedup_key = signal
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let sid = signal.id.trim();
            (!sid.is_empty()).then(|| format!("op:{}:{sid}", signal.signal_kind.as_str()))
        });

    let source_origin = clean_opt_str(&signal.source_origin);
    let why_shown = match (&source_origin, prefers_zh) {
        (Some(src), true) => format!("来自 {src} 的实时状态信号。"),
        (Some(src), false) => format!("Live operational signal from {src}."),
        (None, true) => "来自工作区实时运行状态的高优先级信号。".to_string(),
        (None, false) => "High-priority live signal from your workspace.".to_string(),
    };
    let created_ms = if signal.observed_at_ms > 0 {
        signal.observed_at_ms
    } else {
        now_ms
    };

    Some(FeedPost {
        id: format!("fpost_{}", Uuid::new_v4().simple()),
        title: title.to_string(),
        body: summary.to_string(),
        icon: signal.icon_kind.default_emoji().to_string(),
        category: signal.signal_kind.as_str().to_string(),
        why_shown,
        source_links,
        preview_cards: Vec::new(),
        action_kind,
        action_label,
        action_prompt,
        deadline_at_ms: signal.deadline_at_ms.filter(|&ms| ms > 0),
        is_read: false,
        is_liked: false,
        manual_rank: None,
        author_name: "Fabushi".to_string(),
        trigger_kind: FeedTriggerKind::AgentCreated,
        created_at_ms: created_ms,
        updated_at_ms: now_ms,
        deleted_at_ms: None,
        signal_kind: signal.signal_kind,
        severity: signal.severity,
        icon_kind: signal.icon_kind,
        attachment_cards,
        source_origin,
        dedup_key,
        dismissed: false,
        target_chat_hint: signal
            .target_chat_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 128)),
        ..Default::default()
    })
}

pub(crate) fn default_status_badge_and_tone(
    kind: FeedSignalKind,
    severity: FeedSeverity,
    prefers_zh: bool,
) -> (&'static str, FeedCardTone) {
    let tone = match severity {
        FeedSeverity::Urgent => FeedCardTone::Critical,
        FeedSeverity::High => FeedCardTone::Warning,
        FeedSeverity::Normal => FeedCardTone::Info,
        FeedSeverity::Info => FeedCardTone::Info,
    };
    let badge = match (kind, prefers_zh) {
        (FeedSignalKind::WorkflowAlert, true) => "执行异常",
        (FeedSignalKind::WorkflowAlert, false) => "Workflow Alert",
        (FeedSignalKind::ActionRequired, true) => "需要处理",
        (FeedSignalKind::ActionRequired, false) => "Action Required",
        (FeedSignalKind::ConnectorHealth, true) => "授权需要更新",
        (FeedSignalKind::ConnectorHealth, false) => "Re-auth Needed",
        (FeedSignalKind::PolicyChange, true) => "政策变更",
        (FeedSignalKind::PolicyChange, false) => "Policy Update",
        (_, true) => "待跟进",
        (_, false) => "Follow-up",
    };
    (badge, tone)
}

pub(crate) fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        )
    })
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_opt_str(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
