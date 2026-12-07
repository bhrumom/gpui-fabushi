//! Multi-engine web search backends (keyless + API-key) over SSRF-hardened [`SafeHttpClient`]
//! plus zero-regex search-result HTML/JSON parsers and URL unwrappers.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, REFERER,
    USER_AGENT,
};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::security::http_client::SafeHttpClient;
use crate::security::policy::SafeHttpConfig;

use super::html::{
    attr_has_class_token, decode_html_entities, decode_response_bytes, extract_attr,
    extract_first_anchor, extract_first_class_element_text, extract_first_paragraph_text,
    is_cjk_ideograph, percent_decode, percent_encode, percent_encode_path, strip_html_tags,
};
use super::{WebSearchHit, normalize_wikimedia_queries, verify_results_match_query};

const MAX_SEARCH_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const SEARCH_TIMEOUT_SECS: u64 = 8;

/// Standard desktop browser User-Agent for web search & page extraction.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Compliant Wikimedia Robot Policy User-Agent (avoids HTTP 429 on `/w/api.php`).
pub const WIKIMEDIA_USER_AGENT: &str =
    concat!("Fabushi/", env!("CARGO_PKG_VERSION"), " (https://fabushi.app; bot)");

static SEARCH_HTTP_CLIENT: OnceLock<Result<SafeHttpClient, String>> = OnceLock::new();

/// Returns a process-wide pooled [`SafeHttpClient`] tuned with an 8s timeout so unreachable
/// search engines fail fast and cascade cleanly while enforcing connect-time DNS SSRF checks.
pub fn search_http_client() -> Result<&'static SafeHttpClient, String> {
    match SEARCH_HTTP_CLIENT.get_or_init(|| {
        SafeHttpClient::new(SafeHttpConfig {
            max_redirects: 4,
            timeout: Duration::from_secs(SEARCH_TIMEOUT_SECS),
            max_response_bytes: MAX_SEARCH_RESPONSE_BYTES,
            user_agent: BROWSER_USER_AGENT.to_string(),
        })
        .map_err(|e| format!("Failed building search SafeHttpClient: {e}"))
    }) {
        Ok(client) => Ok(client),
        Err(err) => Err(err.clone()),
    }
}

/// Builds realistic browser headers suitable for HTML search and `web_extract` requests.
pub fn browser_fetch_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
    );
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7"),
    );
    headers
}

fn content_type_str(headers: &HeaderMap) -> Option<&str> {
    headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok())
}

async fn post_ddg_form(
    client: &SafeHttpClient,
    label: &str,
    url: &str,
    referer: &'static str,
    form_body: String,
) -> Result<String, String> {
    let mut headers = browser_fetch_headers();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/x-www-form-urlencoded"));
    headers.insert(REFERER, HeaderValue::from_static(referer));
    let resp = client
        .send_with_redirects(
            Method::POST,
            url,
            Some(headers),
            Some(form_body.into_bytes()),
            2,
            MAX_SEARCH_RESPONSE_BYTES,
        )
        .await
        .map_err(|e| format!("{label} request failed: {e}"))?;
    if resp.status == StatusCode::ACCEPTED {
        return Err(format!("{label} returned HTTP 202 (bot challenge)"));
    }
    if resp.status != StatusCode::OK {
        return Err(format!("{label} returned HTTP {}", resp.status));
    }
    Ok(decode_response_bytes(&resp.body, content_type_str(&resp.headers)))
}

async fn send_json_once(
    client: &SafeHttpClient,
    label: &str,
    method: Method,
    url: &str,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
) -> Result<Value, String> {
    let resp = client
        .send_once(method, url, Some(headers), body, MAX_SEARCH_RESPONSE_BYTES)
        .await
        .map_err(|e| format!("{label} request failed: {e}"))?;
    if resp.status.is_redirection() {
        return Err(format!("{label} endpoint attempted unexpected redirect ({})", resp.status));
    }
    if !resp.status.is_success() {
        return Err(format!("{label} returned HTTP {}", resp.status));
    }
    serde_json::from_slice(&resp.body).map_err(|e| format!("{label} JSON parse failed: {e}"))
}

pub(crate) async fn search_duckduckgo_html(
    client: &SafeHttpClient,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let url = endpoint_override.unwrap_or("https://html.duckduckgo.com/html/");
    let html = post_ddg_form(
        client,
        "DuckDuckGo HTML",
        url,
        "https://html.duckduckgo.com/",
        format!("q={}&b=", percent_encode(query)),
    )
    .await?;
    Ok(parse_duckduckgo_html(&html, limit))
}

