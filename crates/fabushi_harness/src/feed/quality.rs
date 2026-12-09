//! Deterministic anti-platitude & evidence quality gate for Fabushi Feed v2.
//!
//! Guarantees that low-value phrasing-coach cards (such as "问「现在呢？」时，带上刚改的那一步" +
//! "试着改写") or ungrounded self-help platitudes can NEVER enter the user's feed, while
//! enforcing canonical CTA labels and structured attachment cards on accepted posts.

use std::collections::HashSet;

use crate::feed::cards::{
    FeedAttachmentCard, FeedIconKind, FeedSeverity, FeedSignalKind, build_deadline_attachment_card,
    canonical_action_label, sanitize_attachment_cards, validate_and_normalize_feed_link,
};
use crate::feed::parser::GeneratedPostDraft;
use crate::feed::signals::{default_status_badge_and_tone, is_default_brief};
use crate::feed::taste::extract_topic_tokens;
use crate::feed::types::{FeedBrief, FeedExternalContext, FeedPost};

const MIN_BODY_CHARS: usize = 12;
const MAX_BODY_CHARS: usize = 1_600;
const MAX_TITLE_CHARS: usize = 160;

/// Chinese communication-coaching / phrasing-rewrite patterns that indicate a low-value meta-tip.
const ZH_COACH_PATTERNS: &[&str] = &[
    "试着改写",
    "改写一下",
    "改写成",
    "问「",
    "时，带上",
    "时带上",
    "沟通技巧",
    "沟通小贴士",
    "提问技巧",
    "回复模板",
    "话术",
    "高情商",
    "表达更清晰",
    "下次发消息",
    "让对方更快理解",
    "说话时可以",
    "聊天时可以",
    "这样问更好",
    "这样说更好",
    "日常小贴士",
    "效率小贴士",
    "不能只看开关",
    "还要核对任务状态",
    "这两件事要分开验证",
    "本次完成了0轮",
    "是两回事",
];

/// English communication-coaching / phrasing-rewrite patterns.
const EN_COACH_PATTERNS: &[&str] = &[
    "try rewriting",
    "instead of asking",
    "rephrase your message",
    "communication tip",
    "when texting",
    "phrasing tip",
    "pro tip: when asking",
    "say this instead",
    "how to ask better",
    "verify these two things separately",
    "don't just look at the switch",
];

/// Banned coaching CTA labels that models invent instead of canonical actions.
const BANNED_ACTION_LABELS: &[&str] = &[
    "试着改写",
    "试试改写",
    "改写",
    "润色一下",
    "try rewriting",
    "rephrase",
    "rewrite",
];

/// Context snapshot evaluated by [`evaluate_draft_quality`].
pub struct QualityContext<'a> {
    pub external: &'a FeedExternalContext,
    pub brief: &'a FeedBrief,
    pub topic_instruction: Option<&'a str>,
    pub has_concrete_evidence: bool,
    pub allowed_urls: &'a HashSet<String>,
    pub now_ms: i64,
}

/// Deterministic pass/fail verdict returned by the quality gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityVerdict {
    pub passed: bool,
    pub reasons: Vec<String>,
}

impl QualityVerdict {
    pub fn pass() -> Self {
        Self {
            passed: true,
            reasons: Vec::new(),
        }
    }

    pub fn reject(reasons: Vec<String>) -> Self {
        Self {
            passed: false,
            reasons,
        }
    }
}

