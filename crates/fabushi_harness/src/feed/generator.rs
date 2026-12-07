//! Autonomous editorial feed generation pipeline, prompt assembly, strict URL grounding,
//! untrusted-snippet nonce fencing, and topic deduplication.
//!
//! Security & honesty guarantees:
//! - Fail-closed when no real LLM driver is attached or configured (`FeedDriverError::Unavailable`);
//!   NEVER synthesizes fake/stub posts in production.
//! - Prompt reads only `brief`, distilled [`FeedTasteProfile`] summary (NEVER raw chat logs),
//!   L1/L2 memory, active goals/tasks/schedules, recent published titles (dedup), and nonce-fenced
//!   untrusted snippets (`wrap_untrusted_data`).
//! - Every emitted link & preview card URL MUST pass `SafeHttpPolicy::validate_url_syntax` +
//!   `browser_policy::is_public_http_url` AND appear verbatim in the gathered `allowed_urls` set.

use std::collections::HashSet;

use async_trait::async_trait;
use url::Url;
use uuid::Uuid;

use crate::feed::author::apply_author_identity_to_post;
use crate::feed::parser::GeneratedPostDraft;
use crate::feed::taste::extract_topic_tokens;
use crate::feed::types::{
    FeedActionKind, FeedAuthorIdentity, FeedBrief, FeedContextGatherRequest, FeedDriverError,
    FeedExternalContext, FeedPost, FeedPreviewCard, FeedSourceLink, FeedTasteProfile,
    FeedTriggerKind, RECENT_WINDOW_MS,
};
use crate::memory::FabushiMemoryService;
use crate::security::policy::{SafeHttpPolicy, wrap_untrusted_data};

const MAX_RECENT_POSTS_IN_PROMPT: usize = 12;
const MAX_L1_SECTION_CHARS: usize = 1_600;
const MAX_SNIPPET_CHARS: usize = 600;

/// Pluggable async driver bridging local LLM completion and real external/local context
/// gathering into [`crate::feed::FabushiFeedService`].
#[async_trait]
pub trait FeedGenerationDriver: Send + Sync {
    async fn gather_context(
        &self,
        req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError>;

    async fn synthesize_post(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, FeedDriverError>;

    /// Returns the authoritative Bot identity producing generated feed posts, if known.
    fn author_identity(&self) -> Option<FeedAuthorIdentity> {
        None
    }

    /// Hints that this driver currently has no local provider available and should go directly
    /// to [`Self::fallback_generate_post`] (e.g. authenticated server-side generation when the
    /// user configured API keys on the server rather than local OAuth subscriptions).
    fn prefers_fallback_generation(&self) -> bool {
        false
    }

    /// Optional fail-closed fallback generation path (e.g. authenticated server endpoint) invoked
    /// when local synthesis is unavailable. Returned posts are still SSRF-sanitized and persisted
    /// locally by [`crate::feed::FabushiFeedService`]. Returning `Ok(None)` signals no fallback.
    async fn fallback_generate_post(
        &self,
        _req: &FeedContextGatherRequest,
        _now_ms: i64,
    ) -> Result<Option<FeedPost>, FeedDriverError> {
        Ok(None)
    }
}

/// Validates that `raw` is a syntactically valid public HTTP(S) URL (blocks private IPs,
/// loopback, IMDS, non-HTTP schemes) and returns its normalized canonical string.
pub fn validate_and_normalize_public_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['.', ',', ';', ')', ']', '>']);
    if trimmed.is_empty() {
        return None;
    }
    let parsed = SafeHttpPolicy::validate_url_syntax(trimmed).ok()?;
    let canonical = parsed.as_str();
    if !browser_policy::is_public_http_url(canonical) {
        return None;
    }
    Some(canonical.to_string())
}

