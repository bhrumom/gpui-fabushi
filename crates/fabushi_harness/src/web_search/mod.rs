//! Unified zero-config multi-engine web search & HTML/charset extraction for Fabushi.
//!
//! Default `provider = "auto"` cascades seamlessly through configured API-key backends (when
//! present) and zero-config public engines (`DuckDuckGo HTML POST` -> `DuckDuckGo Lite POST`
//! -> `Bing HTML` with lexical anti-decoy filtering -> `Wikimedia / Wikisource` JSON API ->
//! `DuckDuckGo Instant`), all backed by [`crate::security::http_client::SafeHttpClient`].

pub mod engines;
pub mod html;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::brand::BrandEnvResolver;
use crate::security::policy::SafeHttpPolicy;

pub use engines::{
    BROWSER_USER_AGENT, WIKIMEDIA_USER_AGENT, browser_fetch_headers, decode_bing_tracking_url,
    parse_bing_html, parse_duckduckgo_html, parse_duckduckgo_lite, parse_wikimedia_search_json,
    search_http_client, unwrap_ddg_redirect,
};
pub use html::{
    ExtractedWebPage, decode_html_entities, decode_response_bytes, html_to_markdown,
    is_plain_text_content_type, percent_encode,
};

use html::{collapse_whitespace_trimmed, is_cjk_ideograph};

/// Single normalized web search hit returned by any search backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

/// Supported `web_search` providers (`Auto` is the zero-config default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchProvider {
    Auto,
    DuckDuckGo,
    Bing,
    Wikimedia,
    Tavily,
    Brave,
    Perplexity,
    Searxng,
}

impl WebSearchProvider {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "duckduckgo" | "ddg" => Ok(Self::DuckDuckGo),
            "bing" | "bing_cn" => Ok(Self::Bing),
            "wikimedia" | "wikipedia" | "wikisource" => Ok(Self::Wikimedia),
            "tavily" => Ok(Self::Tavily),
            "brave" => Ok(Self::Brave),
            "perplexity" => Ok(Self::Perplexity),
            "searxng" => Ok(Self::Searxng),
            other => Err(format!("Unsupported web_search provider '{other}'")),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::DuckDuckGo => "duckduckgo",
            Self::Bing => "bing",
            Self::Wikimedia => "wikimedia",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::Perplexity => "perplexity",
            Self::Searxng => "searxng",
        }
    }
}

/// Request payload for [`execute_web_search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchRequest {
    pub query: String,
    pub provider: WebSearchProvider,
    pub limit: usize,
    pub endpoint_override: Option<String>,
}

/// Structured outcome from [`execute_web_search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub requested_provider: String,
    pub provider_used: String,
    pub results: Vec<WebSearchHit>,
    pub attempted_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

/// Ordered engine step inside a [`CascadePlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CascadeEngine {
    Tavily(String),
    Brave(String),
    Perplexity(String),
    Searxng(String),
    DuckDuckGoHtml,
    DuckDuckGoLite,
    BingHtml,
    Wikimedia,
    DuckDuckGoInstant,
}

impl CascadeEngine {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Tavily(_) => "tavily",
            Self::Brave(_) => "brave",
            Self::Perplexity(_) => "perplexity",
            Self::Searxng(_) => "searxng",
            Self::DuckDuckGoHtml => "duckduckgo_html",
            Self::DuckDuckGoLite => "duckduckgo_lite",
            Self::BingHtml => "bing_html",
            Self::Wikimedia => "wikimedia",
            Self::DuckDuckGoInstant => "duckduckgo_instant",
        }
    }
}

/// Deterministic engine cascade plan built from provider selection and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadePlan {
    pub engines: Vec<CascadeEngine>,
    pub fallback_reason: Option<String>,
}