/// Evaluates an LLM [`GeneratedPostDraft`] against deterministic anti-platitude, evidence
/// grounding, and schema quality rules before persistence.
pub fn evaluate_draft_quality(
    draft: &GeneratedPostDraft,
    ctx: &QualityContext<'_>,
) -> QualityVerdict {
    let mut reasons = Vec::new();
    let title = draft.title.trim();
    let body = draft.body.trim();

    if title.is_empty() || body.is_empty() {
        reasons.push("title and body must both be non-empty".to_string());
        return QualityVerdict::reject(reasons);
    }

    if !ctx.has_concrete_evidence {
        reasons.push(
            "no concrete workspace signals, tasks, memory, custom brief, or external evidence exist"
                .to_string(),
        );
        return QualityVerdict::reject(reasons);
    }

    let title_chars = title.chars().count();
    let body_chars = body.chars().count();
    if title_chars > MAX_TITLE_CHARS {
        reasons.push(format!(
            "title is too long ({title_chars} chars, max {MAX_TITLE_CHARS})"
        ));
    }
    if body_chars < MIN_BODY_CHARS {
        reasons.push(format!(
            "body is too short ({body_chars} chars, min {MIN_BODY_CHARS})"
        ));
    }
    if body_chars > MAX_BODY_CHARS {
        reasons.push(format!(
            "body is too long ({body_chars} chars, max {MAX_BODY_CHARS})"
        ));
    }

    const MAX_STALE_DEADLINE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
    if let Some(due_ms) = draft.deadline_at_ms {
        if due_ms <= 0 || ctx.now_ms.saturating_sub(due_ms) > MAX_STALE_DEADLINE_MS {
            reasons.push(
                "deadline_at_ms is invalid or more than 30 days in the past".to_string(),
            );
        }
    }

    let combined = format!("{title}\n{body}");
    let combined_lower = combined.to_ascii_lowercase();

    let has_grounded_url = draft_has_grounded_url(draft, ctx.allowed_urls);
    let has_operational_backing = !ctx.external.signals.is_empty()
        || !ctx.external.active_tasks.is_empty()
        || !ctx.external.active_schedules.is_empty();

    let action_label_lower = draft
        .action_label
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if BANNED_ACTION_LABELS
        .iter()
        .any(|banned| action_label_lower == *banned)
    {
        reasons.push(format!(
            "action_label `{}` is a generic coaching CTA instead of canonical StartNow/Discuss",
            draft.action_label.as_deref().unwrap_or_default().trim()
        ));
    }

    if let Some(hit) = detect_coaching_pattern(&combined, &combined_lower) {
        reasons.push(format!(
            "rejected communication-coaching / message-rewriting platitude (matched `{hit}`)"
        ));
    }

    let has_structured_anchor = has_grounded_url
        || draft.deadline_at_ms.is_some_and(|ms| ms > 0)
        || !draft.attachment_cards.is_empty();

    if !has_structured_anchor {
        let evidence_tokens = collect_evidence_anchor_tokens(ctx);
        if !evidence_tokens.is_empty() {
            let draft_tokens: HashSet<String> = extract_topic_tokens(&combined, 32)
                .into_iter()
                .collect();
            let overlaps = draft_tokens
                .iter()
                .any(|t| evidence_tokens.contains(t))
                || evidence_tokens
                    .iter()
                    .any(|et| et.chars().count() >= 2 && combined_lower.contains(et));
            if !overlaps && !has_operational_backing {
                reasons.push(
                    "draft is ungrounded filler: it shares no concrete entity, topic, URL, deadline, or card with the provided evidence".to_string(),
                );
            }
        }
    }

    if reasons.is_empty() {
        QualityVerdict::pass()
    } else {
        QualityVerdict::reject(reasons)
    }
}

/// Normalizes canonical CTA label, contextual vector `icon_kind`, sanitized `attachment_cards`,
/// and auto-attaches a `Deadline` or `Status` card when warranted by structured metadata.
pub fn normalize_and_enrich_post(
    post: &mut FeedPost,
    prefers_zh: bool,
    allowed_urls: Option<&HashSet<String>>,
    now_ms: i64,
) {
    post.action_label = canonical_action_label(post.action_kind, prefers_zh).to_string();

    if post.icon_kind == FeedIconKind::SparkleInsight {
        post.icon_kind = FeedIconKind::infer_from_legacy_icon_and_kind(&post.icon, post.signal_kind);
    }
    if post.icon.trim().is_empty() {
        post.icon = post.icon_kind.default_emoji().to_string();
    }

    post.attachment_cards =
        sanitize_attachment_cards(std::mem::take(&mut post.attachment_cards), allowed_urls, now_ms);

    let fallback_url = post.source_links.first().map(|l| l.url.clone());

    if let Some(due_ms) = post.deadline_at_ms.filter(|&ms| ms > 0) {
        let has_deadline_card = post
            .attachment_cards
            .iter()
            .any(|c| matches!(c, FeedAttachmentCard::Deadline { .. }));
        if !has_deadline_card {
            let subtitle = first_sentence(&post.body, 110);
            post.attachment_cards.insert(
                0,
                build_deadline_attachment_card(
                    &post.title,
                    &subtitle,
                    due_ms,
                    now_ms,
                    fallback_url.clone(),
                ),
            );
        }
    } else if post.attachment_cards.is_empty()
        && matches!(
            post.signal_kind,
            FeedSignalKind::WorkflowAlert
                | FeedSignalKind::ActionRequired
                | FeedSignalKind::ConnectorHealth
        )
        && post.severity >= FeedSeverity::High
    {
        let (badge, tone) = default_status_badge_and_tone(post.signal_kind, post.severity, prefers_zh);
        post.attachment_cards.push(FeedAttachmentCard::Status {
            badge_label: badge.to_string(),
            title: post.title.clone(),
            subtitle: first_sentence(&post.body, 120),
            meta_left: post.source_origin.clone(),
            meta_right: None,
            tone,
            action_url: fallback_url,
        });
    }

    if let Some(ref mut hint) = post.target_chat_hint {
        let cleaned = hint
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect::<String>();
        if cleaned.is_empty() {
            post.target_chat_hint = None;
        } else {
            *hint = cleaned;
        }
    }
}

