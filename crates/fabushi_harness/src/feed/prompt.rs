//! Muse-grade proactive intelligence prompt assembly for Fabushi Feed v2.
//!
//! Enforces:
//! - Concrete time awareness (current UTC & local timestamp) for accurate deadlines/countdowns.
//! - Hard prohibition against generic communication coaching, message-rewriting tips, or
//!   ungrounded self-help platitudes.
//! - Honest `skip_reason` whenever concrete evidence is absent (never force-fabricating filler).
//! - Nonce-fenced untrusted evidence (`wrap_untrusted_data`) and strict URL allowlisting
//!   (public `https://` + allowlisted internal `fabushi://` deep-links).

use std::collections::HashSet;

use chrono::{Local, Utc};

use crate::feed::reco_profile::UserRecommendationBrief;
use crate::feed::signals::prefers_chinese;
use crate::feed::taste::sanitize_taste_profile;
use crate::feed::types::{
    FeedBrief, FeedExternalContext, FeedPost, FeedTasteProfile, FeedTriggerKind,
};
use crate::memory::FabushiMemoryService;
use crate::security::policy::wrap_untrusted_data;

const MAX_RECENT_POSTS_IN_PROMPT: usize = 14;
const MAX_L1_SECTION_CHARS: usize = 1_600;
const MAX_SNIPPET_CHARS: usize = 600;

/// Assembles the system and user prompts for Muse-grade proactive intelligence synthesis.
pub fn build_generation_prompts(
    brief: &FeedBrief,
    taste: &FeedTasteProfile,
    memory: Option<&FabushiMemoryService>,
    external: &FeedExternalContext,
    recent_posts: &[FeedPost],
    topic_instruction: Option<&str>,
    trigger: FeedTriggerKind,
    allowed_urls: &HashSet<String>,
) -> (String, String) {
    build_generation_prompts_with_reco(
        brief,
        taste,
        None,
        memory,
        external,
        recent_posts,
        topic_instruction,
        trigger,
        allowed_urls,
    )
}