pub(crate) async fn search_duckduckgo_lite(
    client: &SafeHttpClient,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let url = endpoint_override.unwrap_or("https://lite.duckduckgo.com/lite/");
    let html = post_ddg_form(
        client,
        "DuckDuckGo Lite",
        url,
        "https://lite.duckduckgo.com/",
        format!("q={}", percent_encode(query)),
    )
    .await?;
    Ok(parse_duckduckgo_lite(&html, limit))
}

pub(crate) async fn search_duckduckgo_instant(
    client: &SafeHttpClient,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let base = endpoint_override.unwrap_or("https://api.duckduckgo.com/");
    let sep = if base.contains('?') { '&' } else { '?' };
    let url = format!("{base}{sep}q={}&format=json&no_html=1&skip_disambig=1", percent_encode(query));
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let body = send_json_once(client, "DuckDuckGo Instant", Method::GET, &url, headers, None).await?;
    Ok(parse_duckduckgo_instant_json(&body, query, limit))
}

pub(crate) async fn search_bing_html(
    client: &SafeHttpClient,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let is_cjk = query.chars().any(is_cjk_ideograph);
    let candidates: Vec<String> = if let Some(ep) = endpoint_override {
        let sep = if ep.contains('?') { '&' } else { '?' };
        vec![format!("{ep}{sep}q={}", percent_encode(query))]
    } else if is_cjk {
        let enc = percent_encode(query);
        vec![
            format!("https://www.bing.com/search?q={enc}&setlang=zh-Hans"),
            format!("https://cn.bing.com/search?q={enc}&setlang=zh-Hans"),
        ]
    } else {
        vec![format!("https://www.bing.com/search?q={}&setlang=en-US", percent_encode(query))]
    };

    let mut last_err = "Bing returned no relevant results".to_string();
    for url in candidates {
        let resp = match client
            .send_with_redirects(Method::GET, &url, Some(browser_fetch_headers()), None, 3, MAX_SEARCH_RESPONSE_BYTES)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("Bing request failed: {e}");
                continue;
            }
        };
        if !resp.status.is_success() {
            last_err = format!("Bing returned HTTP {}", resp.status);
            continue;
        }
        let html = decode_response_bytes(&resp.body, content_type_str(&resp.headers));
        let hits = parse_bing_html(&html, limit);
        if hits.is_empty() {
            last_err = "Bing HTML returned 0 parsed results".to_string();
            continue;
        }
        if !verify_results_match_query(query, &hits) {
            last_err = "Bing returned unrelated/decoy results (failed relevance guard)".to_string();
            continue;
        }
        return Ok(hits);
    }
    Err(last_err)
}