fn detect_coaching_pattern(combined: &str, combined_lower: &str) -> Option<&'static str> {
    if combined.contains("把「") && combined.contains("换成「") {
        return Some("把「...」换成「...」");
    }
    for pat in ZH_COACH_PATTERNS {
        if combined.contains(pat) {
            return Some(pat);
        }
    }
    for pat in EN_COACH_PATTERNS {
        if combined_lower.contains(pat) {
            return Some(pat);
        }
    }
    None
}

fn is_grounded_link_or_fabushi(raw: &str, allowed_urls: &HashSet<String>) -> bool {
    validate_and_normalize_feed_link(raw)
        .is_some_and(|norm| norm.starts_with("fabushi://") || allowed_urls.contains(&norm))
}

fn draft_has_grounded_url(draft: &GeneratedPostDraft, allowed_urls: &HashSet<String>) -> bool {
    let link_hit = draft
        .source_links
        .iter()
        .any(|l| is_grounded_link_or_fabushi(&l.url, allowed_urls));
    if link_hit {
        return true;
    }
    let preview_hit = !allowed_urls.is_empty()
        && draft.preview_cards.iter().any(|c| {
            validate_and_normalize_feed_link(&c.url).is_some_and(|u| allowed_urls.contains(&u))
        });
    if preview_hit {
        return true;
    }
    let card_hit = draft.attachment_cards.iter().any(|c| {
        let u = match c {
            FeedAttachmentCard::Deadline { action_url, .. }
            | FeedAttachmentCard::Status { action_url, .. }
            | FeedAttachmentCard::Checklist { action_url, .. } => action_url.as_deref(),
        };
        u.is_some_and(|raw| is_grounded_link_or_fabushi(raw, allowed_urls))
    });
    if card_hit {
        return true;
    }
    if draft.body.split_whitespace().any(|tok| {
        let trimmed = tok.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | '（' | '）')
        });
        trimmed.starts_with("fabushi://") && validate_and_normalize_feed_link(trimmed).is_some()
    }) {
        return true;
    }
    allowed_urls.iter().any(|u| draft.body.contains(u.as_str()))
}

fn add_anchor_tokens(tokens: &mut HashSet<String>, text: &str) {
    for tok in extract_topic_tokens(text, 16) {
        tokens.insert(tok.to_ascii_lowercase());
    }
}

fn collect_evidence_anchor_tokens(ctx: &QualityContext<'_>) -> HashSet<String> {
    let mut tokens = HashSet::new();
    if let Some(topic) = ctx.topic_instruction {
        add_anchor_tokens(&mut tokens, topic);
    }
    if !is_default_brief(&ctx.brief.brief_text) {
        add_anchor_tokens(&mut tokens, &ctx.brief.brief_text);
    }
    for ent in &ctx.external.active_entities {
        let cleaned = ent.trim().to_ascii_lowercase();
        if cleaned.chars().count() >= 2 {
            tokens.insert(cleaned);
        }
        add_anchor_tokens(&mut tokens, ent);
    }
    for sig in &ctx.external.signals {
        add_anchor_tokens(&mut tokens, &sig.title);
        add_anchor_tokens(&mut tokens, &sig.summary);
        add_anchor_tokens(&mut tokens, &sig.source_origin);
    }
    for s in ctx
        .external
        .active_goals
        .iter()
        .chain(ctx.external.active_tasks.iter())
        .chain(ctx.external.active_schedules.iter())
        .chain(ctx.external.memory_highlights.iter())
    {
        add_anchor_tokens(&mut tokens, s);
    }
    for snip in ctx
        .external
        .web_snippets
        .iter()
        .chain(ctx.external.mcp_snippets.iter())
    {
        add_anchor_tokens(&mut tokens, &snip.title);
        add_anchor_tokens(&mut tokens, &snip.content);
    }
    if !ctx.external.user_profile_summary.trim().is_empty() {
        add_anchor_tokens(&mut tokens, &ctx.external.user_profile_summary);
    }
    tokens
}

fn first_sentence(body: &str, max_chars: usize) -> String {
    let first_line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(body.trim());
    let split = first_line
        .split(['。', '\n'])
        .next()
        .unwrap_or(first_line)
        .trim();
    if split.chars().count() <= max_chars {
        split.to_string()
    } else {
        let mut out: String = split.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