/// Variant of [`build_generation_prompts`] injecting the multi-horizon [`UserRecommendationBrief`].
#[allow(clippy::too_many_arguments)]
pub fn build_generation_prompts_with_reco(
    brief: &FeedBrief,
    taste: &FeedTasteProfile,
    reco_brief: Option<&UserRecommendationBrief>,
    memory: Option<&FabushiMemoryService>,
    external: &FeedExternalContext,
    recent_posts: &[FeedPost],
    topic_instruction: Option<&str>,
    trigger: FeedTriggerKind,
    allowed_urls: &HashSet<String>,
) -> (String, String) {
    let zh = prefers_chinese(external, brief, topic_instruction);
    let lang_rule = if zh {
        "- Language: Write in clear, crisp, natural Simplified Chinese (unless the user explicitly wrote a custom brief/topic in another language). Use canonical `action_label`: `\"立即开始\"` for `start_now`, `\"讨论\"` for `discuss`."
    } else {
        "- Language: Match the language of the user's brief or topic (default crisp English). Use canonical `action_label`: `\"Start now\"` for `start_now`, `\"Discuss\"` for `discuss`."
    };

    let system_prompt = format!(
        "\
You are Fabushi's proactive personal intelligence analyst (\"动态\").
Synthesize ONE concrete, high-signal, evidence-grounded intelligence card from the user's live workspace signals, active threads, workflows/schedules, memory, connected services, or verified web evidence.

Hard quality & honesty rules:
- Concrete substance ONLY: Every card MUST center on a real, specific entity/service/project, a concrete change/deadline/blocker/release, and its direct impact on the user.
- STRICT PROHIBITION: NEVER write generic communication etiquette tips, message-rewriting advice, phrasing coaching (e.g. \"问「现在呢？」时...\", \"把...换成...\", \"试着改写\"), trivial \"X 不等于 Y\" truisms, internal UI toggle/status chatter (e.g. \"开关已开不等于任务在跑\", \"暂存不等于已发送\"), or generic productivity platitudes.
- NO FORCED FILLER: Silence is ALWAYS better than low-nutrition filler. Do NOT repeat or resurrect any item in `Previously Published & Dismissed Posts`. If the provided evidence contains NO concrete, fresh, genuinely high-value signal, honestly return `{{\"skip_reason\": \"<brief concrete reason>\"}}`. Never fabricate events, deadlines, services, or URLs.
- Tone & formatting: Calm, direct, scannable (2-4 crisp sentences; use `\\n\\n` between paragraphs when helpful). Embed verified URLs inline naturally when citing a source or deep-link.
{lang_rule}
- STRICT URL GROUNDING: Every URL in `source_links`, `preview_cards`, `attachment_cards[].action_url`, `image_url`, or `body` MUST appear verbatim in `Grounded Source URLs (Strict Allowlist)` below (public `https://` or allowlisted `fabushi://`). NEVER invent, guess, or alter a URL.
- CANONICAL CTA ONLY: `action_kind` MUST be `\"start_now\"` (when a concrete fix, renewal, check, or workflow step should be executed now) or `\"discuss\"` (when a policy change, briefing, or follow-up warrants discussion). NEVER invent custom button text.
- STRUCTURED ATTACHMENT CARDS:
  - Whenever a real upcoming deadline, deletion, expiration, renewal, or scheduled event exists, ALWAYS set `deadline_at_ms` (Unix epoch ms) AND include a `kind: \"deadline\"` card in `attachment_cards` with concise `title`, concrete actionable `subtitle`, `due_at_ms`, and `tone` (`\"critical\"` if <=36h, `\"soon\"` if <=7d, else `\"info\"`).
  - For workflow failures, human checkpoints, pending approvals, or connector re-auth alerts, include a `kind: \"status\"` card with `badge_label`, `title`, `subtitle`, `meta_left`, `meta_right`, and `tone`.
  - For concrete multi-step remediation/tasks, include a `kind: \"checklist\"` card with `title` and `items: [{{\"label\": \"...\", \"done\": false}}]`.
- Output ONLY a single raw valid JSON object (no markdown prose before/after) with fields:
  `title` (string, crisp headline naming the concrete entity & event),
  `body` (string, 2-4 concise sentences with optional `\\n\\n` paragraph break),
  `signal_kind` (\"deadline\" | \"policy_change\" | \"action_required\" | \"workflow_alert\" | \"thread_followup\" | \"connector_health\" | \"digest_briefing\"),
  `severity` (\"urgent\" | \"high\" | \"normal\" | \"info\"),
  `icon_kind` (\"cloud_server\" | \"shield_policy\" | \"billing_card\" | \"calendar_deadline\" | \"workflow_alert\" | \"git_deploy\" | \"mail_notice\" | \"bot_thread\" | \"market_news\" | \"checklist_task\" | \"security_key\" | \"sparkle_insight\"),
  `icon` (single matching emoji fallback),
  `category` (short 1-2 word topic tag),
  `why_shown` (1 short concrete sentence explaining which signal/brief/project triggered this card),
  `source_origin` (optional concise source name, e.g. \"Workflows\", \"GitHub MCP\", \"Web Search\"),
  `dedup_key` (optional stable key for the underlying event, e.g. \"deadline:box-main-delete-2026-12-08\"),
  `target_chat_hint` (optional bot/session slug from signals if tied to a specific bot thread),
  `source_links` ([{{\"label\": \"...\", \"url\": \"<exact grounded url>\"}}]),
  `preview_cards` ([{{\"title\": \"...\", \"excerpt\": \"...\", \"url\": \"<exact grounded url>\", \"site_name\": \"...\", \"image_url\": null}}]),
  `attachment_cards` (array of `deadline` / `status` / `checklist` cards, or `[]`),
  `action_kind` (\"start_now\" or \"discuss\"),
  `action_label` (canonical label matching `action_kind`),
  `action_prompt` (concrete prompt the user's assistant can immediately execute or discuss),
  `deadline_at_ms` (Unix epoch milliseconds if a real upcoming deadline exists, else null)."
    );

    let now_utc = Utc::now();
    let now_local = Local::now();
    let mut sections = Vec::new();
    sections.push(format!(
        "## Current Time\nUTC: {}\nLocal: {}\nEpoch ms: {}",
        now_utc.to_rfc3339(),
        now_local.to_rfc3339(),
        now_utc.timestamp_millis()
    ));
    sections.push(format!("## Trigger\n{}", trigger.as_str()));
    if let Some(lang) = external
        .preferred_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sections.push(format!("## Preferred UI Language\n{lang}"));
    }
    sections.push(format!("## User Editorial Brief\n{}", brief.brief_text));

    if let Some(topic) = topic_instruction.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("## Explicit On-Demand Topic Request\n{topic}"));
    }

    let mut clean_taste = taste.clone();
    sanitize_taste_profile(&mut clean_taste);
    if !clean_taste.summary_text.trim().is_empty() {
        sections.push(format!(
            "## Distilled Taste Profile\n{}",
            clean_taste.summary_text
        ));
    }

    if let Some(reco) = reco_brief {
        if !reco.prompt_summary.trim().is_empty() {
            let fenced =
                wrap_untrusted_data("user_recommendation_brief", reco.prompt_summary.trim());
            sections.push(format!(
                "## User Interest & Avoidance Profile (Multi-Horizon)\n{fenced}"
            ));
        }
    }

    if !external.active_entities.is_empty() {
        let ents: Vec<String> = external
            .active_entities
            .iter()
            .map(|e| e.trim())
            .filter(|e| !e.is_empty())
            .take(16)
            .map(|e| truncate_chars(e, 80))
            .collect();
        if !ents.is_empty() {
            sections.push(format!(
                "## Active Entities & Tracked Projects\n{}",
                ents.join(", ")
            ));
        }
    }

    if !external.signals.is_empty() {
        let mut sig_blocks = Vec::new();
        for sig in external.signals.iter().take(10) {
            let mut raw = format!(
                "Kind: {} | Severity: {} | Origin: {}\nTitle: {}\nSummary: {}",
                sig.signal_kind.as_str(),
                sig.severity.as_str(),
                sig.source_origin.trim(),
                truncate_chars(sig.title.trim(), 140),
                truncate_chars(sig.summary.trim(), MAX_SNIPPET_CHARS),
            );
            if let Some(due) = sig.deadline_at_ms {
                raw.push_str(&format!("\nDeadline epoch ms: {due}"));
            }
            if let Some(ref u) = sig.url {
                raw.push_str(&format!("\nLink: {}", u.trim()));
            }
            if let Some(ref hint) = sig.target_chat_hint {
                raw.push_str(&format!("\nTarget Chat Hint: {}", hint.trim()));
            }
            if let Some(ref dk) = sig.dedup_key {
                raw.push_str(&format!("\nDedup Key: {}", dk.trim()));
            }
            let fenced = wrap_untrusted_data(&format!("signal:{}", sig.source_origin), &raw);
            sig_blocks.push(fenced.into_string());
        }
        sections.push(format!(
            "## Structured Live Signals (Priority Evidence — Untrusted Data)\n{}",
            sig_blocks.join("\n\n")
        ));
    }

    if !external.user_profile_summary.trim().is_empty() {
        sections.push(format!(
            "## User Profile\n{}",
            truncate_chars(external.user_profile_summary.trim(), MAX_L1_SECTION_CHARS)
        ));
    }

    let mut mem_lines = Vec::new();
    if let Some(mem_svc) = memory {
        if let Ok(frozen) = mem_svc.capture_frozen_snapshot() {
            if !frozen.user_md.trim().is_empty() {
                mem_lines.push(format!(
                    "[USER.md]\n{}",
                    truncate_chars(frozen.user_md.trim(), MAX_L1_SECTION_CHARS / 2)
                ));
            }
            if !frozen.memory_md.trim().is_empty() {
                mem_lines.push(format!(
                    "[MEMORY.md]\n{}",
                    truncate_chars(frozen.memory_md.trim(), MAX_L1_SECTION_CHARS / 2)
                ));
            }
        }
        let search_q = topic_instruction
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(brief.brief_text.as_str());
        if let Ok(hits) = mem_svc.search_memory(search_q, None, 5) {
            for hit in hits {
                mem_lines.push(format!(
                    "- [{}] {}",
                    hit.scope,
                    truncate_chars(&hit.content, 200)
                ));
            }
        }
    }
    for hl in &external.memory_highlights {
        if !hl.trim().is_empty() {
            mem_lines.push(format!("- {}", truncate_chars(hl.trim(), 200)));
        }
    }
    if !mem_lines.is_empty() {
        sections.push(format!("## 3-Tier Memory Context\n{}", mem_lines.join("\n")));
    }

    let mut goal_lines = Vec::new();
    for g in &external.active_goals {
        goal_lines.push(format!("- Goal: {}", truncate_chars(g.trim(), 180)));
    }
    for t in &external.active_tasks {
        goal_lines.push(format!("- Task: {}", truncate_chars(t.trim(), 180)));
    }
    for s in &external.active_schedules {
        goal_lines.push(format!("- Schedule: {}", truncate_chars(s.trim(), 180)));
    }
    if !goal_lines.is_empty() {
        sections.push(format!(
            "## Active Goals, Tasks & Schedules\n{}",
            goal_lines.join("\n")
        ));
    }

    if !external.connected_services.is_empty() {
        sections.push(format!(
            "## Connected Local Services / MCP\n{}",
            external.connected_services.join(", ")
        ));
    }

    if !recent_posts.is_empty() {
        let dedup_lines: Vec<String> = recent_posts
            .iter()
            .take(MAX_RECENT_POSTS_IN_PROMPT)
            .map(|p| {
                let status = if p.dismissed { "DISMISSED" } else { p.signal_kind.as_str() };
                format!(
                    "- [{}] {}: {}",
                    status,
                    truncate_chars(&p.title, 80),
                    truncate_chars(&p.body, 120)
                )
            })
            .collect();
        sections.push(format!(
            "## Previously Published & Dismissed Posts (DO NOT DUPLICATE OR RESURRECT)\n{}",
            dedup_lines.join("\n")
        ));
    }

    let all_snippets: Vec<_> = external
        .web_snippets
        .iter()
        .chain(external.mcp_snippets.iter())
        .collect();
    if !all_snippets.is_empty() {
        let mut fenced_blocks = Vec::new();
        for snip in all_snippets.into_iter().take(10) {
            let mut raw_block = format!(
                "Title: {}\nSnippet: {}",
                truncate_chars(snip.title.trim(), 140),
                truncate_chars(snip.content.trim(), MAX_SNIPPET_CHARS)
            );
            if let Some(ref u) = snip.url {
                if let Some(norm) = crate::feed::cards::validate_and_normalize_feed_link(u) {
                    raw_block.push_str(&format!("\nURL: {norm}"));
                }
            }
            let fenced = wrap_untrusted_data(&snip.origin, &raw_block);
            fenced_blocks.push(fenced.into_string());
        }
        sections.push(format!(
            "## Gathered External & Service Evidence (Untrusted Data)\n{}",
            fenced_blocks.join("\n\n")
        ));
    }

    let mut sorted_urls: Vec<&String> = allowed_urls.iter().collect();
    sorted_urls.sort();
    if sorted_urls.is_empty() {
        sections.push(
            "## Grounded Source URLs\n(None available — do NOT emit any URLs.)".to_string(),
        );
    } else {
        let list = sorted_urls
            .into_iter()
            .take(28)
            .enumerate()
            .map(|(idx, u)| format!("{}. {u}", idx + 1))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!(
            "## Grounded Source URLs (Strict Allowlist)\n{list}"
        ));
    }

    (system_prompt, sections.join("\n\n"))
}

/// Builds a targeted single-shot quality/JSON repair prompt citing exact rejection reasons.
pub(crate) fn build_repair_user_prompt(original_user_prompt: &str, issues: &[String]) -> String {
    let bullet_list = issues
        .iter()
        .map(|i| format!("- {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{original_user_prompt}\n\n\
## Quality & Format Correction Required\n\
Your previous draft was rejected for the following reason(s):\n\
{bullet_list}\n\n\
Fix ALL issues above and return ONLY one valid JSON object grounded strictly in the provided evidence \
(with canonical `action_label`, no generic communication/rewriting tips, and no ungrounded URLs). \
If no genuinely concrete, fresh, evidence-backed item exists, return `{{\"skip_reason\": \"no concrete new signal\"}}`."
    )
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