pub(crate) async fn search_wikimedia(
    client: &SafeHttpClient,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let normalized_queries = normalize_wikimedia_queries(query);
    if normalized_queries.is_empty() {
        return Ok(Vec::new());
    }
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(WIKIMEDIA_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

    if let Some(ep) = endpoint_override {
        let sep = if ep.contains('?') { '&' } else { '?' };
        for cand in &normalized_queries {
            let url = format!("{ep}{sep}action=query&list=search&srsearch={}&srlimit={limit}&format=json&utf8=1", percent_encode(cand));
            let body = send_json_once(client, "Wikimedia", Method::GET, &url, headers.clone(), None).await?;
            let hits = parse_wikimedia_search_json(&body, "wikimedia", "https://en.wikipedia.org/wiki/");
            if !hits.is_empty() {
                return Ok(hits);
            }
        }
        return Ok(Vec::new());
    }

    let endpoints: &[(&str, &str, &str)] = if query.chars().any(is_cjk_ideograph) {
        &[
            ("https://zh.wikisource.org/w/api.php", "wikisource_zh", "https://zh.wikisource.org/zh-hans/"),
            ("https://zh.wikipedia.org/w/api.php", "wikipedia_zh", "https://zh.wikipedia.org/wiki/"),
        ]
    } else {
        &[
            ("https://en.wikipedia.org/w/api.php", "wikipedia_en", "https://en.wikipedia.org/wiki/"),
            ("https://en.wikisource.org/w/api.php", "wikisource_en", "https://en.wikisource.org/wiki/"),
        ]
    };

    let mut combined = Vec::new();
    let mut seen = HashSet::new();
    let mut any_ok = false;
    let mut last_err = None;

    for &(api_base, source_name, article_prefix) in endpoints {
        if combined.len() >= limit {
            break;
        }
        let per_limit = limit.saturating_sub(combined.len()).clamp(1, 10);
        for cand in &normalized_queries {
            let url = format!("{api_base}?action=query&list=search&srsearch={}&srlimit={per_limit}&format=json&utf8=1", percent_encode(cand));
            match send_json_once(client, source_name, Method::GET, &url, headers.clone(), None).await {
                Ok(body) => {
                    any_ok = true;
                    let hits = parse_wikimedia_search_json(&body, source_name, article_prefix);
                    if !hits.is_empty() {
                        for hit in hits {
                            if combined.len() < limit && seen.insert(hit.url.clone()) {
                                combined.push(hit);
                            }
                        }
                        break;
                    }
                }
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
    }

    if !combined.is_empty() || any_ok {
        Ok(combined)
    } else {
        Err(last_err.unwrap_or_else(|| "Wikimedia API returned no results".to_string()))
    }
}

pub(crate) async fn search_tavily(
    client: &SafeHttpClient,
    api_key: &str,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let url = endpoint_override.unwrap_or("https://api.tavily.com/search");
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let payload = serde_json::to_vec(&json!({
        "api_key": api_key, "query": query, "max_results": limit, "search_depth": "basic"
    }))
    .map_err(|e| format!("Tavily payload encode failed: {e}"))?;
    let body = send_json_once(client, "Tavily", Method::POST, url, headers, Some(payload)).await?;
    Ok(extract_json_hits(body.get("results"), limit, "title", "url", "content", "tavily"))
}

pub(crate) async fn search_brave(
    client: &SafeHttpClient,
    api_key: &str,
    query: &str,
    limit: usize,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let base = endpoint_override.unwrap_or("https://api.search.brave.com/res/v1/web/search");
    let sep = if base.contains('?') { '&' } else { '?' };
    let url = format!("{base}{sep}q={}&count={limit}", percent_encode(query));
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(
        reqwest::header::HeaderName::from_static("x-subscription-token"),
        HeaderValue::from_str(api_key.trim())
            .map_err(|_| "Invalid BRAVE_API_KEY header characters")?,
    );
    let body = send_json_once(client, "Brave Search", Method::GET, &url, headers, None).await?;
    Ok(extract_json_hits(
        body.get("web").and_then(|w| w.get("results")),
        limit,
        "title",
        "url",
        "description",
        "brave",
    ))
}

pub(crate) async fn search_perplexity(
    client: &SafeHttpClient,
    api_key: &str,
    query: &str,
    endpoint_override: Option<&str>,
) -> Result<Vec<WebSearchHit>, String> {
    let url = endpoint_override.unwrap_or("https://api.perplexity.ai/chat/completions");
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
            .map_err(|_| "Invalid PERPLEXITY_API_KEY header characters")?,
    );
    let payload = serde_json::to_vec(&json!({
        "model": "sonar",
        "messages": [{ "role": "user", "content": query }]
    }))
    .map_err(|e| format!("Perplexity payload encode failed: {e}"))?;
    let body = send_json_once(client, "Perplexity", Method::POST, url, headers, Some(payload)).await?;
    let answer = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut results = vec![WebSearchHit {
        title: format!("Perplexity Answer: {query}"),
        url: "https://www.perplexity.ai".into(),
        snippet: answer.into(),
        source: "perplexity".into(),
    }];
    if let Some(citations) = body.get("citations").and_then(|c| c.as_array()) {
        for c in citations {
            if let Some(u) = c.as_str() {
                results.push(WebSearchHit {
                    title: u.to_string(),
                    url: u.to_string(),
                    snippet: String::new(),
                    source: "perplexity_citation".into(),
                });
            }
        }
    }
    Ok(results)
}

pub(crate) async fn search_searxng(
    client: &SafeHttpClient,
    base_url: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<WebSearchHit>, String> {
    let url = format!("{}/search?format=json&q={}", base_url.trim_end_matches('/'), percent_encode(query));
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let body = send_json_once(client, "SearXNG", Method::GET, &url, headers, None).await?;
    Ok(extract_json_hits(body.get("results"), limit, "title", "url", "content", "searxng"))
}

fn extract_json_hits(
    arr_val: Option<&Value>,
    limit: usize,
    title_key: &str,
    url_key: &str,
    snippet_key: &str,
    source: &str,
) -> Vec<WebSearchHit> {
    let Some(arr) = arr_val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .take(limit)
        .map(|item| WebSearchHit {
            title: item.get(title_key).and_then(|v| v.as_str()).unwrap_or("").into(),
            url: item.get(url_key).and_then(|v| v.as_str()).unwrap_or("").into(),
            snippet: item.get(snippet_key).and_then(|v| v.as_str()).unwrap_or("").into(),
            source: source.into(),
        })
        .collect()
}

// ============================================================================
// Pure-Rust Result Parsers & URL Unwrappers
// ============================================================================

/// Parses DuckDuckGo HTML endpoint (`https://html.duckduckgo.com/html/`) results.
pub fn parse_duckduckgo_html(html: &str, limit: usize) -> Vec<WebSearchHit> {
    parse_ddg_class_results(html, limit, "result__a", "result__snippet", "duckduckgo")
}

/// Parses DuckDuckGo Lite endpoint (`https://lite.duckduckgo.com/lite/`) results.
pub fn parse_duckduckgo_lite(html: &str, limit: usize) -> Vec<WebSearchHit> {
    parse_ddg_class_results(html, limit, "result-link", "result-snippet", "duckduckgo_lite")
}

fn parse_ddg_class_results(
    html: &str,
    limit: usize,
    link_class: &str,
    snippet_class: &str,
    source: &str,
) -> Vec<WebSearchHit> {
    let lower = html.to_ascii_lowercase();
    let mut anchors: Vec<(usize, usize, String, String)> = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find("<a") {
        let start = cursor + rel;
        let after_a = start + 2;
        if after_a < lower.len()
            && !matches!(lower.as_bytes()[after_a], b' ' | b'\t' | b'\n' | b'\r')
        {
            cursor = after_a;
            continue;
        }
        let Some(tag_end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_end = start + tag_end_rel;
        let tag_raw = &html[start + 1..tag_end];
        if attr_has_class_token(tag_raw, link_class) {
            if let Some(close_rel) = lower[tag_end + 1..].find("</a>") {
                let close_pos = tag_end + 1 + close_rel;
                if let Some(raw_href) = extract_attr(tag_raw, "href") {
                    let href = unwrap_ddg_redirect(&decode_html_entities(raw_href.trim()));
                    let title = strip_html_tags(&html[tag_end + 1..close_pos]);
                    anchors.push((start, close_pos + 4, href, title));
                }
                cursor = close_pos + 4;
                continue;
            }
        }
        cursor = tag_end + 1;
    }

    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for idx in 0..anchors.len() {
        if results.len() >= limit {
            break;
        }
        let (_, end_pos, ref url, ref title) = anchors[idx];
        if !is_clean_result_url(url) || title.is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let raw_next = anchors
            .get(idx + 1)
            .map(|a| a.0)
            .unwrap_or(html.len())
            .min(end_pos.saturating_add(4096));
        let next_start = crate::atomic_io::floor_char_boundary(html, raw_next).max(end_pos);
        let snippet =
            extract_first_class_element_text(&html[end_pos..next_start], snippet_class)
                .unwrap_or_default();
        results.push(WebSearchHit {
            title: title.clone(),
            url: url.clone(),
            snippet,
            source: source.to_string(),
        });
    }
    results
}

/// Parses Bing HTML search results (`<li class="b_algo">`).
pub fn parse_bing_html(html: &str, limit: usize) -> Vec<WebSearchHit> {
    let lower = html.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut blocks: Vec<usize> = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find("<li") {
        let start = cursor + rel;
        let after_li = start + 3;
        if after_li < lower_bytes.len()
            && !matches!(lower_bytes[after_li], b'>' | b' ' | b'\t' | b'\n' | b'\r')
        {
            cursor = after_li;
            continue;
        }
        let Some(tag_end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_end = start + tag_end_rel;
        if attr_has_class_token(&html[start + 1..tag_end], "b_algo") {
            blocks.push(tag_end + 1);
        }
        cursor = tag_end + 1;
    }

    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for idx in 0..blocks.len() {
        if results.len() >= limit {
            break;
        }
        let start = blocks[idx];
        let raw_end = blocks
            .get(idx + 1)
            .copied()
            .unwrap_or(html.len())
            .min(start.saturating_add(16_384));
        let end = crate::atomic_io::floor_char_boundary(html, raw_end).max(start);
        let slice = &html[start..end];
        let slice_lower = &lower[start..end];

        let Some(h2_start) = slice_lower.find("<h2") else {
            continue;
        };
        let Some(h2_end_rel) = slice_lower[h2_start..].find("</h2>") else {
            continue;
        };
        let Some((raw_href, title)) = extract_first_anchor(&slice[h2_start..h2_start + h2_end_rel])
        else {
            continue;
        };
        let url = decode_bing_tracking_url(&decode_html_entities(raw_href.trim()));
        if !is_clean_result_url(&url) || title.is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let snippet =
            extract_first_paragraph_text(&slice[h2_start + h2_end_rel + 5..]).unwrap_or_default();
        results.push(WebSearchHit {
            title,
            url,
            snippet,
            source: "bing".to_string(),
        });
    }
    results
}

/// Parses MediaWiki `action=query&list=search` JSON payloads into [`WebSearchHit`]s.
pub fn parse_wikimedia_search_json(
    body: &Value,
    source: &str,
    article_prefix: &str,
) -> Vec<WebSearchHit> {
    let Some(arr) = body.get("query").and_then(|q| q.get("search")).and_then(|s| s.as_array())
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let title = item.get("title").and_then(|v| v.as_str())?.trim();
            if title.is_empty() {
                return None;
            }
            let encoded_title = percent_encode_path(&title.replace(' ', "_"), true);
            let raw_snippet = item.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            Some(WebSearchHit {
                title: title.to_string(),
                url: format!("{article_prefix}{encoded_title}"),
                snippet: strip_html_tags(raw_snippet),
                source: source.to_string(),
            })
        })
        .collect()
}

pub(crate) fn parse_duckduckgo_instant_json(
    body: &Value,
    query: &str,
    limit: usize,
) -> Vec<WebSearchHit> {
    let mut results = Vec::new();
    let abstract_text = body.get("AbstractText").and_then(|v| v.as_str()).unwrap_or("");
    let abstract_url = body.get("AbstractURL").and_then(|v| v.as_str()).unwrap_or("");
    let heading = body.get("Heading").and_then(|v| v.as_str()).unwrap_or(query);
    if !abstract_text.is_empty() {
        results.push(WebSearchHit {
            title: heading.into(),
            url: abstract_url.into(),
            snippet: abstract_text.into(),
            source: "duckduckgo_instant".into(),
        });
    }
    if let Some(topics) = body.get("RelatedTopics").and_then(|v| v.as_array()) {
        collect_ddg_topics(topics, limit, &mut results);
    }
    results
}

fn collect_ddg_topics(topics: &[Value], limit: usize, out: &mut Vec<WebSearchHit>) {
    for topic in topics {
        if out.len() >= limit {
            break;
        }
        if let (Some(text), Some(first_url)) = (
            topic.get("Text").and_then(|v| v.as_str()),
            topic.get("FirstURL").and_then(|v| v.as_str()),
        ) {
            out.push(WebSearchHit {
                title: text.split(" - ").next().unwrap_or(text).into(),
                url: first_url.into(),
                snippet: text.into(),
                source: "duckduckgo_instant".into(),
            });
        } else if let Some(sub) = topic.get("Topics").and_then(|v| v.as_array()) {
            collect_ddg_topics(sub, limit, out);
        }
    }
}

/// Unwraps DuckDuckGo `/l/?uddg=...` redirect URLs into their direct destination URL.
pub fn unwrap_ddg_redirect(href: &str) -> String {
    let trimmed = href.trim();
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    };
    if let Some(q_idx) = normalized.find('?') {
        let host_part = &normalized[..q_idx].to_ascii_lowercase();
        if host_part.contains("duckduckgo.com/l") || host_part.ends_with("/l/") {
            if let Some(uddg) = extract_query_param(&normalized[q_idx + 1..], "uddg") {
                let decoded = percent_decode(uddg);
                if decoded.starts_with("http://") || decoded.starts_with("https://") {
                    return decoded;
                }
            }
        }
    }
    normalized
}

/// Decodes Bing click-tracker URLs (`https://www.bing.com/ck/a?...&u=a1<base64url>`).
pub fn decode_bing_tracking_url(href: &str) -> String {
    let trimmed = href.trim();
    if let Some(q_idx) = trimmed.find('?') {
        let host_part = &trimmed[..q_idx].to_ascii_lowercase();
        if host_part.contains("bing.com/ck/a") {
            if let Some(u_raw) = extract_query_param(&trimmed[q_idx + 1..], "u") {
                let u_dec = percent_decode(u_raw);
                if let Some(b64_part) = u_dec.strip_prefix("a1") {
                    let b64_clean = b64_part.trim_end_matches('=');
                    if let Ok(decoded_bytes) =
                        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64_clean)
                    {
                        if let Ok(target) = String::from_utf8(decoded_bytes) {
                            if target.starts_with("http://") || target.starts_with("https://") {
                                return target;
                            }
                        }
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

fn is_clean_result_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !lower.contains("duckduckgo.com/y.js")
        && !lower.contains("duckduckgo.com/ac/")
}

fn extract_query_param<'a>(query_part: &'a str, key: &str) -> Option<&'a str> {
    for pair in query_part.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}
