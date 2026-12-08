//! Feed generation driver trait, strict URL & deep-link grounding, paragraph-preserving body
//! sanitization, post materialization, and topic/dedup-key deduplication.

use std::collections::HashSet;

use async_trait::async_trait;
use url::Url;
use uuid::Uuid;

use crate::feed::author::apply_author_identity_to_post;
use crate::feed::cards::{
    FeedAttachmentCard, FeedIconKind, FeedSeverity, FeedSignalKind,
    validate_and_normalize_feed_link,
};
use crate::feed::parser::GeneratedPostDraft;
pub use crate::feed::prompt::build_generation_prompts;
use crate::feed::quality::normalize_and_enrich_post;
use crate::feed::taste::extract_topic_tokens;
use crate::feed::types::{
    FeedActionKind, FeedAuthorIdentity, FeedContextGatherRequest, FeedDriverError,
    FeedExternalContext, FeedPost, FeedPreviewCard, FeedSourceLink, FeedTriggerKind,
    RECENT_WINDOW_MS,
};
use crate::security::policy::SafeHttpPolicy;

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

    /// Returns `false` when the driver already knows no real AI provider is configured, so the
    /// pipeline fails closed with `FeedDriverError::Unavailable` rather than returning a skip.
    fn is_provider_ready(&self) -> bool {
        true
    }

    /// Hints that this driver currently has no local provider available and should go directly
    /// to [`Self::fallback_generate_post`] (e.g. authenticated server-side generation).
    fn prefers_fallback_generation(&self) -> bool {
        false
    }

    /// Optional fail-closed fallback generation path (e.g. authenticated server endpoint) invoked
    /// when local synthesis is unavailable. Returned posts are still sanitized and persisted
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
    let trimmed = raw
        .trim()
        .trim_end_matches(['.', ',', ';', ')', ']', '>', '。', '，', '；', '）']);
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