/// Extracts display domain (`host_str`) from a validated URL.
pub fn extract_url_domain(url_str: &str) -> String {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Filters user/agent manually supplied source links through public-HTTP(S) SSRF validation.
pub fn sanitize_manual_links(links: Vec<FeedSourceLink>) -> Vec<FeedSourceLink> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for link in links {
        let Some(norm_url) = validate_and_normalize_public_url(&link.url) else {
            continue;
        };
        if !seen.insert(norm_url.clone()) {
            continue;
        }
        let domain = if link.domain.trim().is_empty() {
            extract_url_domain(&norm_url)
        } else {
            link.domain.trim().to_string()
        };
        let label = if link.label.trim().is_empty() {
            domain.clone()
        } else {
            link.label.trim().to_string()
        };
        out.push(FeedSourceLink {
            label,
            url: norm_url,
            domain,
        });
    }
    out
}

/// Filters user/agent manually supplied preview cards through public-HTTP(S) SSRF validation.
pub fn sanitize_manual_preview_cards(cards: Vec<FeedPreviewCard>) -> Vec<FeedPreviewCard> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for card in cards {
        let Some(norm_url) = validate_and_normalize_public_url(&card.url) else {
            continue;
        };
        if !seen.insert(norm_url.clone()) {
            continue;
        }
        let domain = if card.domain.trim().is_empty() {
            extract_url_domain(&norm_url)
        } else {
            card.domain.trim().to_string()
        };
        let site_name = if card.site_name.trim().is_empty() {
            domain.clone()
        } else {
            card.site_name.trim().to_string()
        };
        let title = if card.title.trim().is_empty() {
            site_name.clone()
        } else {
            card.title.trim().to_string()
        };
        let image_url = card
            .image_url
            .as_deref()
            .and_then(validate_and_normalize_public_url);
        out.push(FeedPreviewCard {
            title,
            excerpt: card.excerpt.trim().to_string(),
            url: norm_url,
            site_name,
            domain,
            image_url,
        });
    }
    out
}

/// Collects the strict allowlist of grounded public HTTP(S) URLs and image URLs from
/// real gathered sources + explicit brief/topic prompt URLs.
pub fn collect_grounded_url_sets(
    ctx: &FeedExternalContext,
    brief: &str,
    topic_instruction: Option<&str>,
) -> (HashSet<String>, HashSet<String>) {
    let mut allowed_urls = HashSet::new();
    let mut allowed_images = HashSet::new();

    for raw in &ctx.allowed_urls {
        if let Some(u) = validate_and_normalize_public_url(raw) {
            allowed_urls.insert(u);
        }
    }
    for snip in ctx.web_snippets.iter().chain(ctx.mcp_snippets.iter()) {
        if let Some(ref raw) = snip.url {
            if let Some(u) = validate_and_normalize_public_url(raw) {
                allowed_urls.insert(u);
            }
        }
        if let Some(ref raw_img) = snip.image_url {
            if let Some(u) = validate_and_normalize_public_url(raw_img) {
                allowed_images.insert(u);
            }
        }
    }
    for text in [Some(brief), topic_instruction].into_iter().flatten() {
        for raw in extract_raw_urls_from_text(text) {
            if let Some(u) = validate_and_normalize_public_url(&raw) {
                allowed_urls.insert(u);
            }
        }
    }
    (allowed_urls, allowed_images)
}

