//! Zero-dependency URL normalization, same-origin enforcement, Atom/RSS XML parsing,
//! and HTML `<head>` auto-discovery helpers for [`crate::federation`].

use chrono::DateTime;
use url::Url;

use crate::security::policy::SafeHttpPolicy;

use super::types::{
    FederatedActionButton, FederatedBotIdentity, FederatedFeedItem, FederatedItemKind,
    FederatedMediaMeta, FederationError,
};

/// Normalizes user-supplied domain or URL input (e.g. `sarvakosa.com` or
/// `https://sarvakosa.com/.well-known/fabushi.json`) into a validated public HTTPS/HTTP [`Url`].
pub fn normalize_site_input_url(raw: &str) -> Result<Url, FederationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FederationError::InvalidUrl {
            url: String::new(),
            reason: "site URL cannot be empty".to_string(),
        });
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = SafeHttpPolicy::validate_url_syntax(&with_scheme).map_err(|e| {
        FederationError::UnsafeUrl {
            url: with_scheme.clone(),
            reason: e.to_string(),
        }
    })?;
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err(FederationError::InvalidUrl {
            url: with_scheme,
            reason: "URL is missing a host name".to_string(),
        });
    }
    Ok(parsed)
}

/// Extracts canonical origin string (`scheme://host[:port]`) and lowercase domain slug.
pub fn extract_origin_and_domain(url: &Url) -> Result<(String, String), FederationError> {
    let host = url
        .host_str()
        .ok_or_else(|| FederationError::InvalidUrl {
            url: url.to_string(),
            reason: "missing host".to_string(),
        })?
        .trim()
        .to_ascii_lowercase();
    let origin = match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };
    Ok((origin, host))
}

/// Derives a deterministic, identifier-safe `bot_id` (`site_bot_<domain_slug>`).
pub fn deterministic_site_bot_id(domain: &str) -> String {
    let mut slug = String::with_capacity(domain.len() + 10);
    slug.push_str("site_bot_");
    let mut prev_us = true;
    for ch in domain.trim().chars() {
        if slug.len() >= 96 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us {
            slug.push('_');
            prev_us = true;
        }
    }
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug == "site_bot" {
        "site_bot_external".to_string()
    } else {
        slug
    }
}

/// Sanitizes an arbitrary string into a valid skill slug (`[a-z0-9][a-z0-9_-]{0,63}`).
pub fn sanitize_federated_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(63));
    let mut prev_dash = true;
    for ch in raw.trim().chars() {
        if out.len() >= 63 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == '.' || ch == '/' || ch == ' ')
            && !prev_dash
            && !out.is_empty()
        {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') || out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || !out.as_bytes()[0].is_ascii_alphanumeric() {
        fallback.to_string()
    } else {
        out
    }
}

/// Resolves a potentially relative URL against `base_origin` and validates it is a public HTTP(S) URL.
pub fn resolve_public_url(base: &Url, candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let joined = base.join(trimmed).ok()?;
    let validated = SafeHttpPolicy::validate_url_syntax(joined.as_str()).ok()?;
    Some(validated.to_string())
}