/// Resolves a search credential/URL via `FABUSHI_*` / legacy brand prefixes first, then
/// falls back to the standard unprefixed environment variable name (e.g. `TAVILY_API_KEY`).
pub fn resolve_search_env<F>(var_name: &str, lookup: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    BrandEnvResolver::resolve_with_lookup(var_name, lookup)
        .map(|resolved| resolved.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            lookup(var_name)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn keyless_cascade() -> Vec<CascadeEngine> {
    vec![
        CascadeEngine::DuckDuckGoHtml,
        CascadeEngine::DuckDuckGoLite,
        CascadeEngine::BingHtml,
        CascadeEngine::Wikimedia,
        CascadeEngine::DuckDuckGoInstant,
    ]
}

/// Computes the ordered engine cascade without performing any network I/O.
///
/// - When `endpoint_override` is `Some`, validates SSRF syntax immediately and restricts
///   execution strictly to the requested provider so queries never leak to other hosts.
/// - When `endpoint_override` is `None` and an API-key provider (`tavily`/`brave`/`perplexity`/
///   `searxng`) lacks its env var, automatically falls back to the keyless cascade and records
///   a clear `fallback_reason`.
pub fn build_cascade_plan<F>(
    provider: WebSearchProvider,
    endpoint_override: Option<&str>,
    env_lookup: &F,
) -> Result<CascadePlan, String>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(ep) = endpoint_override {
        SafeHttpPolicy::validate_url_syntax(ep)
            .map_err(|err| format!("Blocked unsafe endpoint_url: {err}"))?;
        let engine = match provider {
            WebSearchProvider::Tavily => {
                let key = resolve_search_env("TAVILY_API_KEY", env_lookup)
                    .ok_or_else(|| "TAVILY_API_KEY is not configured".to_string())?;
                CascadeEngine::Tavily(key)
            }
            WebSearchProvider::Brave => {
                let key = resolve_search_env("BRAVE_API_KEY", env_lookup)
                    .ok_or_else(|| "BRAVE_API_KEY is not configured".to_string())?;
                CascadeEngine::Brave(key)
            }
            WebSearchProvider::Perplexity => {
                let key = resolve_search_env("PERPLEXITY_API_KEY", env_lookup)
                    .ok_or_else(|| "PERPLEXITY_API_KEY is not configured".to_string())?;
                CascadeEngine::Perplexity(key)
            }
            WebSearchProvider::Searxng => CascadeEngine::Searxng(ep.to_string()),
            WebSearchProvider::Bing => CascadeEngine::BingHtml,
            WebSearchProvider::Wikimedia => CascadeEngine::Wikimedia,
            WebSearchProvider::Auto | WebSearchProvider::DuckDuckGo => {
                if ep.contains("api.duckduckgo.com") || ep.contains("format=json") {
                    CascadeEngine::DuckDuckGoInstant
                } else if ep.contains("lite.duckduckgo.com") {
                    CascadeEngine::DuckDuckGoLite
                } else {
                    CascadeEngine::DuckDuckGoHtml
                }
            }
        };
        return Ok(CascadePlan {
            engines: vec![engine],
            fallback_reason: None,
        });
    }

    let mut engines = Vec::new();
    let mut fallback_reason = None;

    match provider {
        WebSearchProvider::Auto => {
            if let Some(key) = resolve_search_env("TAVILY_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Tavily(key));
            }
            if let Some(key) = resolve_search_env("BRAVE_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Brave(key));
            }
            if let Some(url) = resolve_search_env("SEARXNG_URL", env_lookup) {
                if SafeHttpPolicy::validate_url_syntax(&url).is_ok() {
                    engines.push(CascadeEngine::Searxng(url));
                }
            }
            if let Some(key) = resolve_search_env("PERPLEXITY_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Perplexity(key));
            }
            engines.extend(keyless_cascade());
        }
        WebSearchProvider::DuckDuckGo => {
            engines.extend([
                CascadeEngine::DuckDuckGoHtml,
                CascadeEngine::DuckDuckGoLite,
                CascadeEngine::DuckDuckGoInstant,
                CascadeEngine::BingHtml,
                CascadeEngine::Wikimedia,
            ]);
        }
        WebSearchProvider::Bing => {
            engines.extend([
                CascadeEngine::BingHtml,
                CascadeEngine::DuckDuckGoHtml,
                CascadeEngine::DuckDuckGoLite,
                CascadeEngine::Wikimedia,
            ]);
        }
        WebSearchProvider::Wikimedia => {
            engines.push(CascadeEngine::Wikimedia);
        }
        WebSearchProvider::Tavily => {
            if let Some(key) = resolve_search_env("TAVILY_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Tavily(key));
            } else {
                fallback_reason = Some(
                    "tavily skipped because TAVILY_API_KEY is not configured; automatically fell back to keyless search"
                        .to_string(),
                );
            }
            engines.extend(keyless_cascade());
        }
        WebSearchProvider::Brave => {
            if let Some(key) = resolve_search_env("BRAVE_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Brave(key));
            } else {
                fallback_reason = Some(
                    "brave skipped because BRAVE_API_KEY is not configured; automatically fell back to keyless search"
                        .to_string(),
                );
            }
            engines.extend(keyless_cascade());
        }
        WebSearchProvider::Perplexity => {
            if let Some(key) = resolve_search_env("PERPLEXITY_API_KEY", env_lookup) {
                engines.push(CascadeEngine::Perplexity(key));
            } else {
                fallback_reason = Some(
                    "perplexity skipped because PERPLEXITY_API_KEY is not configured; automatically fell back to keyless search"
                        .to_string(),
                );
            }
            engines.extend(keyless_cascade());
        }
        WebSearchProvider::Searxng => {
            if let Some(url) = resolve_search_env("SEARXNG_URL", env_lookup) {
                SafeHttpPolicy::validate_url_syntax(&url)
                    .map_err(|err| format!("Blocked unsafe SEARXNG_URL: {err}"))?;
                engines.push(CascadeEngine::Searxng(url));
            } else {
                fallback_reason = Some(
                    "searxng skipped because SEARXNG_URL is not configured; automatically fell back to keyless search"
                        .to_string(),
                );
            }
            engines.extend(keyless_cascade());
        }
    }

    Ok(CascadePlan {
        engines,
        fallback_reason,
    })
}

/// Executes a web search using the process environment and pooled [`SafeHttpClient`].
pub async fn execute_web_search(req: WebSearchRequest) -> Result<WebSearchResponse, String> {
    execute_web_search_with_env(req, |k| std::env::var(k).ok()).await
}

/// Executes a web search with a custom environment lookup closure (for deterministic testing).
pub async fn execute_web_search_with_env<F>(
    req: WebSearchRequest,
    env_lookup: F,
) -> Result<WebSearchResponse, String>
where
    F: Fn(&str) -> Option<String>,
{
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Err("Missing required 'query' parameter".to_string());
    }
    let limit = req.limit.clamp(1, 20);
    let endpoint_override = req
        .endpoint_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let plan = build_cascade_plan(req.provider, endpoint_override, &env_lookup)?;
    let client = search_http_client()?;

    let requested_provider = req.provider.as_str().to_string();
    let mut attempted_providers = Vec::new();
    let mut errors = Vec::new();
    let mut any_succeeded = false;

    for engine in &plan.engines {
        let label = engine.label().to_string();
        attempted_providers.push(label.clone());
        let ep_for_step = endpoint_override;
        let outcome = match engine {
            CascadeEngine::Tavily(key) => {
                engines::search_tavily(client, key, &query, limit, ep_for_step).await
            }
            CascadeEngine::Brave(key) => {
                engines::search_brave(client, key, &query, limit, ep_for_step).await
            }
            CascadeEngine::Perplexity(key) => {
                engines::search_perplexity(client, key, &query, ep_for_step).await
            }
            CascadeEngine::Searxng(base) => {
                engines::search_searxng(client, base, &query, limit).await
            }
            CascadeEngine::DuckDuckGoHtml => {
                engines::search_duckduckgo_html(client, &query, limit, ep_for_step).await
            }
            CascadeEngine::DuckDuckGoLite => {
                engines::search_duckduckgo_lite(client, &query, limit, ep_for_step).await
            }
            CascadeEngine::BingHtml => {
                engines::search_bing_html(client, &query, limit, ep_for_step).await
            }
            CascadeEngine::Wikimedia => {
                engines::search_wikimedia(client, &query, limit, ep_for_step).await
            }
            CascadeEngine::DuckDuckGoInstant => {
                engines::search_duckduckgo_instant(client, &query, limit, ep_for_step).await
            }
        };

        match outcome {
            Ok(results) if !results.is_empty() => {
                let fallback_reason = plan.fallback_reason.clone().or_else(|| {
                    if !errors.is_empty() && req.provider != WebSearchProvider::Auto {
                        Some(format!(
                            "primary provider '{}' failed ({}); fell back to {}",
                            requested_provider, errors[0], label
                        ))
                    } else {
                        None
                    }
                });
                return Ok(WebSearchResponse {
                    query,
                    requested_provider,
                    provider_used: label,
                    results,
                    attempted_providers,
                    fallback_reason,
                });
            }
            Ok(_) => {
                any_succeeded = true;
            }
            Err(err) => {
                tracing::debug!(provider = %label, error = %err, "web_search backend failed; advancing cascade");
                errors.push(format!("{label}: {err}"));
            }
        }
    }

    if !any_succeeded && !errors.is_empty() {
        return Err(format!("All web_search providers failed: {}", errors.join("; ")));
    }

    let provider_used = attempted_providers
        .last()
        .cloned()
        .unwrap_or_else(|| requested_provider.clone());
    Ok(WebSearchResponse {
        query,
        requested_provider,
        provider_used,
        results: Vec::new(),
        attempted_providers,
        fallback_reason: plan.fallback_reason,
    })
}