/// Assembles the system and user prompts for editorial feed synthesis.
/// External snippets are wrapped inside random-nonce [`wrap_untrusted_data`] fences,
/// and only the distilled taste summary is injected (NEVER raw chat logs).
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
    let must_generate = matches!(
        trigger,
        FeedTriggerKind::OnDemand | FeedTriggerKind::BriefChanged
    ) || recent_posts.is_empty();

    let skip_rule = if must_generate {
        "- IMPORTANT: The user explicitly requested a fresh feed post right now (or the feed is currently empty). You MUST produce ONE genuinely useful, crisp editorial post with non-empty `title` and `body`. Do NOT return `skip_reason`. If external sources are sparse, write a sharp, practical editorial insight or actionable briefing grounded in the user's Brief, memory, goals, or gathered context (leaving `source_links`/`preview_cards` empty when no grounded URLs exist)."
    } else {
        "- Do NOT repeat topics already covered in `Previously Published Posts`. If nothing fresh or valuable is available for this scheduled check, return `{\"skip_reason\": \"<brief reason>\"}`."
    };

    let lang_rule = match external
        .preferred_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(lang) if lang.to_ascii_lowercase().starts_with("zh") => {
            "- Language: Write in clear, natural Simplified Chinese (unless the user explicitly wrote a custom brief/topic in another language)."
        }
        Some(lang) => {
            if lang.to_ascii_lowercase().starts_with("en") {
                "- Language: Match the language of the user's brief or topic (default to crisp English)."
            } else {
                "- Language: Match the user's preferred language and editorial brief."
            }
        }
        None => {
            "- Language: Match the language of the user's brief or profile (Chinese when Chinese signals dominate, otherwise match brief)."
        }
    };

    let system_prompt = format!(
        "\
You are Fabushi's personal editorial feed writer (\"动态\").
Write ONE crisp, high-signal, scannable personal briefing post tailored to the user's brief, distilled taste profile, memory, active goals, and grounded sources.
Style rules:
- Clear, direct, calm, and quick to skim (2-4 concise sentences). Never clickbait.
{lang_rule}
- STRICT URL GROUNDING: Every URL in `source_links`, `preview_cards`, `image_url`, or `body` MUST appear verbatim in the `Grounded Source URLs` allowlist below. NEVER invent, guess, or alter a URL. If no grounded URL applies, return empty arrays `[]`.
{skip_rule}
- Output ONLY a single raw valid JSON object (no markdown commentary before/after) with fields:
  `title` (string, concise headline),
  `body` (string, 2-4 crisp sentences),
  `icon` (single emoji matching topic, e.g. \"🧭\", \"⚡\", \"📰\", \"💡\"),
  `category` (short 1-2 word topic tag),
  `why_shown` (1 short sentence explaining relevance to user's brief/goals/taste),
  `source_links` ([{{\"label\": \"...\", \"url\": \"<exact grounded url>\"}}]),
  `preview_cards` ([{{\"title\": \"...\", \"excerpt\": \"...\", \"url\": \"<exact grounded url>\", \"site_name\": \"...\", \"image_url\": null}}]),
  `action_kind` (\"discuss\" or \"start_now\"),
  `action_label` (e.g. \"讨论\" or \"立即开始\"),
  `action_prompt` (optional concrete prompt to execute/discuss in main chat),
  `deadline_at_ms` (optional Unix epoch milliseconds if a real upcoming deadline exists, else null)."
    );

    let mut sections = Vec::new();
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

    if !taste.summary_text.trim().is_empty() {
        sections.push(format!("## Distilled Taste Profile\n{}", taste.summary_text));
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
                mem_lines.push(format!("- [{}] {}", hit.scope, truncate_chars(&hit.content, 200)));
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
                format!(
                    "- [{}] {}: {}",
                    p.category,
                    truncate_chars(&p.title, 80),
                    truncate_chars(&p.body, 120)
                )
            })
            .collect();
        sections.push(format!(
            "## Previously Published Posts (DO NOT DUPLICATE)\n{}",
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
                if let Some(norm) = validate_and_normalize_public_url(u) {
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
            .take(24)
            .enumerate()
            .map(|(idx, u)| format!("{}. {u}", idx + 1))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("## Grounded Source URLs (Strict Allowlist)\n{list}"));
    }

    (system_prompt, sections.join("\n\n"))
}

/// Builds a concise single-shot repair prompt when an explicit user generation received
/// malformed JSON or an unwanted `skip_reason`.
pub(crate) fn build_repair_user_prompt(
    original_user_prompt: &str,
    issue: &str,
) -> String {
    format!(
        "{original_user_prompt}\n\n\
## Correction Required\n\
Your previous response could not be used ({issue}). \
Return ONLY one valid JSON object with non-empty `title` and `body` fields (no `skip_reason`, no markdown explanation, and no ungrounded URLs)."
    )
}

/// Converts a parsed [`GeneratedPostDraft`] into a grounded [`FeedPost`], strictly stripping
/// any ungrounded or non-public URLs from `source_links`, `preview_cards`, and `body`.
pub(crate) fn materialize_grounded_post(
    draft: GeneratedPostDraft,
    allowed_urls: &HashSet<String>,
    allowed_images: &HashSet<String>,
    author: Option<&FeedAuthorIdentity>,
    trigger: FeedTriggerKind,
    manual_rank: Option<i64>,
    now_ms: i64,
) -> Result<FeedPost, FeedDriverError> {
    let title = draft.title.trim().to_string();
    let body = strip_ungrounded_urls_from_text(draft.body.trim(), allowed_urls);
    if title.is_empty() || body.is_empty() {
        return Err(FeedDriverError::Failed(
            "Generated editorial post missing non-empty title or body".to_string(),
        ));
    }

    let mut source_links = Vec::new();
    let mut seen_links = HashSet::new();
    for link in draft.source_links {
        let Some(norm_url) = validate_and_normalize_public_url(&link.url) else {
            continue;
        };
        if !allowed_urls.contains(&norm_url) || !seen_links.insert(norm_url.clone()) {
            continue;
        }
        let domain = extract_url_domain(&norm_url);
        let label = if link.label.trim().is_empty() {
            domain.clone()
        } else {
            link.label.trim().to_string()
        };
        source_links.push(FeedSourceLink {
            label,
            url: norm_url,
            domain,
        });
    }

    let mut preview_cards = Vec::new();
    let mut seen_cards = HashSet::new();
    for card in draft.preview_cards {
        let Some(norm_url) = validate_and_normalize_public_url(&card.url) else {
            continue;
        };
        if !allowed_urls.contains(&norm_url) || !seen_cards.insert(norm_url.clone()) {
            continue;
        }
        let domain = extract_url_domain(&norm_url);
        let site_name = if card.site_name.trim().is_empty() {
            domain.clone()
        } else {
            card.site_name.trim().to_string()
        };
        let card_title = if card.title.trim().is_empty() {
            site_name.clone()
        } else {
            card.title.trim().to_string()
        };
        let image_url = card
            .image_url
            .as_deref()
            .and_then(validate_and_normalize_public_url)
            .filter(|u| allowed_images.contains(u));
        preview_cards.push(FeedPreviewCard {
            title: card_title,
            excerpt: strip_ungrounded_urls_from_text(card.excerpt.trim(), allowed_urls),
            url: norm_url,
            site_name,
            domain,
            image_url,
        });
    }

    let action_kind = draft
        .action_kind
        .as_deref()
        .map(FeedActionKind::parse)
        .unwrap_or(FeedActionKind::Discuss);
    let action_label = draft
        .action_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| action_kind.default_label())
        .to_string();
    let action_prompt = draft
        .action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let icon = draft
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("✨")
        .to_string();
    let category = draft
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("insight")
        .to_string();
    let why_shown = draft
        .why_shown
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Matched to your editorial brief and recent focus.")
        .to_string();

    let mut post = FeedPost {
        id: format!("fpost_{}", Uuid::new_v4().simple()),
        title,
        body,
        icon,
        category,
        why_shown,
        source_links,
        preview_cards,
        action_kind,
        action_label,
        action_prompt,
        deadline_at_ms: draft.deadline_at_ms,
        is_read: false,
        is_liked: false,
        is_bookmarked: false,
        is_reposted: false,
        like_count: 0,
        reply_count: 0,
        repost_count: 0,
        manual_rank,
        author_bot_id: None,
        author_agent_id: None,
        author_name: "Fabushi".to_string(),
        author_handle: None,
        author_avatar_shape: None,
        author_avatar_color: None,
        author_avatar_url: None,
        trigger_kind: trigger,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        deleted_at_ms: None,
    };
    if let Some(identity) = author {
        apply_author_identity_to_post(&mut post, identity);
    }
    Ok(post)
}

/// Checks whether `candidate` substantially duplicates any recently published post.
pub fn find_duplicate_reason(
    candidate: &FeedPost,
    recent_posts: &[FeedPost],
    strict_overlap: bool,
    now_ms: i64,
) -> Option<String> {
    let cand_title_norm = normalize_compare_text(&candidate.title);
    let cand_title_tokens: HashSet<String> = extract_topic_tokens(&candidate.title, 16)
        .into_iter()
        .collect();
    let cand_all_tokens: HashSet<String> =
        extract_topic_tokens(&format!("{} {}", candidate.title, candidate.body), 24)
            .into_iter()
            .collect();
    let cand_urls: HashSet<&str> = candidate
        .source_links
        .iter()
        .map(|l| l.url.as_str())
        .collect();

    for existing in recent_posts.iter().take(15) {
        if existing.deleted_at_ms.is_some() {
            continue;
        }
        let ex_title_norm = normalize_compare_text(&existing.title);
        if !cand_title_norm.is_empty() && cand_title_norm == ex_title_norm {
            return Some(format!("duplicate title matches `{}`", existing.title));
        }

        if !strict_overlap {
            continue;
        }

        let ex_title_tokens: HashSet<String> = extract_topic_tokens(&existing.title, 16)
            .into_iter()
            .collect();
        if cand_title_tokens.len() >= 3
            && ex_title_tokens.len() >= 3
            && jaccard(&cand_title_tokens, &ex_title_tokens) >= 0.65
        {
            return Some(format!(
                "title overlaps recent post `{}`",
                existing.title
            ));
        }

        let ex_all_tokens: HashSet<String> =
            extract_topic_tokens(&format!("{} {}", existing.title, existing.body), 24)
                .into_iter()
                .collect();
        if cand_all_tokens.len() >= 5
            && ex_all_tokens.len() >= 5
            && jaccard(&cand_all_tokens, &ex_all_tokens) >= 0.58
        {
            return Some(format!(
                "topic overlaps recent post `{}`",
                existing.title
            ));
        }

        if now_ms.saturating_sub(existing.created_at_ms) <= RECENT_WINDOW_MS
            && cand_urls.len() == 1
            && existing
                .source_links
                .iter()
                .any(|l| cand_urls.contains(l.url.as_str()))
        {
            return Some(format!(
                "source URL already covered by recent post `{}`",
                existing.title
            ));
        }
    }
    None
}

/// Removes any raw `http://` or `https://` URLs from `text` that are not in `allowed_urls`.
pub(crate) fn strip_ungrounded_urls_from_text(
    text: &str,
    allowed_urls: &HashSet<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut idx = 0usize;
    let bytes = text.as_bytes();
    while idx < bytes.len() {
        let rest = &text[idx..];
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end_rel = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
            let raw_url = &rest[..end_rel];
            if let Some(norm) = validate_and_normalize_public_url(raw_url) {
                if allowed_urls.contains(&norm) {
                    out.push_str(raw_url);
                }
            }
            idx += end_rel;
        } else {
            let ch = rest.chars().next().unwrap_or(' ');
            out.push(ch);
            idx += ch.len_utf8();
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_raw_urls_from_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < text.len() {
        let rest = &text[idx..];
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end_rel = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
            out.push(rest[..end_rel].to_string());
            idx += end_rel;
        } else {
            let ch = rest.chars().next().unwrap_or(' ');
            idx += ch.len_utf8();
        }
    }
    out
}

fn normalize_compare_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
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