/// Validates that `target_url` is a public HTTP(S) URL sharing the exact same origin as `site_origin`.
pub fn ensure_same_origin_public_url(
    site_origin: &str,
    target_url: &str,
) -> Result<Url, FederationError> {
    let origin_url = SafeHttpPolicy::validate_url_syntax(site_origin).map_err(|e| {
        FederationError::UnsafeUrl {
            url: site_origin.to_string(),
            reason: e.to_string(),
        }
    })?;
    let target = SafeHttpPolicy::validate_url_syntax(target_url).map_err(|e| {
        FederationError::UnsafeUrl {
            url: target_url.to_string(),
            reason: e.to_string(),
        }
    })?;
    let same_scheme = origin_url.scheme().eq_ignore_ascii_case(target.scheme());
    let same_host = origin_url
        .host_str()
        .zip(target.host_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    let same_port = origin_url.port_or_known_default() == target.port_or_known_default();
    if !(same_scheme && same_host && same_port) {
        return Err(FederationError::OriginMismatch {
            origin: site_origin.to_string(),
            target: target_url.to_string(),
        });
    }
    Ok(target)
}

/// Parses RFC 3339 or RFC 2822 timestamps into epoch milliseconds, returning `fallback_ms` on error.
pub fn parse_timestamp_ms(raw: Option<&str>, fallback_ms: i64) -> i64 {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback_ms;
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return dt.timestamp_millis();
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(text) {
        return dt.timestamp_millis();
    }
    fallback_ms
}

/// Basic metadata discovered from an HTML landing page `<head>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlDiscoveryMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub icon_url: Option<String>,
    pub og_image_url: Option<String>,
    /// `(feed_url, format)` pairs discovered via `<link rel="alternate" ...>`.
    pub alternate_feeds: Vec<(String, String)>,
}