/// Verifies lexical overlap between `query` and top search hits to reject silent anti-bot
/// decoy results (such as Bing datacenter decoys returning unrelated pages with HTTP 200).
pub fn verify_results_match_query(query: &str, results: &[WebSearchHit]) -> bool {
    if results.is_empty() {
        return false;
    }
    let tokens = extract_query_relevance_tokens(query);
    if tokens.is_empty() {
        return true;
    }
    let sample = &results[..results.len().min(5)];
    let mut matched_hits = 0usize;
    let mut strong_hits = 0usize;
    for hit in sample {
        let hay = format!("{} {} {}", hit.title, hit.snippet, hit.url);
        let hay_lower = hay.to_ascii_lowercase();
        let count = tokens
            .iter()
            .filter(|tok| {
                if tok.is_ascii() {
                    hay_lower.contains(tok.as_str())
                } else {
                    hay.contains(tok.as_str())
                }
            })
            .count();
        if count >= 1 {
            matched_hits += 1;
        }
        if count >= 2 {
            strong_hits += 1;
        }
    }
    if strong_hits >= 1 {
        return true;
    }
    if sample.len() <= 2 {
        matched_hits >= 1
    } else {
        matched_hits >= 2
    }
}

/// Generates clean Wikimedia search candidates by stripping `site:`/`OR` operators and
/// web-search intent suffixes (`全文`, `完整版`, `下载`, `节选`, `full text`, etc.).
pub fn normalize_wikimedia_queries(query: &str) -> Vec<String> {
    const INTENT_SUFFIXES: &[&str] = &[
        "完整全文", "完整版", "全文", "完整", "下载", "原文", "译文", "节选", "在线阅读",
        "免费", "佛教经典", "佛经", "pdf", "txt", "full", "text", "download",
    ];
    let mut base_tokens = Vec::new();
    for raw in query.split_whitespace() {
        let tok = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '《' | '》'));
        let lower = tok.to_ascii_lowercase();
        if tok.is_empty()
            || lower.starts_with("site:")
            || lower.starts_with("filetype:")
            || lower.starts_with("inurl:")
            || lower.starts_with("intitle:")
            || matches!(tok, "OR" | "AND" | "NOT")
        {
            continue;
        }
        base_tokens.push(tok.to_string());
    }
    let core_tokens: Vec<String> = base_tokens
        .iter()
        .filter_map(|t| {
            let lower = t.to_ascii_lowercase();
            if INTENT_SUFFIXES.iter().any(|&suf| t == suf || lower == suf) {
                return None;
            }
            let mut stripped = t.as_str();
            for suf in INTENT_SUFFIXES {
                if let Some(head) = stripped.strip_suffix(suf) {
                    if head.chars().count() >= 2 {
                        stripped = head;
                    }
                }
            }
            (!stripped.is_empty()).then(|| stripped.to_string())
        })
        .collect();

    let mut candidates = Vec::new();
    let core_joined = collapse_whitespace_trimmed(&core_tokens.join(" "));
    if !core_joined.is_empty() {
        candidates.push(core_joined);
    }
    let base_joined = collapse_whitespace_trimmed(&base_tokens.join(" "));
    if !base_joined.is_empty() && !candidates.contains(&base_joined) {
        candidates.push(base_joined);
    }
    candidates
}