/// Extracts display domain (`host_str`) from a validated URL (or `"fabushi"` for `fabushi://`).
pub fn extract_url_domain(url_str: &str) -> String {
    if url_str.trim().starts_with("fabushi://") {
        return "fabushi".to_string();
    }
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Filters user/agent manually supplied source links through public-HTTP(S) & allowlisted
/// `fabushi://` validation.
pub fn sanitize_manual_links(links: Vec<FeedSourceLink>) -> Vec<FeedSourceLink> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for link in links {
        let Some(norm_url) = validate_and_normalize_feed_link(&link.url) else {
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

/// Collects the strict allowlist of grounded public HTTP(S) URLs, allowlisted `fabushi://`
/// signal links, and verified image URLs from real gathered sources + brief/topic text.
pub fn collect_grounded_url_sets(
    ctx: &FeedExternalContext,
    brief: &str,
    topic_instruction: Option<&str>,
) -> (HashSet<String>, HashSet<String>) {
    let mut allowed_urls = HashSet::new();
    let mut allowed_images = HashSet::new();

    for raw in &ctx.allowed_urls {
        if let Some(u) = validate_and_normalize_feed_link(raw) {
            allowed_urls.insert(u);
        }
    }
    for sig in &ctx.signals {
        if let Some(ref raw) = sig.url {
            if let Some(u) = validate_and_normalize_feed_link(raw) {
                allowed_urls.insert(u);
            }
        }
        for card in &sig.attachment_cards {
            let card_url = match card {
                FeedAttachmentCard::Deadline { action_url, .. }
                | FeedAttachmentCard::Status { action_url, .. }
                | FeedAttachmentCard::Checklist { action_url, .. } => action_url.as_deref(),
            };
            if let Some(u) = card_url.and_then(validate_and_normalize_feed_link) {
                allowed_urls.insert(u);
            }
        }
    }
    for snip in ctx.web_snippets.iter().chain(ctx.mcp_snippets.iter()) {
        if let Some(ref raw) = snip.url {
            if let Some(u) = validate_and_normalize_feed_link(raw) {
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
            if let Some(u) = validate_and_normalize_feed_link(&raw) {
                allowed_urls.insert(u);
            }
        }
    }
    (allowed_urls, allowed_images)
}

/// Converts a parsed [`GeneratedPostDraft`] into a grounded, normalized [`FeedPost`], enforcing
/// strict URL allowlisting, paragraph preservation, canonical CTA labels, and structured cards.
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_grounded_post(
    draft: GeneratedPostDraft,
    allowed_urls: &HashSet<String>,
    allowed_images: &HashSet<String>,
    author: Option<&FeedAuthorIdentity>,
    trigger: FeedTriggerKind,
    manual_rank: Option<i64>,
    prefers_zh: bool,
    now_ms: i64,
) -> Result<FeedPost, FeedDriverError> {
    let title = draft.title.trim().to_string();
    let body = strip_ungrounded_urls_from_text(draft.body.trim(), allowed_urls);
    if title.is_empty() || body.is_empty() {
        return Err(FeedDriverError::Failed(
            "Generated proactive feed post missing non-empty title or body".to_string(),
        ));
    }

    let mut source_links = Vec::new();
    let mut seen_links = HashSet::new();
    for link in draft.source_links {
        let Some(norm_url) = validate_and_normalize_feed_link(&link.url) else {
            continue;
        };
        if (!norm_url.starts_with("fabushi://") && !allowed_urls.contains(&norm_url))
            || !seen_links.insert(norm_url.clone())
        {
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
    let action_prompt = draft
        .action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let signal_kind = draft
        .signal_kind
        .as_deref()
        .map(FeedSignalKind::from_str_lossy)
        .unwrap_or_else(|| {
            if draft.deadline_at_ms.is_some() {
                FeedSignalKind::Deadline
            } else {
                FeedSignalKind::DigestBriefing
            }
        });
    let severity = draft
        .severity
        .as_deref()
        .map(FeedSeverity::from_str_lossy)
        .unwrap_or_default();
    let raw_icon = draft
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let icon_kind = draft
        .icon_kind
        .as_deref()
        .map(FeedIconKind::from_str_lossy)
        .filter(|k| *k != FeedIconKind::SparkleInsight)
        .unwrap_or_else(|| FeedIconKind::infer_from_legacy_icon_and_kind(&raw_icon, signal_kind));
    let icon = if raw_icon.is_empty() {
        icon_kind.default_emoji().to_string()
    } else {
        raw_icon
    };
    let category = draft
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| signal_kind.as_str())
        .to_string();
    let why_shown = draft
        .why_shown
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if prefers_zh {
            "根据你的动态偏好与实时工作区信号生成。"
        } else {
            "Matched to your feed brief and live workspace signals."
        })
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
        action_label: String::new(),
        action_prompt,
        deadline_at_ms: draft.deadline_at_ms.filter(|&ms| ms > 0),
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
        signal_kind,
        severity,
        icon_kind,
        attachment_cards: draft.attachment_cards,
        source_origin: clean_opt(draft.source_origin),
        dedup_key: clean_opt(draft.dedup_key),
        dismissed: false,
        target_chat_hint: clean_opt(draft.target_chat_hint),
        ..Default::default()
    };
    if let Some(identity) = author {
        apply_author_identity_to_post(&mut post, identity);
    }
    normalize_and_enrich_post(&mut post, prefers_zh, Some(allowed_urls), now_ms);
    Ok(post)
}

/// Checks whether `candidate` duplicates any recently published or user-dismissed post.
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
    let cand_dedup = candidate
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    for existing in recent_posts.iter().take(20) {
        if existing.deleted_at_ms.is_some() {
            continue;
        }
        if let (Some(ck), Some(ek)) = (
            cand_dedup,
            existing
                .dedup_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            if ck == ek {
                return Some(format!("dedup_key `{ck}` already exists or was dismissed"));
            }
        }
        let ex_title_norm = normalize_compare_text(&existing.title);
        if !cand_title_norm.is_empty() && cand_title_norm == ex_title_norm {
            return Some(format!("duplicate title matches `{}`", existing.title));
        }

        if !strict_overlap && !existing.dismissed {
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

/// Removes ungrounded `http://`/`https://` and non-allowlisted `fabushi://` URLs from `text`
/// while faithfully preserving intentional line breaks and paragraph breaks (`\n`, `\n\n`).
pub fn strip_ungrounded_urls_from_text(text: &str, allowed_urls: &HashSet<String>) -> String {
    let normalized_nl = text.replace("\r\n", "\n");
    let mut cleaned_lines = Vec::new();
    let mut consecutive_blank = 0usize;

    for raw_line in normalized_nl.split('\n') {
        let stripped_line = strip_urls_in_single_line(raw_line, allowed_urls);
        if stripped_line.is_empty() {
            consecutive_blank += 1;
            if !cleaned_lines.is_empty() && consecutive_blank == 1 {
                cleaned_lines.push(String::new());
            }
        } else {
            consecutive_blank = 0;
            cleaned_lines.push(stripped_line);
        }
    }

    while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
        cleaned_lines.pop();
    }
    cleaned_lines.join("\n")
}

fn strip_urls_in_single_line(line: &str, allowed_urls: &HashSet<String>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut idx = 0usize;
    let bytes = line.as_bytes();
    while idx < bytes.len() {
        let rest = &line[idx..];
        if rest.starts_with("http://")
            || rest.starts_with("https://")
            || rest.starts_with("fabushi://")
        {
            let end_rel = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '）' | '】')
                })
                .unwrap_or(rest.len());
            let raw_url = &rest[..end_rel];
            if let Some(norm) = validate_and_normalize_feed_link(raw_url) {
                if norm.starts_with("fabushi://") || allowed_urls.contains(&norm) {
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
        if rest.starts_with("http://")
            || rest.starts_with("https://")
            || rest.starts_with("fabushi://")
        {
            let end_rel = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '）' | '】')
                })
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

fn clean_opt(val: Option<String>) -> Option<String> {
    val.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}