/// Extracts title, description, OG image, icon, and `<link rel="alternate">` feeds from HTML.
pub fn parse_html_discovery_meta(base: &Url, html: &str) -> HtmlDiscoveryMeta {
    let mut meta = HtmlDiscoveryMeta::default();
    let head = extract_between_ci(html, "<head", "</head>").unwrap_or(html);
    if let Some(title_raw) = extract_tag_inner_text_ci(head, "title") {
        let cleaned = decode_xml_entities(&title_raw).trim().to_string();
        if !cleaned.is_empty() {
            meta.title = Some(cleaned);
        }
    }
    for tag in iter_start_tags_ci(head, "meta") {
        let name = extract_attr_ci(&tag, "name")
            .or_else(|| extract_attr_ci(&tag, "property"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let content = extract_attr_ci(&tag, "content")
            .map(|s| decode_xml_entities(&s).trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(val) = content else { continue };
        match name.as_str() {
            "description" | "og:description" if meta.description.is_none() => {
                meta.description = Some(val);
            }
            "og:title" if meta.title.is_none() => {
                meta.title = Some(val);
            }
            "og:image" | "twitter:image" if meta.og_image_url.is_none() => {
                meta.og_image_url = resolve_public_url(base, &val);
            }
            _ => {}
        }
    }
    for tag in iter_start_tags_ci(head, "link") {
        let rel = extract_attr_ci(&tag, "rel")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(href) = extract_attr_ci(&tag, "href").and_then(|h| resolve_public_url(base, &h))
        else {
            continue;
        };
        if rel.contains("icon") && meta.icon_url.is_none() {
            meta.icon_url = Some(href.clone());
        }
        if rel.split_whitespace().any(|r| r == "alternate") {
            let mime = extract_attr_ci(&tag, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let fmt = if mime.contains("feed+json") || mime.contains("json") {
                Some("json_feed")
            } else if mime.contains("atom") {
                Some("atom")
            } else if mime.contains("rss") {
                Some("rss")
            } else {
                None
            };
            if let Some(format) = fmt
                && !meta.alternate_feeds.iter().any(|(u, _)| u == &href)
            {
                meta.alternate_feeds.push((href, format.to_string()));
            }
        }
    }
    meta
}

/// Parses an Atom 1.0 or RSS 2.0 XML document into normalized [`FederatedFeedItem`] entries.
pub fn parse_atom_or_rss_xml(
    base: &Url,
    channel_id: &str,
    default_kind: FederatedItemKind,
    bot: &FederatedBotIdentity,
    xml: &str,
    now_ms: i64,
) -> Vec<FederatedFeedItem> {
    let is_atom = xml.contains("<entry") && !xml.contains("<item>");
    let block_tag = if is_atom { "entry" } else { "item" };
    let mut items = Vec::new();
    for (idx, block) in iter_element_blocks_ci(xml, block_tag).into_iter().enumerate() {
        let title = extract_tag_inner_text_ci(&block, "title")
            .map(|s| strip_cdata_and_unescape(&s))
            .filter(|s| !s.is_empty());
        let Some(title) = title else { continue };

        let mut canonical_url: Option<String> = None;
        let mut markdown_url: Option<String> = None;
        let mut audio_url: Option<String> = None;
        let mut cover_url: Option<String> = None;

        if is_atom {
            for link_tag in iter_start_tags_ci(&block, "link") {
                let Some(href) =
                    extract_attr_ci(&link_tag, "href").and_then(|h| resolve_public_url(base, &h))
                else {
                    continue;
                };
                let mime = extract_attr_ci(&link_tag, "type")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let rel = extract_attr_ci(&link_tag, "rel")
                    .unwrap_or_else(|| "alternate".to_string())
                    .to_ascii_lowercase();
                if mime.contains("markdown") || href.ends_with(".md") {
                    markdown_url = Some(href);
                } else if mime.starts_with("audio/") {
                    audio_url = Some(href);
                } else if mime.starts_with("image/") {
                    cover_url = Some(href);
                } else if rel == "alternate" && canonical_url.is_none() {
                    canonical_url = Some(href);
                }
            }
        } else {
            canonical_url = extract_tag_inner_text_ci(&block, "link")
                .map(|s| strip_cdata_and_unescape(&s))
                .and_then(|u| resolve_public_url(base, &u));
            for enc in iter_start_tags_ci(&block, "enclosure") {
                if let Some(u) =
                    extract_attr_ci(&enc, "url").and_then(|h| resolve_public_url(base, &h))
                {
                    let mime = extract_attr_ci(&enc, "type")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if mime.starts_with("audio/") && audio_url.is_none() {
                        audio_url = Some(u);
                    } else if mime.starts_with("image/") && cover_url.is_none() {
                        cover_url = Some(u);
                    }
                }
            }
        }

        let Some(canonical_url) = canonical_url else {
            continue;
        };
        let raw_id = extract_tag_inner_text_ci(&block, if is_atom { "id" } else { "guid" })
            .map(|s| strip_cdata_and_unescape(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{channel_id}-{idx}"));
        let local_slug = sanitize_federated_slug(&raw_id, &format!("item-{idx}"));

        let summary = extract_tag_inner_text_ci(&block, "summary")
            .or_else(|| extract_tag_inner_text_ci(&block, "description"))
            .or_else(|| extract_tag_inner_text_ci(&block, "content"))
            .map(|s| strip_html_tags(&strip_cdata_and_unescape(&s)))
            .unwrap_or_default();

        let published_raw = extract_tag_inner_text_ci(&block, "published")
            .or_else(|| extract_tag_inner_text_ci(&block, "updated"))
            .or_else(|| extract_tag_inner_text_ci(&block, "pubDate"));
        let published_at_ms = parse_timestamp_ms(published_raw.as_deref(), now_ms);

        let mut tags: Vec<String> = Vec::new();
        for cat_tag in iter_start_tags_ci(&block, "category") {
            if let Some(term) = extract_attr_ci(&cat_tag, "term")
                .map(|s| decode_xml_entities(&s).trim().to_string())
                .filter(|s| !s.is_empty())
                && !tags.contains(&term)
            {
                tags.push(term);
            }
        }
        if tags.is_empty() {
            for cat_text in iter_element_blocks_ci(&block, "category") {
                let val = strip_html_tags(&strip_cdata_and_unescape(&cat_text));
                if !val.is_empty() && !tags.contains(&val) {
                    tags.push(val);
                }
            }
        }

        let mut actions = vec![FederatedActionButton {
            kind: "open_url".to_string(),
            label: "阅读原典 / 打开详情".to_string(),
            href: canonical_url.clone(),
        }];
        if let Some(ref md) = markdown_url {
            actions.push(FederatedActionButton {
                kind: "open_markdown".to_string(),
                label: "Markdown 原文".to_string(),
                href: md.clone(),
            });
        }

        items.push(FederatedFeedItem {
            id: format!("fed:{}:{}", bot.domain, local_slug),
            source_domain: bot.domain.clone(),
            bot_id: bot.bot_id.clone(),
            bot_handle: bot.handle.clone(),
            bot_name: bot.display_name.clone(),
            bot_avatar_url: bot.avatar_url.clone(),
            channel_id: channel_id.to_string(),
            kind: if audio_url.is_some() {
                FederatedItemKind::Media
            } else {
                default_kind
            },
            title,
            summary: truncate_chars(&summary, 360),
            canonical_url: canonical_url.clone(),
            tags,
            published_at_ms,
            media: FederatedMediaMeta {
                cover_url: cover_url.or_else(|| bot.avatar_url.clone()),
                gallery_urls: Vec::new(),
                audio_url,
                video_url: None,
                stage_url: Some(canonical_url),
                markdown_url,
                controls_hint: Some("滚动阅读原典 · 点击右上角进入原站".to_string()),
            },
            commerce: None,
            app: None,
            actions,
            ttl_sec: 3600,
        });
    }
    items
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn strip_cdata_and_unescape(input: &str) -> String {
    let trimmed = input.trim();
    let unwrapped = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(trimmed);
    decode_xml_entities(unwrapped).trim().to_string()
}

pub fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn extract_between_ci<'a>(haystack: &'a str, start_pat: &str, end_pat: &str) -> Option<&'a str> {
    let lower = haystack.to_ascii_lowercase();
    let start = lower.find(&start_pat.to_ascii_lowercase())?;
    let end_rel = lower[start..].find(&end_pat.to_ascii_lowercase())?;
    Some(&haystack[start..start + end_rel + end_pat.len()])
}

fn iter_start_tags_ci(doc: &str, tag_name: &str) -> Vec<String> {
    let lower = doc.to_ascii_lowercase();
    let needle = format!("<{}", tag_name.to_ascii_lowercase());
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&needle) {
        let start = pos + rel;
        let after = start + needle.len();
        let valid_boundary = doc
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if valid_boundary {
            if let Some(gt_rel) = doc[start..].find('>') {
                out.push(doc[start..start + gt_rel + 1].to_string());
                pos = start + gt_rel + 1;
                continue;
            }
        }
        pos = after;
    }
    out
}

fn iter_element_blocks_ci(doc: &str, tag_name: &str) -> Vec<String> {
    let lower = doc.to_ascii_lowercase();
    let open = format!("<{}", tag_name.to_ascii_lowercase());
    let close = format!("</{}>", tag_name.to_ascii_lowercase());
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&open) {
        let start = pos + rel;
        let after = start + open.len();
        let boundary = doc
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
        if !boundary {
            pos = after;
            continue;
        }
        let Some(open_end_rel) = doc[start..].find('>') else {
            break;
        };
        let body_start = start + open_end_rel + 1;
        let Some(close_rel) = lower[body_start..].find(&close) else {
            break;
        };
        out.push(doc[body_start..body_start + close_rel].to_string());
        pos = body_start + close_rel + close.len();
    }
    out
}

fn extract_tag_inner_text_ci(doc: &str, tag_name: &str) -> Option<String> {
    iter_element_blocks_ci(doc, tag_name).into_iter().next()
}

fn extract_attr_ci(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let mut search_pos = 0;
    while let Some(rel) = lower[search_pos..].find(&needle) {
        let idx = search_pos + rel;
        let preceded_ok = idx == 0
            || tag
                .as_bytes()
                .get(idx.saturating_sub(1))
                .is_some_and(|b| b.is_ascii_whitespace());
        if !preceded_ok {
            search_pos = idx + needle.len();
            continue;
        }
        let val_start = idx + needle.len();
        let rest = tag[val_start..].trim_start();
        let quote = rest.chars().next()?;
        if quote == '"' || quote == '\'' {
            let inner = &rest[1..];
            let end = inner.find(quote)?;
            return Some(inner[..end].to_string());
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}