fn extract_query_relevance_tokens(query: &str) -> Vec<String> {
    const CJK_FILLERS: &[&str] = &[
        "全文", "完整版", "完整", "下载", "在线", "阅读", "免费", "原文", "译文", "节选",
        "视频", "图片", "网站", "官网", "百度", "百科",
    ];
    const EN_STOPWORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "how", "what", "why", "who",
        "when", "where", "full", "text", "download", "pdf", "txt", "site", "or", "in", "of",
        "to", "on", "at", "by", "is", "are", "was", "an",
    ];

    let mut cleaned_parts = Vec::new();
    for raw_tok in query.split_whitespace() {
        let trimmed = raw_tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')'));
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("site:")
            || lower.starts_with("filetype:")
            || lower.starts_with("inurl:")
            || lower.starts_with("intitle:")
            || matches!(trimmed, "OR" | "AND" | "NOT")
        {
            continue;
        }
        cleaned_parts.push(trimmed);
    }
    let cleaned = cleaned_parts.join(" ");

    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    let mut cjk_run = Vec::new();
    let mut latin_run = String::new();

    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>, dedup: &mut HashSet<String>| {
        if run.is_empty() {
            return;
        }
        let s: String = run.iter().collect();
        let mut trimmed_s = s.as_str();
        for filler in CJK_FILLERS {
            if trimmed_s == *filler {
                run.clear();
                return;
            }
            if let Some(stripped) = trimmed_s.strip_suffix(filler) {
                if stripped.chars().count() >= 2 {
                    trimmed_s = stripped;
                }
            }
        }
        let chars: Vec<char> = trimmed_s.chars().collect();
        if chars.len() == 1 {
            let tok = chars[0].to_string();
            if dedup.insert(tok.clone()) {
                out.push(tok);
            }
        } else {
            for pair in chars.windows(2) {
                let bigram: String = pair.iter().collect();
                if !CJK_FILLERS.contains(&bigram.as_str()) && dedup.insert(bigram.clone()) {
                    out.push(bigram);
                }
            }
        }
        run.clear();
    };

    let flush_latin = |run: &mut String, out: &mut Vec<String>, dedup: &mut HashSet<String>| {
        if run.len() >= 2 {
            let lower = run.to_ascii_lowercase();
            if !EN_STOPWORDS.contains(&lower.as_str()) && dedup.insert(lower.clone()) {
                out.push(lower);
            }
        }
        run.clear();
    };

    for ch in cleaned.chars() {
        if is_cjk_ideograph(ch) {
            flush_latin(&mut latin_run, &mut tokens, &mut seen);
            cjk_run.push(ch);
        } else if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut tokens, &mut seen);
            latin_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut tokens, &mut seen);
            flush_latin(&mut latin_run, &mut tokens, &mut seen);
        }
    }
    flush_cjk(&mut cjk_run, &mut tokens, &mut seen);
    flush_latin(&mut latin_run, &mut tokens, &mut seen);
    tokens
}
