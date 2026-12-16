use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use std::time::Instant;

use bot_browser::backend::{
    BrowserSessionBackend, CdpBrowserBackend, KeyEventKind, KeyInputEvent, PointerButton,
    PointerEventKind, PointerInputEvent, origin_deny_code_str,
};
use bot_browser::cdp::{CdpBridge, LoginFormSelectors, WsCdpTransport};
use bot_browser::observer::{
    PostActionProbe, PreActionBaseline, adaptive_post_action_probe, capture_pre_action_baseline,
};
use bot_browser::orchestrator::{
    BotBrowserOrchestrator, ClickAssistResult, VaultFillResult, VaultListResult,
    VaultRequestCardResult,
};
use bot_browser::page_ledger::PageOrigin;
use bot_browser::script_app::{BrowserControlMode, ScriptAppMetadata};
use bot_browser::types::{
    BotBrowserError, BrowserBackendKind, BrowserSnapshot, BrowserTransientEvent, NormalizedOrigin,
    PageProtectionSignals, ReusePolicy, SemanticLocator, TakeoverReason,
};
use browser_policy::{
    OriginDecision, download_url_allowed, evaluate_download_origin_policy, evaluate_origin_policy,
    is_dangerous_download, is_local_or_loopback_host, is_public_http_url, is_public_ip,
    sanitize_download_name, validate_single_segment_filename, verify_within_root,
};
use gpui_telegram_media::{ThumbnailGenerator, encode_wav_i16, waveform_from_pcm_i16};
#[cfg(test)]
use sha2::{Digest, Sha256};

use super::HermesEvent;
use super::browser_session::{
    AiTurnGuard, BrowserAutomationSession, OriginApprovalDecision, SessionBackendSource,
    StepGateInfo, looks_like_secret_value, redact_snapshot_for_observation, redact_url_for_trace,
};
use super::browser_subagent::{
    BrowserSubagentCallContext, BrowserSubagentRequest, BrowserSubagentStatus,
};
use super::security::scan_content_for_injection;
use super::toolsets::{
    HermesInlineButton, HermesToolArtifact, HermesToolContext, HermesToolResult, HermesUiAction,
};
use super::trajectory::SecretRedactor;

pub async fn execute_web_media_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match name {
        "web_search" => tool_web_search(args, ctx).await,
        "web_extract" => tool_web_extract(args, ctx).await,
        "browser_navigate" => tool_browser_navigate(args, ctx).await,
        "browser_back" => {
            let mut next = if args.is_object() { args } else { json!({}) };
            if let Some(obj) = next.as_object_mut() {
                obj.insert("action".to_string(), json!("back"));
            }
            let mut res = tool_browser_navigate(next, ctx).await;
            res.tool_name = "browser_back".to_string();
            res
        }
        "browser_reload" => {
            let mut next = if args.is_object() { args } else { json!({}) };
            if let Some(obj) = next.as_object_mut() {
                obj.insert("action".to_string(), json!("reload"));
            }
            let mut res = tool_browser_navigate(next, ctx).await;
            res.tool_name = "browser_reload".to_string();
            res
        }
        "browser_snapshot" => tool_browser_snapshot(args, ctx).await,
        "browser_code" | "browser_js" => tool_browser_code(args, ctx).await,
        "browser_run" => tool_browser_run(args, ctx).await,
        "browser_click" => tool_browser_click(args, ctx).await,
        "browser_hover" => tool_browser_hover(args, ctx).await,
        "browser_type" => tool_browser_type(args, ctx).await,
        "browser_paste_rich" => tool_browser_paste_rich(args, ctx).await,
        "browser_dialog" => tool_browser_dialog(args, ctx).await,
        "browser_drag" => tool_browser_drag(args, ctx).await,
        "browser_tabs" => tool_browser_tabs(args, ctx).await,
        "browser_select_option" => tool_browser_select_option(args, ctx).await,
        "browser_select" => {
            let mut res = tool_browser_select_option(args, ctx).await;
            res.tool_name = "browser_select".to_string();
            res
        }
        "browser_batch" => tool_browser_batch(args, ctx).await,
        "browser_evaluate" => tool_browser_evaluate(args, ctx).await,
        "browser_screenshot" => tool_browser_screenshot(args, ctx).await,
        "browser_press_key" => tool_browser_press_key(args, ctx).await,
        "browser_scroll" => tool_browser_scroll(args, ctx).await,
        "browser_wait_for" => tool_browser_wait_for(args, ctx).await,
        "browser_wait" => {
            let mut res = tool_browser_wait_for(args, ctx).await;
            res.tool_name = "browser_wait".to_string();
            res
        }
        "browser_upload_file" => tool_browser_upload_file(args, ctx).await,
        "browser_download" => tool_browser_download(args, ctx).await,
        "read_reference_file" => tool_read_reference_file(args, ctx).await,
        "browser_subagent" => tool_browser_subagent(args, ctx).await,
        "browser_subagent_close" => tool_browser_subagent_close(args, ctx).await,
        "browser_extract_text" => tool_browser_extract_text(args, ctx).await,
        "browser_request_takeover" => tool_browser_request_takeover(args, ctx).await,
        "browser_health" => tool_browser_health(args, ctx).await,
        "browser_profile_list"
        | "browser_profile_create"
        | "browser_profile_manage"
        | "browser_profile_audit" => {
            super::browser_profile_tools::execute_browser_profile_tool(name, args, ctx).await
        }
        "distill_browser_script_app" => tool_distill_browser_script_app(args, ctx).await,
        "replay_browser_script_app" => {
            super::workflow_tools::tool_replay_browser_script_app(args, ctx).await
        }
        "vault_list" => tool_vault_list(args, ctx).await,
        "vault_request_card" => tool_vault_request_card(args, ctx).await,
        "vault_fill" => tool_vault_fill(args, ctx).await,
        "human_assist_qr" => tool_human_assist_qr(args, ctx).await,
        "human_assist_click" => tool_human_assist_click(args, ctx).await,
        "text_to_speech" => tool_text_to_speech(args, ctx).await,
        "speech_to_text" => tool_speech_to_text(args, ctx).await,
        "vision_analyze" => tool_vision_analyze(args, ctx).await,
        "image_generate" => tool_image_generate(args, ctx).await,
        "video_generate" => tool_video_generate(args, ctx).await,
        _ => HermesToolResult::err(name, format!("Unknown web/media tool '{name}'")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

async fn tool_web_search(args: Value, _ctx: &HermesToolContext) -> HermesToolResult {
    let Some(query) = args
        .get("query")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("web_search", "Missing required 'query' parameter");
    };
    let raw_provider = args
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim();
    let provider = match fabushi_harness::web_search::WebSearchProvider::parse(raw_provider) {
        Ok(p) => p,
        Err(err) => return HermesToolResult::err("web_search", err),
    };
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(5)
        .clamp(1, 20) as usize;
    let endpoint_override = args
        .get("endpoint_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(ep) = endpoint_override {
        if let Err(err) = resolve_and_validate_public_http_url(ep).await {
            return HermesToolResult::err(
                "web_search",
                format!("Blocked unsafe endpoint_url: {err}"),
            );
        }
    }

    let req = fabushi_harness::web_search::WebSearchRequest {
        query: query.to_string(),
        provider,
        limit,
        endpoint_override: endpoint_override.map(ToString::to_string),
    };
    match fabushi_harness::web_search::execute_web_search(req).await {
        Ok(resp) => {
            let items: Vec<WebSearchResult> = resp
                .results
                .into_iter()
                .map(|hit| WebSearchResult {
                    title: hit.title,
                    url: hit.url,
                    snippet: hit.snippet,
                    source: hit.source,
                })
                .collect();
            let mut formatted = if items.is_empty() {
                format!(
                    "No search results found for '{query}' (tried: {}).",
                    resp.attempted_providers.join(", ")
                )
            } else {
                items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        format!(
                            "{}. [{}]({})\n   {}",
                            i + 1,
                            item.title,
                            item.url,
                            item.snippet
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if let Some(ref note) = resp.fallback_reason {
                formatted = format!("(Note: {note})\n{formatted}");
            }
            let scan = scan_content_for_injection(&formatted);
            let output = if scan.flagged {
                format!(
                    "[SECURITY WARNING: Potential indirect prompt-injection/secrets flagged]\n\n{}",
                    scan.sanitized_text
                )
            } else {
                formatted
            };
            HermesToolResult::ok(
                "web_search",
                output,
                Some(json!({
                    "provider": resp.provider_used,
                    "requested_provider": resp.requested_provider,
                    "attempted_providers": resp.attempted_providers,
                    "fallback_reason": resp.fallback_reason,
                    "query": query,
                    "results": items,
                })),
            )
        }
        Err(e) => HermesToolResult::err("web_search", e),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedWebPage {
    pub title: String,
    pub markdown: String,
    pub links: Vec<(String, String)>,
}

const MAX_SAFE_HTTP_REDIRECTS: usize = 5;
const MAX_WEB_EXTRACT_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Static SSRF validation powered by `browser_policy::network::is_public_http_url`.
/// Blocks loopback (`127.0.0.1`, `127.1`, `0x7f000001`, `0177.0.0.1`, `[::1]`, `localhost`),
/// RFC 1918 LAN, CGNAT, link-local / cloud IMDS (`169.254.169.254`, `metadata.google.internal`,
/// `metadata.goog`, `fd00:ec2::254`), embedded credentials, zero ports, and non-HTTP(S) schemes.
pub(crate) fn validate_public_http_url_static(
    raw_url: &str,
) -> Result<(reqwest::Url, String, u16), String> {
    let trimmed = raw_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("Only http:// and https:// URLs are supported".to_string());
    }
    if !is_public_http_url(trimmed) {
        return Err(format!(
            "Blocked non-public, private, loopback, or metadata URL '{trimmed}'"
        ));
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|e| format!("Invalid URL '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Only http:// and https:// URLs are supported".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URLs with embedded credentials are not permitted".to_string());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("URL '{trimmed}' is missing a valid host"))?
        .to_string();
    let port = parsed
        .port_or_known_default()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("URL '{trimmed}' has an invalid or zero port"))?;
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err(format!(
                "Blocked non-public IP address '{ip}' in URL '{trimmed}'"
            ));
        }
    }
    Ok((parsed, host, port))
}

/// Resolves DNS for `raw_url` and verifies that EVERY resolved IP address satisfies
/// `browser_policy::network::is_public_ip`, preventing private-DNS and DNS-rebinding SSRF.
pub(crate) async fn resolve_and_validate_public_http_url(
    raw_url: &str,
) -> Result<(reqwest::Url, String, Vec<std::net::SocketAddr>), String> {
    let (parsed, host, port) = validate_public_http_url_static(raw_url)?;
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err(format!("Blocked non-public IP address '{ip}'"));
        }
        return Ok((parsed, host, vec![std::net::SocketAddr::new(ip, port)]));
    }

    let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((unbracketed, port))
        .await
        .map_err(|e| format!("DNS resolution failed for host '{host}': {e}"))?
        .collect();
    if resolved.is_empty() {
        return Err(format!(
            "DNS resolution returned no addresses for host '{host}'"
        ));
    }
    for addr in &resolved {
        if !fabushi_harness::is_safe_resolved_ip_for_host(unbracketed, addr.ip()) {
            return Err(format!(
                "Blocked SSRF: host '{host}' resolved to non-public IP address {}",
                addr.ip()
            ));
        }
    }
    Ok((parsed, host, resolved))
}

async fn safe_http_get_follow_public_redirects(
    initial_url: &str,
    max_redirects: usize,
    max_body_bytes: usize,
) -> Result<(String, reqwest::StatusCode, Option<String>, Vec<u8>), String> {
    let client = fabushi_harness::SafeHttpClient::default_pooled()
        .map_err(|e| format!("Failed building SafeHttpClient: {e}"))?;
    let mut headers = fabushi_harness::web_search::browser_fetch_headers();
    if let Ok(parsed) = reqwest::Url::parse(initial_url.trim()) {
        if let Some(host) = parsed.host_str() {
            let lower = host.to_ascii_lowercase();
            if lower.ends_with(".wikipedia.org")
                || lower.ends_with(".wikisource.org")
                || lower.ends_with(".wikimedia.org")
            {
                headers.insert(
                    reqwest::header::USER_AGENT,
                    reqwest::header::HeaderValue::from_static(
                        fabushi_harness::web_search::WIKIMEDIA_USER_AGENT,
                    ),
                );
            }
        }
    }
    let resp = client
        .send_with_redirects(
            reqwest::Method::GET,
            initial_url,
            Some(headers),
            None,
            max_redirects,
            max_body_bytes,
        )
        .await
        .map_err(|e| format!("Blocked/failed HTTP fetch: {e}"))?;
    let content_type = resp
        .headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    Ok((resp.final_url.to_string(), resp.status, content_type, resp.body))
}

async fn validate_browser_navigation_url(
    raw_url: &str,
    ctx: &HermesToolContext,
) -> Result<NormalizedOrigin, String> {
    let trimmed = raw_url.trim();
    let enforce_policy = should_enforce_origin_policy(ctx);
    let mut loopback_dev_permitted = false;

    if let Some(ref registry) = ctx.browser_sessions {
        let policy = registry.origin_policy();
        if enforce_policy || policy.allow_loopback_dev {
            let session_allows = collect_session_allowed_origins(ctx, None);
            match evaluate_origin_policy(trimmed, &policy, &session_allows) {
                OriginDecision::Deny { code, reason } => {
                    let code_str = origin_deny_code_str(code);
                    let origin_opt = NormalizedOrigin::parse(trimmed)
                        .ok()
                        .map(|o| o.as_str().to_string());
                    if let Some(ref facts) = ctx.browser_host_facts {
                        facts.record_blocked_origin(trimmed, origin_opt, code_str, &reason);
                    }
                    return Err(format!(
                        "Origin policy denied navigation ({code_str}): {reason}"
                    ));
                }
                OriginDecision::Allow { .. } | OriginDecision::NeedsApproval { .. } => {
                    if policy.allow_loopback_dev {
                        if let Ok(parsed_origin) = NormalizedOrigin::parse(trimmed) {
                            if is_local_or_loopback_host(parsed_origin.host()) {
                                loopback_dev_permitted = true;
                            }
                        }
                    }
                }
            }
        }
    }

    if !loopback_dev_permitted {
        let (_parsed, host, port) = match validate_public_http_url_static(trimmed) {
            Ok(parts) => parts,
            Err(reason) => {
                let origin_opt = NormalizedOrigin::parse(trimmed)
                    .ok()
                    .map(|o| o.as_str().to_string());
                let code = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    "private_or_metadata_network"
                } else {
                    "invalid_scheme_or_credentials"
                };
                if let Some(ref facts) = ctx.browser_host_facts {
                    facts.record_blocked_origin(trimmed, origin_opt, code, &reason);
                }
                return Err(reason);
            }
        };
        let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
        if unbracketed.parse::<std::net::IpAddr>().is_err() {
            if let Ok(addrs) = tokio::net::lookup_host((unbracketed, port)).await {
                for addr in addrs {
                    if !fabushi_harness::is_safe_resolved_ip_for_host(unbracketed, addr.ip()) {
                        let reason = format!(
                            "Blocked SSRF navigation: host '{host}' resolved to non-public IP {}",
                            addr.ip()
                        );
                        let origin_opt = NormalizedOrigin::parse(trimmed)
                            .ok()
                            .map(|o| o.as_str().to_string());
                        if let Some(ref facts) = ctx.browser_host_facts {
                            facts.record_blocked_origin(
                                trimmed,
                                origin_opt,
                                "private_or_metadata_network",
                                &reason,
                            );
                        }
                        return Err(reason);
                    }
                }
            }
        }
    }

    NormalizedOrigin::parse(trimmed).map_err(|e| {
        if let Some(ref facts) = ctx.browser_host_facts {
            facts.record_blocked_origin(
                trimmed,
                None,
                "invalid_scheme_or_credentials",
                e.to_string(),
            );
        }
        e.to_string()
    })
}

async fn tool_web_extract(args: Value, _ctx: &HermesToolContext) -> HermesToolResult {
    let Some(url) = args
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("web_extract", "Missing required 'url' parameter");
    };

    // Let full extracted pages (up to 512K chars) flow into the lossless spill-to-disk pipeline
    // unless the caller explicitly requests a tighter max_chars cap.
    let explicit_max_chars = args
        .get("max_chars")
        .and_then(|v| v.as_u64())
        .map(|v| (v as usize).clamp(512, 512_000));
    let max_chars = explicit_max_chars.unwrap_or(512_000);
    let include_links = args
        .get("include_links")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let (final_url, status, content_type, raw_body) = match safe_http_get_follow_public_redirects(
        url,
        MAX_SAFE_HTTP_REDIRECTS,
        MAX_WEB_EXTRACT_BODY_BYTES,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => return HermesToolResult::err("web_extract", err),
    };
    if !status.is_success() {
        return HermesToolResult::err("web_extract", format!("Target URL returned HTTP {status}"));
    }
    let body = fabushi_harness::web_search::decode_response_bytes(
        &raw_body,
        content_type.as_deref(),
    );

    let extracted = if fabushi_harness::web_search::is_plain_text_content_type(
        content_type.as_deref(),
    ) {
        ExtractedWebPage {
            title: String::new(),
            markdown: body.trim().to_string(),
            links: Vec::new(),
        }
    } else {
        html_to_markdown(&body, include_links)
    };
    let mut md = extracted.markdown;
    let total_md_chars = md.chars().count();
    if total_md_chars > max_chars {
        md = md.chars().take(max_chars).collect::<String>();
        md.push_str(&format!(
            "\n[... web_extract cut at {max_chars} of {total_md_chars} characters; omit max_chars or pass a larger max_chars to capture more ...]"
        ));
    }

    let scan = scan_content_for_injection(&md);
    let output = if scan.flagged {
        format!(
            "# {}\n\n[SECURITY WARNING: Potential indirect prompt-injection/secrets flagged]\n\n{}",
            extracted.title, scan.sanitized_text
        )
    } else if extracted.title.is_empty() {
        md.clone()
    } else {
        format!("# {}\n\n{}", extracted.title, md)
    };

    HermesToolResult::ok(
        "web_extract",
        output,
        Some(json!({
            "url": final_url,
            "title": extracted.title,
            "content_type": content_type,
            "link_count": extracted.links.len(),
            "injection_flagged": scan.flagged,
        })),
    )
}

/// Pure-Rust HTML-to-Markdown converter stripping script/style/head/comments and preserving headings,
/// lists, code, links, and numeric/named HTML entities (delegated to `fabushi_harness::web_search`).
pub fn html_to_markdown(html: &str, include_links: bool) -> ExtractedWebPage {
    let page = fabushi_harness::web_search::html_to_markdown(html, include_links);
    ExtractedWebPage {
        title: page.title,
        markdown: page.markdown,
        links: page.links,
    }
}

// ----------------------------------------------------------------------------
// Built-in CEF Browser Engine & Zero-Knowledge Vault / Assist Tools
// ----------------------------------------------------------------------------

fn explicit_session_id(args: &Value) -> Option<&str> {
    args.get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn resolve_session_id(args: &Value, ctx: &HermesToolContext) -> String {
    if let Some(ref bound_tab) = ctx.browser_subagent_tab_session_id {
        return bound_tab.clone();
    }
    explicit_session_id(args)
        .map(ToString::to_string)
        .unwrap_or_else(|| ctx.session_id.clone())
}

enum AcquiredBrowserSession {
    TurnScoped(Arc<BrowserAutomationSession>),
    Standalone(AiTurnGuard),
}

impl AcquiredBrowserSession {
    fn session(&self) -> &Arc<BrowserAutomationSession> {
        match self {
            Self::TurnScoped(s) => s,
            Self::Standalone(g) => g.session(),
        }
    }
}

async fn resolve_and_lock_session(
    tool_name: &str,
    args: &Value,
    ctx: &HermesToolContext,
    origin_hint: Option<&NormalizedOrigin>,
) -> Result<AcquiredBrowserSession, HermesToolResult> {
    let Some(ref registry) = ctx.browser_sessions else {
        return Err(HermesToolResult::err(
            tool_name,
            "No BrowserSessionRegistry attached to HermesToolContext",
        ));
    };
    let explicit_sid = if let Some(ref bound_tab) = ctx.browser_subagent_tab_session_id {
        Some(bound_tab.as_str())
    } else {
        explicit_session_id(args)
    };
    let cdp_url = resolve_browser_cdp_endpoint(args, ctx);
    let session = registry
        .resolve_session_for_chat(
            explicit_sid,
            ctx.browser_subagent_tab_session_id
                .as_deref()
                .unwrap_or(&ctx.session_id),
            ctx.chat_id,
            ctx.bot_browser.as_ref(),
            cdp_url.as_deref(),
            origin_hint,
        )
        .await
        .map_err(|e| HermesToolResult::err(tool_name, e.to_string()))?;

    let canonical_sid = session.session_id().to_string();
    if ctx.session_id.starts_with("local_chat_") || ctx.session_id.starts_with("local_group_") {
        let owner_tid = super::browser_session::extract_embedded_thread_id(&ctx.session_id);
        registry.set_tab_owner_thread(&canonical_sid, owner_tid.as_deref());
    }
    if let Some(ref guard_map) = ctx.browser_ai_guards {
        let mut guards = guard_map.lock().await;
        if !guards.contains_key(&canonical_sid) {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
            let guard = loop {
                if ctx.cancellation.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(HermesToolResult::err(
                        tool_name,
                        "CANCELLED: turn cancelled while acquiring browser session",
                    ));
                }
                match session.try_begin_ai_turn() {
                    Ok(g) => break g,
                    Err(e) if tokio::time::Instant::now() < deadline => {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_millis(50),
                            super::cancel_signal_notify().notified(),
                        )
                        .await;
                        let _ = e;
                    }
                    Err(e) => return Err(HermesToolResult::err(tool_name, e.to_string())),
                }
            };
            session.set_turn_cancel_flag(Some(Arc::clone(&ctx.cancellation)));
            guards.insert(canonical_sid, guard);
        } else {
            session.set_turn_cancel_flag(Some(Arc::clone(&ctx.cancellation)));
        }
        Ok(AcquiredBrowserSession::TurnScoped(session))
    } else {
        let guard = session
            .try_begin_standalone_step()
            .map_err(|e| HermesToolResult::err(tool_name, e.to_string()))?;
        session.set_turn_cancel_flag(Some(Arc::clone(&ctx.cancellation)));
        Ok(AcquiredBrowserSession::Standalone(guard))
    }
}

fn parse_semantic_locator(args: &Value, allow_text_field: bool) -> SemanticLocator {
    let get_opt = |k: &str| -> Option<String> {
        args.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let css_selector = get_opt("css_selector").or_else(|| get_opt("selector"));
    let text_anchor = get_opt("text_anchor").or_else(|| {
        if allow_text_field {
            get_opt("text")
        } else {
            None
        }
    });
    let mut loc = SemanticLocator {
        ref_id: get_opt("ref_id"),
        test_id: get_opt("test_id"),
        aria_label: get_opt("aria_label"),
        role: get_opt("role"),
        text_anchor,
        css_selector,
        name_attr: get_opt("name_attr").or_else(|| get_opt("name")),
    };
    if loc.is_empty() {
        if let Some(raw_stable) = get_opt("loc").or_else(|| get_opt("stable_locator")) {
            loc = SemanticLocator::from_stable_locator(&raw_stable);
        }
    }
    if let Some(rev) = args
        .get("snapshot_rev")
        .or_else(|| args.get("expected_rev"))
        .and_then(|v| v.as_u64())
        .filter(|&r| r > 0)
    {
        loc = loc.with_expected_rev(rev);
    }
    loc
}

fn has_non_css_semantic_fields(locator: &SemanticLocator) -> bool {
    locator.ref_id.is_some()
        || locator.test_id.is_some()
        || locator.aria_label.is_some()
        || locator.role.is_some()
        || locator.text_anchor.is_some()
        || locator.name_attr.is_some()
}

fn parse_modifiers_list(args: &Value) -> Result<Vec<String>, String> {
    let Some(raw) = args.get("modifiers") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = raw.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(
                    "Each entry in 'modifiers' must be a string (e.g. 'Control', 'Meta', 'Alt', 'Shift')"
                        .to_string(),
                );
            };
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        return Ok(out);
    }
    if let Some(s) = raw.as_str() {
        return Ok(s
            .split(|c| c == '+' || c == ',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToString::to_string)
            .collect());
    }
    Err(
        "'modifiers' must be an array of modifier names (e.g. [\"Control\"], [\"Meta\", \"Shift\"])"
            .to_string(),
    )
}

#[derive(Debug, Clone)]
struct ParsedPressKeyArgs {
    dispatch_key: String,
    display_chord: String,
    locator: Option<SemanticLocator>,
    modifier_mask: u8,
    resolved: bot_browser::ResolvedKeySpec,
}

fn normalize_raw_key_input(raw_key: &str) -> Option<&str> {
    if matches!(raw_key, " " | "\r" | "\n" | "\r\n" | "\t") {
        return Some(raw_key);
    }
    if raw_key.contains('+')
        && (raw_key.ends_with('\n')
            || raw_key.ends_with('\r')
            || raw_key.ends_with('\t')
            || raw_key.ends_with("+ "))
    {
        return Some(raw_key);
    }
    let trimmed = raw_key.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_press_key_args(args: &Value) -> Result<ParsedPressKeyArgs, String> {
    let raw_key = args
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing required 'key'".to_string())?;
    let Some(key) = normalize_raw_key_input(raw_key) else {
        return Err("Missing required 'key'".to_string());
    };
    let locator = parse_step_locator(args, false);
    let modifiers = parse_modifiers_list(args)?;
    let extra_mask =
        bot_browser::parse_modifier_names(&modifiers).map_err(|e| e.to_string())?;
    let resolved = bot_browser::resolve_key_chord(key, extra_mask).map_err(|e| e.to_string())?;
    let display_chord = bot_browser::format_key_chord_with_modifiers(&resolved);
    let dispatch_key = if resolved.code == "NumpadEnter" {
        "NumpadEnter".to_string()
    } else {
        resolved.key.clone()
    };
    let modifier_mask = resolved.modifiers;
    Ok(ParsedPressKeyArgs {
        dispatch_key,
        display_chord,
        locator: (!locator.is_empty()).then_some(locator),
        modifier_mask,
        resolved,
    })
}

fn split_type_text_and_submit(raw_text: &str, explicit_submit: bool) -> (&str, bool) {
    if let Some(stripped) = raw_text.strip_suffix("\r\n") {
        (stripped, true)
    } else if let Some(stripped) = raw_text.strip_suffix('\n') {
        (stripped, true)
    } else if let Some(stripped) = raw_text.strip_suffix('\r') {
        (stripped, true)
    } else {
        (raw_text, explicit_submit)
    }
}

const CLEAR_FOCUSED_EDITABLE_JS: &str = r#"(() => {
  try {
    function isSensitive(node) {
      if (!node || node.nodeType !== 1) return false;
      const inputType = String(node.getAttribute('type') || node.type || '').toLowerCase();
      const ac = String(node.getAttribute('autocomplete') || '').toLowerCase();
      const nm = String(node.getAttribute('name') || '').toLowerCase();
      const eid = String(node.getAttribute('id') || '').toLowerCase();
      const aria = String(node.getAttribute('aria-label') || '').toLowerCase();
      const ph = String(node.getAttribute('placeholder') || '').toLowerCase();
      const tid = String(node.getAttribute('data-testid') || '').toLowerCase();
      const hay = [ac, nm, eid, aria, ph, tid].join(' ');
      if (
        inputType === 'password' ||
        ac.includes('password') ||
        ac === 'one-time-code' ||
        ac.includes('cc-number') ||
        ac.includes('cc-csc') ||
        hay.includes('password') ||
        hay.includes('passwd') ||
        hay.includes('passcode') ||
        hay.includes('totp') ||
        hay.includes('one-time-code') ||
        hay.includes('secret') ||
        hay.includes('api_key') ||
        hay.includes('apikey') ||
        hay.includes('auth_token') ||
        hay.includes('access_token') ||
        hay.includes('private_key') ||
        hay.includes('secret_key') ||
        hay.includes('credential') ||
        hay.includes('mnemonic') ||
        hay.includes('cardnumber') ||
        hay.includes('ct0')
      ) {
        return true;
      }
      return /(?:^|[^a-z0-9])(otp|pin|pwd|token|cvv|cvc|csc)(?:[^a-z0-9]|$)/.test(hay);
    }

    let doc = document;
    let el = doc.activeElement;
    for (let depth = 0; depth < 8 && el; depth++) {
      if (el.shadowRoot && el.shadowRoot.activeElement) {
        el = el.shadowRoot.activeElement;
        continue;
      }
      if ((el.tagName === 'IFRAME' || el.tagName === 'FRAME') && el.contentDocument && el.contentDocument.activeElement) {
        doc = el.contentDocument;
        el = doc.activeElement;
        continue;
      }
      break;
    }
    if (!el) return { cleared: false, reason: 'no_active_element' };
    const tag = (el.tagName || '').toLowerCase();
    if (isSensitive(el)) {
      return { cleared: false, reason: 'sensitive', tag };
    }
    if (tag === 'input' || tag === 'textarea') {
      if (el.readOnly || el.disabled) {
        return { cleared: false, reason: el.disabled ? 'disabled' : 'readonly', tag };
      }
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const proto = tag === 'textarea'
        ? (win.HTMLTextAreaElement && win.HTMLTextAreaElement.prototype)
        : (win.HTMLInputElement && win.HTMLInputElement.prototype);
      const desc = proto && Object.getOwnPropertyDescriptor(proto, 'value');
      if (desc && typeof desc.set === 'function') {
        desc.set.call(el, '');
      } else {
        el.value = '';
      }
      try {
        el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'deleteContentBackward' }));
      } catch (_) {
        el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
      }
      return { cleared: true, tag };
    }
    if (el.isContentEditable) {
      const visible = String(el.textContent || '').replace(/[\u200B\uFEFF\s]/g, '');
      if (visible.length > 0) {
        const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        try {
          const sel = win.getSelection && win.getSelection();
          if (sel && doc.createRange) {
            const range = doc.createRange();
            range.selectNodeContents(el);
            sel.removeAllRanges();
            sel.addRange(range);
            if (typeof doc.execCommand === 'function') {
              doc.execCommand('delete', false);
            } else {
              range.deleteContents();
            }
          } else {
            el.textContent = '';
          }
        } catch (_) {
          try { el.textContent = ''; } catch (__) {}
        }
        const remaining = String(el.textContent || '').replace(/[\u200B\uFEFF\s]/g, '');
        if (remaining.length > 0) {
          try { el.textContent = ''; } catch (_) {}
        }
        try {
          el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'deleteContentBackward' }));
        } catch (_) {
          el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
        }
      }
      return { cleared: true, tag };
    }
    return { cleared: false, reason: 'not_editable', tag };
  } catch (e) {
    return { cleared: false, error: String(e) };
  }
})()"#;

const CHECK_FOCUSED_EDITABLE_SENSITIVITY_JS: &str = r#"(() => {
  try {
    let doc = document;
    let el = doc.activeElement;
    for (let depth = 0; depth < 8 && el; depth++) {
      if (el.shadowRoot && el.shadowRoot.activeElement) {
        el = el.shadowRoot.activeElement;
        continue;
      }
      if ((el.tagName === 'IFRAME' || el.tagName === 'FRAME') && el.contentDocument && el.contentDocument.activeElement) {
        doc = el.contentDocument;
        el = doc.activeElement;
        continue;
      }
      break;
    }
    if (!el || el.nodeType !== 1) return { cleared: false, reason: 'no_active_element' };
    const tag = (el.tagName || '').toLowerCase();
    const inputType = String(el.getAttribute('type') || el.type || '').toLowerCase();
    const ac = String(el.getAttribute('autocomplete') || '').toLowerCase();
    const nm = String(el.getAttribute('name') || '').toLowerCase();
    const eid = String(el.getAttribute('id') || '').toLowerCase();
    const aria = String(el.getAttribute('aria-label') || '').toLowerCase();
    const ph = String(el.getAttribute('placeholder') || '').toLowerCase();
    const tid = String(el.getAttribute('data-testid') || '').toLowerCase();
    const hay = [ac, nm, eid, aria, ph, tid].join(' ');
    if (
      inputType === 'password' ||
      ac.includes('password') ||
      ac === 'one-time-code' ||
      ac.includes('cc-number') ||
      ac.includes('cc-csc') ||
      hay.includes('password') ||
      hay.includes('passwd') ||
      hay.includes('passcode') ||
      hay.includes('totp') ||
      hay.includes('one-time-code') ||
      hay.includes('secret') ||
      hay.includes('api_key') ||
      hay.includes('apikey') ||
      hay.includes('auth_token') ||
      hay.includes('access_token') ||
      hay.includes('private_key') ||
      hay.includes('secret_key') ||
      hay.includes('credential') ||
      hay.includes('mnemonic') ||
      hay.includes('cardnumber') ||
      hay.includes('ct0') ||
      /(?:^|[^a-z0-9])(otp|pin|pwd|token|cvv|cvc|csc)(?:[^a-z0-9]|$)/.test(hay)
    ) {
      return { cleared: false, reason: 'sensitive', tag };
    }
    if ((tag === 'input' || tag === 'textarea') && (el.readOnly || el.disabled)) {
      return { cleared: false, reason: el.disabled ? 'disabled' : 'readonly', tag };
    }
    if (tag === 'input' || tag === 'textarea' || el.isContentEditable) {
      return { cleared: true, tag };
    }
    return { cleared: false, reason: 'not_editable', tag };
  } catch (e) {
    return { cleared: false, error: String(e) };
  }
})()"#;

fn check_clear_focused_editable_result(val: &Value) -> Result<(), BotBrowserError> {
    let payload = val
        .get("result")
        .and_then(|r| r.get("value"))
        .unwrap_or(val);
    let reason = payload.get("reason").and_then(Value::as_str).unwrap_or("");
    let tag = payload
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or("element");
    match reason {
        "sensitive" => Err(BotBrowserError::PermissionDenied(
            "Refusing to type into password/OTP/token field via browser_type; use vault_request_card / vault_fill.".to_string(),
        )),
        "readonly" => Err(BotBrowserError::Cdp(format!(
            "Focused element (<{tag}>) is readOnly and cannot be typed into; use browser_select if it is a dropdown/combobox."
        ))),
        "disabled" => Err(BotBrowserError::Cdp(format!(
            "Focused element (<{tag}>) is disabled and cannot be typed into."
        ))),
        "not_editable" | "no_active_element" => Err(BotBrowserError::Cdp(format!(
            "Focused element (<{tag}>) is not an editable input/textarea/contenteditable; pass a target ref_id/selector to browser_type."
        ))),
        _ => Ok(()),
    }
}

/// Best-effort live frame broadcaster used to keep the Chat Browser Action Card,
/// Right Side Panel Browser, Bot Profile Browser, and Built-in `BrowserWorkspace`
/// synchronized on every bot browser action.
async fn emit_session_live_frame(
    sess: &Arc<BrowserAutomationSession>,
    known_url: Option<&str>,
    status_label: &str,
    needs_takeover: bool,
    takeover_reason: Option<String>,
    pre_captured_png: Option<Vec<u8>>,
) {
    emit_session_live_frame_with_title(
        sess,
        known_url,
        None,
        status_label,
        needs_takeover,
        takeover_reason,
        pre_captured_png,
    )
    .await;
}

async fn emit_session_live_frame_with_title(
    sess: &Arc<BrowserAutomationSession>,
    known_url: Option<&str>,
    known_title: Option<&str>,
    status_label: &str,
    needs_takeover: bool,
    takeover_reason: Option<String>,
    pre_captured_png: Option<Vec<u8>>,
) {
    let backend = sess.backend();
    let url = match known_url {
        Some(u) if !u.trim().is_empty() => u.to_string(),
        _ => tokio::time::timeout(std::time::Duration::from_millis(600), backend.current_url())
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default(),
    };
    let title = match known_title {
        Some(t) if !t.trim().is_empty() => t.to_string(),
        _ => tokio::time::timeout(std::time::Duration::from_millis(600), backend.page_title())
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default(),
    };
    // Performance: when a live native CEF surface is attached (`cef_surface_target().is_some()`)
    // and we do not need a static takeover snapshot, the desktop UI renders directly from the
    // live CEF shared-memory framebuffer and discards `png_bytes`. Skip the expensive CDP
    // PNG capture on every click/navigate!
    let is_live_cef = backend.cef_surface_target().is_some();
    if pre_captured_png.is_none() && !needs_takeover && is_live_cef {
        sess.emit_frame_updated(url, title, Vec::new(), status_label, false, None);
        return;
    }

    // For non-CEF backends (e.g. WKWebView / external CDP) on routine non-takeover actions,
    // emit metadata immediately and capture the preview PNG asynchronously so we never add
    // 250ms-5s of latency to every click/type/navigate step.
    if pre_captured_png.is_none()
        && !needs_takeover
        && backend.backend_kind() != BrowserBackendKind::MockCdp
    {
        sess.emit_frame_updated(
            url.clone(),
            title.clone(),
            Vec::new(),
            status_label,
            false,
            None,
        );
        let sess_bg = Arc::clone(sess);
        let backend_bg = Arc::clone(&backend);
        let status_bg = status_label.to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let png = tokio::time::timeout(
                    std::time::Duration::from_millis(2000),
                    backend_bg.capture_screenshot(),
                )
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
                if !png.is_empty() {
                    sess_bg.emit_frame_updated(url, title, png, &status_bg, false, None);
                }
            });
        }
        return;
    }

    let png_bytes = match pre_captured_png {
        Some(bytes) if !bytes.is_empty() => bytes,
        _ if backend.backend_kind() == BrowserBackendKind::MockCdp && !needs_takeover => Vec::new(),
        _ => {
            let first = tokio::time::timeout(
                std::time::Duration::from_millis(2500),
                backend.capture_screenshot(),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
            if !first.is_empty() {
                first
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                tokio::time::timeout(
                    std::time::Duration::from_millis(2500),
                    backend.capture_screenshot(),
                )
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
            }
        }
    };
    sess.emit_frame_updated(
        url,
        title,
        png_bytes,
        status_label,
        needs_takeover,
        takeover_reason,
    );
}

fn attach_resumed_context(mut res: HermesToolResult, gate_info: &StepGateInfo) -> HermesToolResult {
    if !gate_info.resumed_from_takeover {
        return res;
    }
    let url_str = gate_info.refreshed_url.as_deref().unwrap_or("");
    let title_str = gate_info.refreshed_title.as_deref().unwrap_or("");
    let excerpt = gate_info
        .refreshed_snapshot
        .as_ref()
        .map(|s| s.text_excerpt.as_str())
        .unwrap_or("");
    res.output = format!(
        "[Resumed from user takeover — live URL: {url_str}, title: {title_str}, excerpt: {excerpt}]\n{}",
        res.output
    );
    let resumed_meta = json!({
        "resumed_from_takeover": true,
        "refreshed_url": gate_info.refreshed_url,
        "refreshed_title": gate_info.refreshed_title,
        "refreshed_snapshot": gate_info.refreshed_snapshot,
    });
    match &mut res.structured {
        Some(Value::Object(map)) => {
            map.insert("resumed_from_takeover".into(), json!(true));
            if let Some(ref u) = gate_info.refreshed_url {
                map.insert("refreshed_url".into(), json!(u));
            }
            if let Some(ref t) = gate_info.refreshed_title {
                map.insert("refreshed_title".into(), json!(t));
            }
            if let Some(ref s) = gate_info.refreshed_snapshot {
                if let Ok(sv) = serde_json::to_value(s) {
                    map.insert("refreshed_snapshot".into(), sv);
                }
            }
        }
        _ => {
            res.structured = Some(resumed_meta);
        }
    }
    res
}

fn resolve_task_id(args: &Value, ctx: &HermesToolContext) -> String {
    args.get("task_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("task_{}_{}", ctx.session_id, ctx.turn_index))
}

fn resolve_browser_cdp_endpoint(args: &Value, ctx: &HermesToolContext) -> Option<String> {
    // Hard-block direct CDP endpoint override for isolated browser subagents so an injected
    // `cdp_url` argument can never connect to arbitrary internal/localhost services.
    if ctx.browser_subagent_session_id.is_some() {
        return None;
    }
    args.get("cdp_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            ctx.browser_cdp_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            fabushi_harness::brand::BrandEnvResolver::resolve("BROWSER_CDP_URL")
                .map(|v| v.value.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn require_orchestrator<'a>(
    tool_name: &str,
    ctx: &'a HermesToolContext,
) -> Result<&'a Arc<BotBrowserOrchestrator>, HermesToolResult> {
    ctx.bot_browser.as_ref().ok_or_else(|| {
        HermesToolResult::err(
            tool_name,
            "Built-in CEF BotBrowserOrchestrator is not attached to HermesToolContext",
        )
    })
}

fn direct_browser_cdp_bridge(
    tool_name: &str,
    args: &Value,
    ctx: &HermesToolContext,
) -> Result<CdpBridge, HermesToolResult> {
    let Some(endpoint) = resolve_browser_cdp_endpoint(args, ctx) else {
        return Err(HermesToolResult::err(
            tool_name,
            "Built-in CEF browser engine is not attached (HermesToolContext.bot_browser is None) and no CDP endpoint (cdp_url / HERMES_BROWSER_CDP_URL) was provided.",
        ));
    };
    let transport = WsCdpTransport::with_client(
        endpoint,
        ctx.http_client.clone(),
        std::time::Duration::from_secs(15),
    );
    Ok(CdpBridge::new(Arc::new(transport)))
}

fn parse_login_selectors(args: &Value) -> Result<LoginFormSelectors, String> {
    let nested = args.get("selectors");
    let extract = |key: &str| -> Option<String> {
        args.get(key)
            .and_then(|v| v.as_str())
            .or_else(|| nested.and_then(|obj| obj.get(key)).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    let username_selector = extract("username_selector")
        .ok_or_else(|| "Missing required 'username_selector'".to_string())?;
    let password_selector = extract("password_selector")
        .ok_or_else(|| "Missing required 'password_selector'".to_string())?;
    let totp_selector = extract("totp_selector");
    let submit_selector = extract("submit_selector");

    Ok(LoginFormSelectors {
        username_selector,
        password_selector,
        totp_selector,
        submit_selector,
    })
}

fn serialize_tool_json<T: Serialize>(tool_name: &str, value: &T) -> HermesToolResult {
    match serde_json::to_value(value) {
        Ok(structured) => {
            let output = serde_json::to_string_pretty(&structured).unwrap_or_default();
            HermesToolResult::ok(tool_name, output, Some(structured))
        }
        Err(e) => HermesToolResult::err(tool_name, format!("Failed serializing result: {e}")),
    }
}

fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG signature (8 bytes) + IHDR length (4) + "IHDR" (4) + width (4) + height (4) = 24 bytes
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn format_transient_events_block(events: &[BrowserTransientEvent], header: &str) -> String {
    if events.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(header);
    out.push('\n');
    for ev in events {
        let icon = match ev.level.as_str() {
            "error" => "❌",
            "warning" => "⚠️",
            "success" => "✅",
            _ => "ℹ️",
        };
        let age_part = if ev.age_ms >= 1000 {
            format!(" ({:.1}s ago)", ev.age_ms as f64 / 1000.0)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- {icon} [{}/{}] {}{}\n",
            ev.kind, ev.level, ev.text, age_part
        ));
    }
    out
}

fn format_snapshot_scope_label(scope: &bot_browser::types::SnapshotScope) -> String {
    match scope {
        bot_browser::types::SnapshotScope::Viewport => "viewport".to_string(),
        bot_browser::types::SnapshotScope::FullPage => "full_page".to_string(),
        bot_browser::types::SnapshotScope::Subtree { root_ref } => {
            format!("subtree({root_ref})")
        }
    }
}

fn format_snapshot_inner(
    snapshot: &BrowserSnapshot,
    max_elements: usize,
    max_text_chars: usize,
    skip_transient_and_errors: bool,
) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str(&format!("URL: {}\n", snapshot.url));
    if !snapshot.title.is_empty() {
        out.push_str(&format!("Title: {}\n", snapshot.title));
    }
    if snapshot.snapshot_rev > 0 || !snapshot.scope.is_viewport() {
        out.push_str(&format!(
            "Snapshot rev: {} (scope={})\n",
            snapshot.snapshot_rev,
            format_snapshot_scope_label(&snapshot.scope)
        ));
    }
    if let Some(vp) = &snapshot.viewport {
        out.push_str(&format!(
            "Viewport (CSS px): {:.0}x{:.0} (dpr={:.2})\n",
            vp.width, vp.height, vp.device_pixel_ratio
        ));
    }
    if !skip_transient_and_errors {
        if let Some(ref dlg) = snapshot.active_dialog {
            out.push_str(&format!("⚠️ Active Browser Dialog: {dlg}\n"));
        }
        if !snapshot.transient_events.is_empty() {
            out.push_str(&format_transient_events_block(
                &snapshot.transient_events,
                "⚡ Transient / Alert Messages:",
            ));
        }
        if !snapshot.inline_errors.is_empty() {
            out.push_str("⚠️ Inline Validation Errors:\n");
            for err in &snapshot.inline_errors {
                out.push_str(&format!("- {err}\n"));
            }
        }
    }
    let total = snapshot.interactive_elements.len();
    let shown = total.min(max_elements);
    out.push_str(&format!(
        "Interactive controls ({shown}/{total}; prefer `ref_id` or `loc=` with browser_run / browser_click / browser_hover / browser_type / browser_press_key / browser_select):\n"
    ));
    for el in snapshot.interactive_elements.iter().take(shown) {
        out.push_str("- [");
        out.push_str(&el.ref_id);
        out.push(']');
        if el.in_overlay {
            out.push_str(" [overlay]");
        } else if !el.in_viewport && el.rect.is_some() {
            out.push_str(" [offscreen]");
        }
        let kind = el
            .role
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&el.tag);
        out.push(' ');
        out.push_str(kind);
        let primary_label = el
            .aria_label
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!el.text.is_empty()).then_some(el.text.as_str()))
            .or_else(|| el.placeholder.as_deref().filter(|s| !s.is_empty()));
        if let Some(label) = primary_label {
            out.push_str(&format!(" {:?}", label));
            if let Some(aria) = el.aria_label.as_deref().filter(|s| !s.is_empty()) {
                if !el.text.is_empty() && aria != el.text && !aria.contains(&el.text) {
                    out.push_str(&format!(" text={:?}", el.text));
                }
            }
        }
        if let Some(val) = el.value.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!(" value={:?}", val));
        }
        if el.disabled {
            out.push_str(" [disabled]");
        }
        if el.readonly {
            out.push_str(" [readonly]");
        }
        if let Some(exp) = el.expanded {
            out.push_str(if exp { " [expanded]" } else { " [collapsed]" });
        }
        if el.selected == Some(true) {
            out.push_str(" [selected]");
        }
        if !el.options.is_empty() {
            let preview: Vec<&str> = el.options.iter().take(8).map(String::as_str).collect();
            let extra = el.options.len().saturating_sub(8);
            if extra > 0 {
                out.push_str(&format!(" options={preview:?}(+{extra})"));
            } else {
                out.push_str(&format!(" options={preview:?}"));
            }
        }
        if let Some(rect) = &el.rect {
            let cx = (rect.x + rect.width / 2.0).round() as i64;
            let cy = (rect.y + rect.height / 2.0).round() as i64;
            out.push_str(&format!(" @({cx},{cy})"));
        }
        if let Some(loc) = el.stable_locator.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if loc.starts_with("loc=") {
                out.push_str(&format!(" {loc}"));
            } else {
                out.push_str(&format!(" loc={loc}"));
            }
        }
        if !el.selector.is_empty() && el.selector.len() <= 52 {
            out.push_str(&format!(" css={}", el.selector));
        }
        out.push('\n');
    }
    if total > shown {
        out.push_str(&format!(
            "... (+{} more controls; call browser_snapshot to inspect all)\n",
            total - shown
        ));
    }
    if let Some(tree) = snapshot
        .compact_tree
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("\nCompact AX/DOM tree:\n");
        let tree_cap = max_text_chars.max(4000);
        let tree_chars = tree.chars().count();
        if tree_chars <= tree_cap {
            out.push_str(tree);
        } else {
            let snippet: String = tree.chars().take(tree_cap).collect();
            out.push_str(&snippet);
            out.push_str(&format!(
                "\n... (+{} chars truncated)",
                tree_chars - tree_cap
            ));
        }
        out.push('\n');
    }
    if !snapshot.media_elements.is_empty() {
        out.push_str("\nMedia elements:\n");
        for media in snapshot.media_elements.iter().take(12) {
            let tag = if media.tag.trim().is_empty() {
                "media"
            } else {
                media.tag.trim()
            };
            out.push_str("- ");
            if let Some(ref rid) = media.ref_id.as_deref().filter(|s| !s.is_empty()) {
                out.push_str(&format!("[{rid}] "));
            }
            out.push_str(&format!("<{tag}>"));
            if media.in_shadow_dom {
                out.push_str(" [shadow]");
            }
            out.push_str(&format!(
                " readyState={} networkState={} paused={}",
                media.ready_state, media.network_state, media.paused
            ));
            if media.video_width > 0 || media.video_height > 0 {
                out.push_str(&format!(" {}x{}", media.video_width, media.video_height));
            }
            if let Some(dur) = media.duration_secs.filter(|d| d.is_finite() && *d >= 0.0) {
                out.push_str(&format!(" duration={dur:.1}s"));
            }
            if let Some(code) = media.error_code {
                out.push_str(&format!(" error_code={code}"));
            }
            if let Some(err_msg) = media
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push_str(&format!(" error={err_msg:?}"));
            }
            let effective_src = if !media.current_src.trim().is_empty() {
                media.current_src.trim()
            } else {
                media.src.trim()
            };
            if !effective_src.is_empty() {
                let redacted_src = redact_url_for_trace(effective_src);
                let display_src: String = if redacted_src.chars().count() > 220 {
                    format!("{}…", redacted_src.chars().take(219).collect::<String>())
                } else {
                    redacted_src
                };
                out.push_str(&format!(" src={display_src}"));
            }
            out.push('\n');
        }
        if snapshot.media_elements.len() > 12 {
            out.push_str(&format!(
                "... (+{} more media elements)\n",
                snapshot.media_elements.len() - 12
            ));
        }
    }
    if let Some(ref uv) = snapshot.unsupported_video {
        out.push_str("\n⚠️ Unsupported video detected on page:");
        if !uv.codec_hint.trim().is_empty() {
            out.push_str(&format!(" codec={}", uv.codec_hint.trim()));
        }
        if !uv.reason.trim().is_empty() {
            out.push_str(&format!(" reason={}", uv.reason.trim()));
        }
        if !uv.src.trim().is_empty() {
            let redacted = redact_url_for_trace(uv.src.trim());
            let clipped: String = if redacted.chars().count() > 220 {
                format!("{}…", redacted.chars().take(219).collect::<String>())
            } else {
                redacted
            };
            out.push_str(&format!(" src={clipped}"));
        }
        if !uv.page_url.trim().is_empty() {
            out.push_str(&format!(" page={}", redact_url_for_trace(uv.page_url.trim())));
        }
        out.push_str(" (use `browser_download` with the download button's `ref_id` or video `src` to download locally, or switch the tab to the native engine for inline playback).\n");
    }
    if !snapshot.recent_downloads.is_empty() {
        out.push_str("\nRecent browser downloads:\n");
        for dl in &snapshot.recent_downloads {
            let size_str = match dl.total_bytes {
                Some(total) if total > 0 => format!("{} / {} bytes", dl.bytes, total),
                _ => format!("{} bytes", dl.bytes),
            };
            out.push_str(&format!(
                "- [{}] {} ({}) path={}",
                dl.state, dl.name, size_str, dl.path
            ));
            if let Some(err) = dl.error.as_deref().filter(|s| !s.is_empty()) {
                out.push_str(&format!(" error={err}"));
            }
            out.push('\n');
        }
    }
    let trimmed_text = snapshot.text_excerpt.trim();
    if !trimmed_text.is_empty() && max_text_chars > 0 {
        out.push_str("\nPage text excerpt:\n");
        let char_count = trimmed_text.chars().count();
        if char_count <= max_text_chars {
            out.push_str(trimmed_text);
        } else {
            let snippet: String = trimmed_text.chars().take(max_text_chars).collect();
            out.push_str(&snippet);
            out.push_str(&format!(
                "\n... (+{} chars truncated)",
                char_count - max_text_chars
            ));
        }
        out.push('\n');
    }
    if let Some(hint) = snapshot
        .viewport_overflow_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(hint);
        out.push('\n');
    }
    out
}

pub fn format_snapshot_for_llm(snapshot: &BrowserSnapshot) -> String {
    format_snapshot_inner(snapshot, usize::MAX, 12_000, false)
}

fn format_snapshot_compact_for_llm(
    snapshot: &BrowserSnapshot,
    max_elements: usize,
    max_text_chars: usize,
    skip_transient_and_errors: bool,
) -> String {
    format_snapshot_inner(
        snapshot,
        max_elements,
        max_text_chars,
        skip_transient_and_errors,
    )
}

fn snapshot_to_tool_result(
    snapshot: &BrowserSnapshot,
    max_elements: Option<usize>,
) -> HermesToolResult {
    match serde_json::to_value(snapshot) {
        Ok(val) => {
            let text = match max_elements {
                Some(limit) => format_snapshot_inner(snapshot, limit, 12_000, false),
                None => format_snapshot_for_llm(snapshot),
            };
            HermesToolResult::ok("browser_snapshot", text, Some(val))
        }
        Err(e) => HermesToolResult::err(
            "browser_snapshot",
            format!("Failed serializing result: {e}"),
        ),
    }
}

fn redact_single_text(redactor: &SecretRedactor, raw: &str) -> String {
    let (clean, _) = redactor.redact_text(raw);
    if clean != "[REDACTED]" && looks_like_secret_value(&clean) {
        "[REDACTED]".to_string()
    } else {
        clean
    }
}

fn redact_post_action_probe(probe: &mut PostActionProbe) {
    let redactor = SecretRedactor::new();
    if !probe.url.is_empty() {
        probe.url = redact_url_for_trace(&probe.url);
    }
    for ev in &mut probe.events {
        ev.text = redact_single_text(&redactor, &ev.text);
    }
    for err in &mut probe.inline_errors {
        *err = redact_single_text(&redactor, err);
    }
    if let Some(ref mut val) = probe.active_element_value {
        *val = redact_single_text(&redactor, val);
    }
}

struct PostActionConfig {
    initial_wait_ms: u64,
    settle_budget_ms: u64,
    pending_request_cap_ms: u64,
    include_snapshot: bool,
    auto_snapshot_on_change: bool,
    max_elements: usize,
    max_text_chars: usize,
    typed_text: Option<String>,
    submit_key: Option<String>,
}

struct PostActionFeedback {
    output: String,
    structured: Value,
    url: Option<String>,
    title: Option<String>,
}

fn format_active_element_summary(probe: &PostActionProbe) -> Option<String> {
    let tag = probe
        .active_element_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let id = probe
        .active_element_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let role = probe
        .active_element_role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if tag.is_none()
        && id.is_none()
        && role.is_none()
        && probe.active_element_editable.is_none()
        && probe.document_has_focus.is_none()
    {
        return None;
    }
    let mut desc = String::new();
    desc.push('<');
    desc.push_str(tag.unwrap_or("none"));
    if let Some(el_id) = id {
        desc.push('#');
        desc.push_str(el_id);
    }
    desc.push('>');
    let mut attrs: Vec<String> = Vec::new();
    if let Some(el_role) = role {
        attrs.push(format!("role={el_role:?}"));
    }
    if let Some(editable) = probe.active_element_editable {
        attrs.push(format!("editable={editable}"));
    }
    if probe.active_element_readonly {
        attrs.push("readonly=true".to_string());
    }
    if let Some(has_focus) = probe.document_has_focus {
        attrs.push(format!("document_has_focus={has_focus}"));
    }
    if attrs.is_empty() {
        Some(desc)
    } else {
        Some(format!("{desc} ({})", attrs.join(", ")))
    }
}

fn evaluate_noop_submit_warning(
    baseline: &PreActionBaseline,
    probe: &PostActionProbe,
    submit_key: &str,
    has_merged_events: bool,
    has_merged_inline_errors: bool,
    has_active_dialog: bool,
) -> Option<String> {
    let url_changed =
        !baseline.url.is_empty() && !probe.url.is_empty() && probe.url != baseline.url;
    let overlay_changed = probe.overlay_count != baseline.overlay_count;
    let text_changed = !baseline.text_hash.is_empty()
        && !probe.text_hash.is_empty()
        && probe.text_hash != baseline.text_hash;
    let has_new_events = has_merged_events || !probe.events.is_empty();
    let has_inline_errors = has_merged_inline_errors || !probe.inline_errors.is_empty();

    if url_changed
        || text_changed
        || overlay_changed
        || has_new_events
        || has_inline_errors
        || has_active_dialog
        || probe.pending_requests > 0
    {
        return None;
    }

    let tag_lower = probe
        .active_element_tag
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_body_or_root = tag_lower.is_empty() || matches!(tag_lower.as_str(), "body" | "html");
    let doc_unfocused = probe.document_has_focus == Some(false);
    let non_editable = probe.active_element_editable == Some(false);
    let focus_desc =
        format_active_element_summary(probe).unwrap_or_else(|| "<unknown>".to_string());

    let guidance = if doc_unfocused {
        "Document did not have focus (document_has_focus=false). Pass the target control's `ref_id`/`selector` directly to `browser_press_key` or click an explicit submit/search control via `browser_click` instead of repeating bare Enter."
    } else if is_body_or_root {
        "Focus was on `<body>`/document root rather than an input or interactive control. Re-target the input by passing its `ref_id`/`selector` to `browser_press_key`, or click an explicit submit/search/autocomplete item with `browser_click`."
    } else if non_editable {
        "Focused element is non-editable. Try `browser_click` on the intended submit button or autocomplete option, or pass the editable input's `ref_id`/`selector` directly to `browser_press_key`."
    } else {
        "Do NOT repeat the exact same Enter press. Try clicking an explicit submit/search button or open dropdown suggestion via `browser_click`, or select an autocomplete item with `ArrowDown` + `Enter` / `browser_select`."
    };

    Some(format!(
        "⚠️ Key '{submit_key}' produced no observable URL/DOM/overlay/network change (active_element={focus_desc}). {guidance}"
    ))
}

async fn observe_after_browser_action(
    backend: &Arc<dyn BrowserSessionBackend>,
    action_summary: &str,
    baseline: &PreActionBaseline,
    cfg: PostActionConfig,
    mut base_structured: Value,
) -> PostActionFeedback {
    let mut probe = bot_browser::adaptive_post_action_probe_with_baseline(
        backend.as_ref(),
        baseline,
        cfg.initial_wait_ms,
        cfg.settle_budget_ms,
        cfg.pending_request_cap_ms,
    )
    .await;
    if let Some(ref mut p) = probe {
        redact_post_action_probe(p);
    }

    let url_changed = probe
        .as_ref()
        .is_some_and(|p| !baseline.url.is_empty() && !p.url.is_empty() && p.url != baseline.url);
    let overlay_changed = probe
        .as_ref()
        .is_some_and(|p| p.overlay_count != baseline.overlay_count);
    let text_changed = probe.as_ref().is_some_and(|p| {
        !baseline.text_hash.is_empty()
            && !p.text_hash.is_empty()
            && p.text_hash != baseline.text_hash
    });
    let dom_changed = text_changed || overlay_changed;
    let has_new_events = probe.as_ref().is_some_and(|p| !p.events.is_empty());
    let has_inline_errors = probe.as_ref().is_some_and(|p| !p.inline_errors.is_empty());

    let want_snapshot = cfg.include_snapshot
        || (cfg.auto_snapshot_on_change
            && (has_new_events
                || has_inline_errors
                || url_changed
                || overlay_changed
                || text_changed));

    let viewport_opts = bot_browser::SnapshotCaptureOptions::viewport();
    let mut snapshot_timed_out = false;
    let mut snapshot_opt: Option<BrowserSnapshot> = if want_snapshot {
        match tokio::time::timeout(
            std::time::Duration::from_millis(4000),
            backend.snapshot_dom_with_options(&viewport_opts),
        )
        .await
        {
            Ok(Ok(mut snap)) => {
                redact_snapshot_for_observation(&mut snap);
                Some(snap)
            }
            Err(_) => {
                snapshot_timed_out = true;
                None
            }
            Ok(Err(_)) => None,
        }
    } else {
        None
    };

    // Merge transient events from probe + snapshot (dedup by seq, keeping probe events first so
    // even a toast that disappeared before snapshot_dom is preserved!).
    let mut merged_events: Vec<BrowserTransientEvent> = Vec::new();
    let mut seen_seqs = std::collections::HashSet::new();
    if let Some(ref p) = probe {
        for ev in &p.events {
            if seen_seqs.insert(ev.seq) {
                merged_events.push(ev.clone());
            }
        }
    }
    if let Some(ref snap) = snapshot_opt {
        for ev in &snap.transient_events {
            if (baseline.seq == 0 || ev.seq > baseline.seq) && seen_seqs.insert(ev.seq) {
                merged_events.push(ev.clone());
            }
        }
    }

    let mut merged_inline_errors: Vec<String> = Vec::new();
    if let Some(ref p) = probe {
        for err in &p.inline_errors {
            if !merged_inline_errors.contains(err) {
                merged_inline_errors.push(err.clone());
            }
        }
    }
    if let Some(ref snap) = snapshot_opt {
        for err in &snap.inline_errors {
            if !merged_inline_errors.contains(err) {
                merged_inline_errors.push(err.clone());
            }
        }
    }

    let active_dialog = snapshot_opt.as_ref().and_then(|s| s.active_dialog.clone());
    let observed_url = snapshot_opt
        .as_ref()
        .map(|s| s.url.clone())
        .filter(|u| !u.is_empty())
        .or_else(|| {
            probe
                .as_ref()
                .map(|p| p.url.clone())
                .filter(|u| !u.is_empty())
        });
    let observed_title = snapshot_opt
        .as_ref()
        .map(|s| s.title.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            probe
                .as_ref()
                .map(|p| p.title.clone())
                .filter(|t| !t.is_empty())
        });

    let mut out = String::with_capacity(1024);
    out.push_str(action_summary);
    if url_changed {
        if let Some(ref u) = observed_url {
            out.push_str(&format!(" -> navigated to {u}"));
        }
    }
    out.push('\n');

    if let Some(ref p) = probe {
        if cfg.submit_key.is_some() || cfg.typed_text.is_some() {
            if let Some(focus_desc) = format_active_element_summary(p) {
                out.push_str(&format!("Active focus: {focus_desc}\n"));
            }
        }
    }

    if let Some(ref dlg) = active_dialog {
        out.push_str(&format!("⚠️ Active Browser Dialog: {dlg}\n"));
    }
    if !merged_events.is_empty() {
        out.push_str(&format_transient_events_block(
            &merged_events,
            "⚡ Transient / Alert Messages (captured after action):",
        ));
    }
    if !merged_inline_errors.is_empty() {
        out.push_str("⚠️ Inline Validation Errors:\n");
        for err in &merged_inline_errors {
            out.push_str(&format!("- {err}\n"));
        }
    }

    // For browser_type, detect readonly inputs or ignored typing immediately!
    let mut input_warning: Option<String> = None;
    if let (Some(expected_text), Some(p)) = (&cfg.typed_text, &probe) {
        if p.active_element_readonly {
            input_warning = Some(format!(
                "⚠️ Active element (<{}>) is READONLY (current value={:?}). If this is a dropdown/combobox, use browser_select instead of browser_type.",
                p.active_element_tag.as_deref().unwrap_or("input"),
                p.active_element_value.as_deref().unwrap_or("")
            ));
        } else if let Some(ref cur_val) = p.active_element_value {
            if !expected_text.is_empty()
                && cur_val != expected_text
                && !cur_val.contains(expected_text.as_str())
                && !looks_like_secret_value(expected_text)
            {
                input_warning = Some(format!(
                    "⚠️ Field value after typing is {:?} (expected {:?}). Verify formatting or use browser_select if this is a selector.",
                    cur_val, expected_text
                ));
            }
        }
    }
    if let Some(ref warn) = input_warning {
        out.push_str(warn);
        out.push('\n');
    }

    // For Enter / submit actions, warn explicitly when zero observable change occurred so the model
    // never misreads a silent no-op Enter as success and loops indefinitely.
    let noop_submit_warning = match (&cfg.submit_key, &probe) {
        (Some(submit_key), Some(p)) => evaluate_noop_submit_warning(
            baseline,
            p,
            submit_key,
            !merged_events.is_empty(),
            !merged_inline_errors.is_empty(),
            active_dialog.is_some(),
        ),
        _ => None,
    };
    if let Some(ref warn) = noop_submit_warning {
        out.push_str(warn);
        out.push('\n');
    }

    if let Some(ref mut snap) = snapshot_opt {
        out.push('\n');
        out.push_str(&format_snapshot_compact_for_llm(
            snap,
            cfg.max_elements,
            cfg.max_text_chars,
            true,
        ));
    } else {
        if snapshot_timed_out {
            out.push_str("⚠️ Post-action DOM snapshot timed out (>4s); the page may still be loading or rendering — call `browser_snapshot` or `browser_health` if needed.\n");
        }
        if let Some(ref p) = probe {
            if !p.url.is_empty() {
                out.push_str(&format!("URL: {}\n", p.url));
            }
            if let Some(ref val) = p.active_element_value {
                if cfg.typed_text.is_some() && input_warning.is_none() {
                    out.push_str(&format!("Active input value: {:?}\n", val));
                }
            }
            if p.pending_requests > 0 {
                out.push_str(&format!(
                    "Pending network requests: {}\n",
                    p.pending_requests
                ));
            }
        }
    }

    if let Value::Object(ref mut map) = base_structured {
        map.insert("url_changed".to_string(), json!(url_changed));
        map.insert("dom_changed".to_string(), json!(dom_changed));
        if snapshot_timed_out {
            map.insert("snapshot_timed_out".to_string(), json!(true));
        }
        if let Some(ref p) = probe {
            map.insert("active_element_tag".to_string(), json!(p.active_element_tag));
            map.insert("document_has_focus".to_string(), json!(p.document_has_focus));
            if let Some(ref id) = p.active_element_id {
                map.insert("active_element_id".to_string(), json!(id));
            }
            if let Some(ref role) = p.active_element_role {
                map.insert("active_element_role".to_string(), json!(role));
            }
            if let Some(editable) = p.active_element_editable {
                map.insert("active_element_editable".to_string(), json!(editable));
            }
        }
        if !merged_events.is_empty() {
            if let Ok(ev_json) = serde_json::to_value(&merged_events) {
                map.insert("transient_events".to_string(), ev_json);
            }
        }
        if !merged_inline_errors.is_empty() {
            map.insert("inline_errors".to_string(), json!(merged_inline_errors));
        }
        if let Some(ref dlg) = active_dialog {
            map.insert("active_dialog".to_string(), json!(dlg));
        }
        if let Some(ref warn) = input_warning {
            map.insert("input_warning".to_string(), json!(warn));
        }
        if let Some(ref warn) = noop_submit_warning {
            map.insert("noop_submit".to_string(), json!(true));
            map.insert("noop_warning".to_string(), json!(warn));
        }
        if let Some(ref u) = observed_url {
            if !map.contains_key("url") {
                map.insert("url".to_string(), json!(u));
            }
        }
        if let Some(ref t) = observed_title {
            if !map.contains_key("title") {
                map.insert("title".to_string(), json!(t));
            }
        }
        if let Some(ref snap) = snapshot_opt {
            map.insert(
                "snapshot_element_count".to_string(),
                json!(snap.interactive_elements.len()),
            );
        }
    }

    PostActionFeedback {
        output: out.trim_end().to_string(),
        structured: base_structured,
        url: observed_url,
        title: observed_title,
    }
}

fn normalize_selector_for_sensitivity(selector: &str) -> String {
    let chars: Vec<char> = selector.chars().collect();
    let mut out = String::with_capacity(selector.len() + 8);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '-' {
            out.push('_');
            continue;
        }
        if ch.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_is_lower)
            {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn is_sensitive_selector_str(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    let normalized = normalize_selector_for_sensitivity(selector);
    const MARKERS: &[&str] = &[
        "password",
        "passwd",
        "passcode",
        "pwd",
        "one-time-code",
        "one_time_code",
        "totp",
        "secret",
        "api_key",
        "apikey",
        "auth_token",
        "access_token",
        "refresh_token",
        "id_token",
        "oauth_token",
        "bearer_token",
        "session_id",
        "ct0",
    ];
    MARKERS
        .iter()
        .any(|m| lower.contains(m) || normalized.contains(m))
        || [lower.as_str(), normalized.as_str()].into_iter().any(|s| {
            s.split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| matches!(tok, "otp" | "token" | "pin" | "bearer" | "cookie"))
        })
}

fn is_sensitive_locator(locator: &SemanticLocator, raw_selector: Option<&str>) -> bool {
    locator.is_sensitive_hint()
        || raw_selector.is_some_and(is_sensitive_selector_str)
        || [
            locator.css_selector.as_deref(),
            locator.name_attr.as_deref(),
            locator.test_id.as_deref(),
            locator.aria_label.as_deref(),
            locator.text_anchor.as_deref(),
            locator.role.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(is_sensitive_selector_str)
}

fn should_enforce_origin_policy(ctx: &HermesToolContext) -> bool {
    ctx.browser_subagent_session_id.is_some()
        || ctx
            .browser_sessions
            .as_ref()
            .is_some_and(|reg| reg.is_origin_policy_explicit())
}

fn collect_session_allowed_origins(
    ctx: &HermesToolContext,
    sess: Option<&BrowserAutomationSession>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ref set_lock) = ctx.browser_session_allowed_origins {
        if let Ok(guard) = set_lock.read() {
            out.extend(guard.iter().cloned());
        }
    }
    if let Some(s) = sess {
        for origin in s.session_allowed_origins() {
            if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&origin)) {
                out.push(origin);
            }
        }
        if let Some(orch) = resolve_orchestrator_for_session(ctx, s) {
            for origin in orch.session_allowed_origins(s.session_id()) {
                if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&origin)) {
                    out.push(origin);
                }
            }
        }
    }
    out
}

fn record_session_allowed_origin(
    ctx: &HermesToolContext,
    sess: Option<&BrowserAutomationSession>,
    origin: &str,
) {
    if let Some(ref set_lock) = ctx.browser_session_allowed_origins {
        if let Ok(mut guard) = set_lock.write() {
            guard.insert(origin.to_string());
        }
    }
    if let Some(s) = sess {
        s.allow_session_origin(origin);
        if let Some(orch) = resolve_orchestrator_for_session(ctx, s) {
            orch.allow_session_origin(s.session_id(), origin);
        }
    }
}

/// Shared handler translating a `browser_policy::OriginDecision` into `Ok(())`, a recorded policy
/// denial error, or an interactive `OriginApprovalGate::request_and_wait` prompt.
async fn resolve_origin_decision_via_gate(
    tool_name: &str,
    url: &str,
    decision: OriginDecision,
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
) -> Result<(), String> {
    let Some(ref registry) = ctx.browser_sessions else {
        return Ok(());
    };
    match decision {
        OriginDecision::Allow { .. } => Ok(()),
        OriginDecision::Deny { code, reason } => {
            let code_str = origin_deny_code_str(code);
            let origin_opt = NormalizedOrigin::parse(url)
                .ok()
                .map(|o| o.as_str().to_string());
            if let Some(ref facts) = ctx.browser_host_facts {
                facts.record_blocked_origin(url, origin_opt, code_str, &reason);
            }
            Err(format!(
                "Origin policy denied navigation ({code_str}): {reason}"
            ))
        }
        OriginDecision::NeedsApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            let orch = resolve_orchestrator_for_session(ctx, sess);
            let gate = registry.origin_approval_gate();
            let (_approval_id, decision) = gate
                .request_and_wait(
                    sess,
                    ctx.browser_subagent_session_id.clone(),
                    origin.clone(),
                    host.clone(),
                    is_loopback,
                    display_warning,
                    orch,
                    ctx.browser_parent_event_tx.as_ref(),
                    Some(&ctx.cancellation),
                )
                .await
                .map_err(|e| format!("{tool_name} domain approval cancelled: {e}"))?;
            match decision {
                OriginApprovalDecision::AllowOnce => {
                    record_session_allowed_origin(ctx, Some(sess), &origin);
                    Ok(())
                }
                OriginApprovalDecision::AllowAlways => {
                    let rule = super::browser_session::canonical_allow_always_rule_for(
                        &origin,
                        &host,
                        is_loopback,
                    );
                    registry.allow_origin_permanently(&rule);
                    record_session_allowed_origin(ctx, Some(sess), &origin);
                    Ok(())
                }
                OriginApprovalDecision::Deny { note } => {
                    if let Some(ref facts) = ctx.browser_host_facts {
                        facts.record_user_denied_origin(&origin, &host, note.clone());
                    }
                    let note_part = note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|n| format!(" (user note: {n})"))
                        .unwrap_or_default();
                    Err(format!(
                        "User denied access to domain '{host}' ({origin}){note_part}. Do NOT retry or bypass this domain."
                    ))
                }
            }
        }
    }
}

/// Seeds `session_allowed_origins` with an already-open user tab's current public `http(s)` origin
/// (strictly ONLY when `evaluate_origin_policy` returns `NeedsApproval`, never overriding `Deny`,
/// blocklists, or SSRF/loopback rules).
fn maybe_seed_open_user_tab_origin(
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
    live_tab_url: &str,
) {
    let trimmed = live_tab_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return;
    }
    let Some(ref registry) = ctx.browser_sessions else {
        return;
    };
    if registry.tab_origin(sess.session_id()) != PageOrigin::Unknown {
        return;
    }
    let policy = registry.origin_policy();
    let session_allows = collect_session_allowed_origins(ctx, Some(sess));
    if let OriginDecision::NeedsApproval { origin, .. } =
        evaluate_origin_policy(trimmed, &policy, &session_allows)
    {
        record_session_allowed_origin(ctx, Some(sess), &origin);
    }
}

/// Evaluates `OriginPolicyConfig` for `url`.
/// - On `Deny`, records the block in `HostFactsCollector` and returns an error.
/// - On `NeedsApproval`, suspends on `OriginApprovalGate` (`tokio::sync::Notify`) until user
///   resolution (`AllowOnce` / `AllowAlways` / `Deny`), recording denials in `HostFactsCollector`.
async fn enforce_origin_policy_and_approval(
    tool_name: &str,
    url: &str,
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
) -> Result<(), String> {
    if !should_enforce_origin_policy(ctx) {
        return Ok(());
    }
    let Some(ref registry) = ctx.browser_sessions else {
        return Ok(());
    };
    let policy = registry.origin_policy();
    let session_allows = collect_session_allowed_origins(ctx, Some(sess));
    let decision = evaluate_origin_policy(url, &policy, &session_allows);
    resolve_origin_decision_via_gate(tool_name, url, decision, ctx, sess).await
}

/// Evaluates `OriginPolicyConfig` for a download target or download redirect triggered from
/// `source_origin_url`, delegating companion asset/download host authorization to
/// `browser_policy::evaluate_download_origin_policy` while strictly preserving blocklist, SSRF,
/// DNS-rebinding, and `OriginApprovalGate` checks.
async fn enforce_download_origin_policy_and_approval(
    tool_name: &str,
    target_url: &str,
    source_origin_url: Option<&str>,
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
) -> Result<(), String> {
    if !should_enforce_origin_policy(ctx) {
        return Ok(());
    }
    let Some(ref registry) = ctx.browser_sessions else {
        return Ok(());
    };
    if let Some(src) = source_origin_url {
        maybe_seed_open_user_tab_origin(ctx, sess, src);
    }
    let policy = registry.origin_policy();
    let session_allows = collect_session_allowed_origins(ctx, Some(sess));
    let decision =
        evaluate_download_origin_policy(target_url, source_origin_url, &policy, &session_allows);
    resolve_origin_decision_via_gate(tool_name, target_url, decision, ctx, sess).await
}

/// If a backend call returned `BotBrowserError::OriginApprovalRequired`, routes that origin
/// through `OriginApprovalGate::request_and_wait` (syncing any granted allowance to the session
/// and backend) so the caller can retry seamlessly instead of failing unprompted.
///
/// Returns `Ok(true)` if the error WAS `OriginApprovalRequired` and the user approved access
/// (caller should retry the operation once), `Ok(false)` if `err` was a different error, or
/// `Err(msg)` if the user denied/cancelled approval.
async fn try_approve_backend_origin_error(
    tool_name: &str,
    err: &BotBrowserError,
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
) -> Result<bool, String> {
    let BotBrowserError::OriginApprovalRequired {
        origin,
        host,
        is_loopback,
        display_warning,
    } = err
    else {
        return Ok(false);
    };
    if !should_enforce_origin_policy(ctx) {
        record_session_allowed_origin(ctx, Some(sess), origin);
        return Ok(true);
    }
    let decision = OriginDecision::NeedsApproval {
        origin: origin.clone(),
        host: host.clone(),
        is_loopback: *is_loopback,
        display_warning: display_warning.clone(),
    };
    resolve_origin_decision_via_gate(tool_name, origin, decision, ctx, sess).await?;
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectedPageGuardMode {
    /// Read-only inspection (`browser_snapshot`, `browser_scroll`, `browser_wait_for`,
    /// `browser_screenshot`) or immediate post-takeover resume (`takeover_resume`):
    /// still enforces cross-origin `uploads/` cleanup, post-redirect origin/SSRF checks, and
    /// `HostFactsCollector` sync, NEVER pops up a blocking takeover modal or discards the read,
    /// and attaches a non-blocking host advisory notice if protected-page signals are present.
    ObserveOnly,
    /// Page navigation (`browser_navigate`, `back`, `forward`, `reload`):
    /// hard-suspends on `PaymentRequired` and `CaptchaChallenge`; on `AuthRequired` returns a
    /// non-blocking advisory notice so diagnostic/read-only navigation never forces an unsolicited
    /// login modal, while directing the agent to call `browser_request_takeover` if the user's
    /// task actually requires signing in.
    Navigation,
    /// Page-mutating interaction (`browser_click`, `browser_type`, `browser_press_key`,
    /// `browser_select_option`, `browser_upload_file`):
    /// hard-suspends on all protected pages (`PaymentRequired`, `CaptchaChallenge`, `AuthRequired`).
    EnforceAll,
}

enum PostActionHostOutcome {
    Clean,
    AdvisoryNotice(String),
    TakeoverResumed(String),
}

fn should_suspend_for_protected_reason(
    mode: ProtectedPageGuardMode,
    reason: &TakeoverReason,
) -> bool {
    match mode {
        ProtectedPageGuardMode::ObserveOnly => false,
        ProtectedPageGuardMode::Navigation => matches!(
            reason,
            TakeoverReason::Payment { .. } | TakeoverReason::Captcha { .. }
        ),
        ProtectedPageGuardMode::EnforceAll => true,
    }
}

fn format_protected_page_advisory_notice(reason: &TakeoverReason) -> String {
    match reason {
        TakeoverReason::Login { origin, signal, .. } => format!(
            "[Host notice: AUTH_REQUIRED detected on {origin} ({signal}). Read-only inspection succeeded without blocking; do NOT type credentials or attempt to sign in. Call browser_request_takeover ONLY if the user's task actually requires logging in; if the user only asked to inspect or diagnose the page, report what you observe directly.]"
        ),
        TakeoverReason::Payment { origin, signal } => format!(
            "[Host notice: PAYMENT_REQUIRED detected on {origin} ({signal}). Read-only inspection succeeded; do NOT click pay/confirm or enter payment details — human takeover is mandatory for any payment action.]"
        ),
        TakeoverReason::Captcha { origin, signal } => format!(
            "[Host notice: CAPTCHA_CHALLENGE detected on {origin} ({signal}). Read-only inspection succeeded; do NOT attempt to solve or bypass the CAPTCHA — call browser_request_takeover if the user needs to complete it.]"
        ),
        TakeoverReason::SensitiveAction {
            origin,
            description,
        } => format!(
            "[Host notice: SENSITIVE_ACTION detected on {origin} ({description}). Read-only inspection succeeded; call browser_request_takeover before performing sensitive actions.]"
        ),
        TakeoverReason::UserAssist {
            origin,
            description,
        } => format!(
            "[Host notice: USER_ASSIST requested on {origin} ({description}).]"
        ),
        TakeoverReason::DomainApproval { origin, host, .. } => {
            format!("[Host notice: DOMAIN_APPROVAL noted for {host} ({origin}).]")
        }
    }
}

fn resolve_vault_available_for_origin(
    ctx: &HermesToolContext,
    sess: &Arc<BrowserAutomationSession>,
    true_origin: Option<&str>,
) -> bool {
    resolve_orchestrator_for_session(ctx, sess)
        .and_then(|orch| {
            true_origin.and_then(|o| {
                NormalizedOrigin::parse(o).ok().and_then(|norm| {
                    orch.vault()
                        .list_for_origin(norm.as_str())
                        .ok()
                        .map(|items| !items.is_empty())
                })
            })
        })
        .unwrap_or(false)
}

async fn execute_protected_page_takeover(
    tool_name: &str,
    sess: &Arc<BrowserAutomationSession>,
    ctx: &HermesToolContext,
    reason: TakeoverReason,
    live_url: String,
    live_title: String,
    true_origin: Option<String>,
) -> Result<String, String> {
    let backend = sess.backend();
    let code = reason.code();
    let desc = match &reason {
        TakeoverReason::Payment { origin, signal } => format!(
            "PAYMENT_REQUIRED: Mandatory human takeover for payment/checkout page on {origin} ({signal})"
        ),
        TakeoverReason::Captcha { origin, signal } => format!(
            "CAPTCHA_CHALLENGE: Mandatory human takeover for anti-bot/CAPTCHA challenge on {origin} ({signal}). Do NOT attempt to bypass."
        ),
        TakeoverReason::Login { origin, signal, .. } => format!(
            "AUTH_REQUIRED: Mandatory human takeover for authentication/login page on {origin} ({signal})"
        ),
        TakeoverReason::SensitiveAction {
            origin,
            description,
        } => format!("SENSITIVE_ACTION: Mandatory human takeover on {origin}: {description}"),
        TakeoverReason::UserAssist {
            origin,
            description,
        } => format!("USER_ASSIST: Assistant requested user help on {origin}: {description}"),
        TakeoverReason::DomainApproval { origin, host, .. } => {
            format!("DOMAIN_APPROVAL: Approval required for {host} ({origin})")
        }
    };

    if let Some(ref facts) = ctx.browser_host_facts {
        facts.record_takeover(reason.clone());
    }
    if let Some(ref ptx) = ctx.browser_parent_event_tx {
        let _ = ptx
            .send(HermesEvent::BrowserTakeoverRequired {
                subagent_session_id: ctx.browser_subagent_session_id.clone(),
                browser_session_id: sess.session_id().to_string(),
                reason: reason.clone(),
            })
            .await;
    }
    emit_session_live_frame_with_title(
        sess,
        Some(&live_url),
        Some(&live_title),
        &format!("需人工接管 · {code}"),
        true,
        Some(desc.clone()),
        None,
    )
    .await;

    let outcome = sess
        .request_structured_takeover_and_wait(&desc, Some(reason), true, true)
        .await
        .map_err(|e| format!("{code}: {e}"))?;

    let resumed_url = outcome.current_url.clone().unwrap_or(live_url);
    let resumed_title = outcome.page_title.clone().unwrap_or(live_title);
    let resumed_origin = NormalizedOrigin::parse(&resumed_url)
        .ok()
        .map(|o| o.as_str().to_string());
    let origin_changed_in_takeover = resumed_origin != true_origin;
    if let (Some(sandbox), Some(orig)) = (ctx.browser_sandbox.as_ref(), resumed_origin.as_deref()) {
        if let Ok(cleanup) = sandbox.on_origin_changed(orig) {
            if cleanup.removed_files > 0 {
                if let Some(ref facts) = ctx.browser_host_facts {
                    facts.record_uploads_cleaned(cleanup.removed_files);
                }
            }
        }
    }
    if origin_changed_in_takeover
        && should_enforce_origin_policy(ctx)
        && !resumed_url.is_empty()
        && !resumed_url.eq_ignore_ascii_case("about:blank")
    {
        if let Err(err) =
            enforce_origin_policy_and_approval(tool_name, &resumed_url, ctx, sess).await
        {
            if let Some(ref sandbox) = ctx.browser_sandbox {
                if let Ok(cleanup) = sandbox.clear_uploads() {
                    if cleanup.removed_files > 0 {
                        if let Some(ref facts) = ctx.browser_host_facts {
                            facts.record_uploads_cleaned(cleanup.removed_files);
                        }
                    }
                }
            }
            let _ = backend.navigate("about:blank").await;
            return Err(err);
        }
    }
    if let Some(ref facts) = ctx.browser_host_facts {
        if let Some(ref orig) = resumed_origin {
            if origin_changed_in_takeover {
                facts.record_navigation_observation(
                    "takeover_resume",
                    orig.clone(),
                    &resumed_url,
                    Some(&resumed_title),
                );
            } else {
                facts.update_current_page(&resumed_url, Some(orig.clone()), &resumed_title);
            }
        } else {
            facts.update_current_page(&resumed_url, None, &resumed_title);
        }
    }
    let fresh_snapshot = match outcome.snapshot {
        Some(mut snap) => {
            redact_snapshot_for_observation(&mut snap);
            Some(snap)
        }
        None => tokio::time::timeout(std::time::Duration::from_secs(4), backend.snapshot_dom())
            .await
            .ok()
            .and_then(Result::ok)
            .map(|mut snap| {
                redact_snapshot_for_observation(&mut snap);
                snap
            }),
    };
    if let Some(snap) = fresh_snapshot {
        let rendered = format_snapshot_compact_for_llm(&snap, 80, 2000, false);
        return Ok(format!(
            "[Host takeover completed ({code}) — refreshed live page]\n{rendered}"
        ));
    }
    Ok(format!(
        "[Host takeover completed ({code}) — refreshed live page]\nURL: {}\nTitle: {}",
        redact_url_for_trace(&resumed_url),
        resumed_title,
    ))
}

/// Pre-action guard executed before page-mutating browser tools (`click`, `type`, `press_key`,
/// `select_option`, `upload_file`). Hard-suspends BEFORE the mutation reaches the page if the
/// current page is a `PaymentRequired` (`PAYMENT_REQUIRED`) or `CaptchaChallenge`
/// (`CAPTCHA_CHALLENGE`) page.
///
/// `AuthRequired` is not pre-blocked before `click` so the user/agent can still dismiss login
/// popups when viewing public content; credential typing is already refused pre-action by
/// `is_sensitive_locator`, and post-action `ProtectedPageGuardMode::EnforceAll` still suspends
/// if mutating interaction remains on an auth wall.
async fn pre_action_block_payment_or_captcha(
    tool_name: &str,
    sess: &Arc<BrowserAutomationSession>,
    ctx: &HermesToolContext,
) -> Result<Option<String>, String> {
    if !should_enforce_origin_policy(ctx) {
        return Ok(None);
    }
    let backend = sess.backend();
    let live_url = tokio::time::timeout(std::time::Duration::from_secs(3), backend.current_url())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    if live_url.is_empty() || live_url.eq_ignore_ascii_case("about:blank") {
        return Ok(None);
    }
    let signals_opt = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        backend.inspect_page_protection_signals(),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let Some(signals) = signals_opt else {
        return Ok(None);
    };
    let true_origin = NormalizedOrigin::parse(&live_url)
        .ok()
        .map(|o| o.as_str().to_string());
    let Some(reason) = signals.detect_takeover_reason(false) else {
        return Ok(None);
    };
    if !matches!(
        reason,
        TakeoverReason::Payment { .. } | TakeoverReason::Captcha { .. }
    ) {
        return Ok(None);
    }
    let live_title = tokio::time::timeout(std::time::Duration::from_secs(3), backend.page_title())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let resumed = execute_protected_page_takeover(
        tool_name,
        sess,
        ctx,
        reason,
        live_url,
        live_title,
        true_origin,
    )
    .await?;
    Ok(Some(resumed))
}

/// Host-enforced post-action verification executed after browser tools:
/// 1. Automatically wipes `uploads/` whenever the authoritative origin changes cross-origin.
/// 2. Re-verifies authoritative final URL/Origin against `OriginPolicyConfig` on navigation or
///    cross-origin redirect (catches redirects / SSRF).
/// 3. Records authoritative navigation/page facts into `HostFactsCollector`.
/// 4. Evaluates `classify_protected_page` / `detect_takeover_reason` according to `guard_mode`:
///    - `ObserveOnly`: never blocks read-only observations or takeover resumes; attaches a
///      non-blocking host advisory notice if protected-page signals are present.
///    - `Navigation`: hard-suspends on Payment/CAPTCHA; returns a non-blocking advisory notice
///      on Auth/Login so inspecting a page never forces an unsolicited login popup.
///    - `EnforceAll`: hard-suspends on Payment/CAPTCHA/Login after page-mutating actions.
#[allow(clippy::too_many_arguments)]
async fn post_action_host_enforce_and_record(
    tool_name: &str,
    action_label: &str,
    is_navigation: bool,
    guard_mode: ProtectedPageGuardMode,
    pre_collected_signals: Option<PageProtectionSignals>,
    sess: &Arc<BrowserAutomationSession>,
    ctx: &HermesToolContext,
    observed_url: Option<&str>,
    observed_title: Option<&str>,
) -> Result<PostActionHostOutcome, String> {
    let backend = sess.backend();
    let live_url = tokio::time::timeout(std::time::Duration::from_secs(3), backend.current_url())
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|u| !u.trim().is_empty())
        .or_else(|| {
            observed_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_default();
    let live_title = tokio::time::timeout(std::time::Duration::from_secs(3), backend.page_title())
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|t| !t.trim().is_empty())
        .or_else(|| observed_title.map(ToString::to_string))
        .unwrap_or_default();

    let true_origin = NormalizedOrigin::parse(&live_url)
        .ok()
        .map(|o| o.as_str().to_string());

    // 1. Cross-origin upload wipe BEFORE inspecting redirected content so staged files never linger.
    let mut origin_changed_cross_site = false;
    if let (Some(sandbox), Some(orig)) = (ctx.browser_sandbox.as_ref(), true_origin.as_deref()) {
        if let Ok(cleanup) = sandbox.on_origin_changed(orig) {
            origin_changed_cross_site = cleanup.origin_changed;
            if cleanup.removed_files > 0 {
                if let Some(ref facts) = ctx.browser_host_facts {
                    facts.record_uploads_cleaned(cleanup.removed_files);
                }
            }
        }
    }

    // 2. Post-navigation / redirect secondary SSRF + origin policy check.
    if !live_url.is_empty()
        && !live_url.eq_ignore_ascii_case("about:blank")
        && (is_navigation || origin_changed_cross_site)
    {
        if let Err(err) = validate_browser_navigation_url(&live_url, ctx).await {
            if let Some(ref sandbox) = ctx.browser_sandbox {
                if let Ok(cleanup) = sandbox.clear_uploads() {
                    if cleanup.removed_files > 0 {
                        if let Some(ref facts) = ctx.browser_host_facts {
                            facts.record_uploads_cleaned(cleanup.removed_files);
                        }
                    }
                }
            }
            let _ = backend.navigate("about:blank").await;
            return Err(err);
        }
        if should_enforce_origin_policy(ctx) {
            if let Err(err) =
                enforce_origin_policy_and_approval(tool_name, &live_url, ctx, sess).await
            {
                if let Some(ref sandbox) = ctx.browser_sandbox {
                    if let Ok(cleanup) = sandbox.clear_uploads() {
                        if cleanup.removed_files > 0 {
                            if let Some(ref facts) = ctx.browser_host_facts {
                                facts.record_uploads_cleaned(cleanup.removed_files);
                            }
                        }
                    }
                }
                // On user-visible tabs, prefer navigating back to the previously approved page
                // rather than nuking the user's tab to `about:blank`; fall back to `about:blank`
                // whenever `go_back()` fails or does not land on an already-allowed origin.
                let mut safely_reverted = false;
                if ctx.browser_subagent_session_id.is_none() {
                    if let Ok(Ok(_)) = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        backend.go_back(),
                    )
                    .await
                    {
                        if let Ok(Ok(prev_url)) = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            backend.current_url(),
                        )
                        .await
                        {
                            let trimmed_prev = prev_url.trim();
                            if !trimmed_prev.is_empty()
                                && trimmed_prev != live_url
                                && ctx.browser_sessions.as_ref().is_some_and(|reg| {
                                    let pol = reg.origin_policy();
                                    let allows = collect_session_allowed_origins(ctx, Some(sess));
                                    matches!(
                                        evaluate_origin_policy(trimmed_prev, &pol, &allows),
                                        OriginDecision::Allow { .. }
                                    )
                                })
                            {
                                safely_reverted = true;
                            }
                        }
                    }
                }
                if !safely_reverted {
                    let _ = backend.navigate("about:blank").await;
                }
                return Err(err);
            }
        }
    }

    // 3. Record authoritative observation in HostFactsCollector.
    if let Some(ref facts) = ctx.browser_host_facts {
        if let Some(ref orig) = true_origin {
            if is_navigation || origin_changed_cross_site {
                facts.record_navigation_observation(
                    action_label,
                    orig.clone(),
                    &live_url,
                    Some(&live_title),
                );
            } else {
                facts.update_current_page(&live_url, Some(orig.clone()), &live_title);
            }
        } else if !live_url.is_empty() {
            facts.update_current_page(&live_url, None, &live_title);
        }
    }

    // 4. Protected-page takeover / advisory guard (Payment / Captcha / Login).
    if should_enforce_origin_policy(ctx)
        && !live_url.is_empty()
        && !live_url.eq_ignore_ascii_case("about:blank")
    {
        let mut signals_opt = if let Some(mut pre) = pre_collected_signals {
            if !live_url.is_empty() {
                pre.url = live_url.clone();
            }
            if let Some(ref orig) = true_origin {
                pre.origin = orig.clone();
            }
            if !live_title.is_empty() && pre.title.trim().is_empty() {
                pre.title = live_title.clone();
            }
            Some(pre)
        } else {
            tokio::time::timeout(
                std::time::Duration::from_secs(4),
                backend.inspect_page_protection_signals(),
            )
            .await
            .ok()
            .and_then(Result::ok)
        };

        if let Some(signals) = signals_opt.take() {
            let vault_available =
                resolve_vault_available_for_origin(ctx, sess, true_origin.as_deref());
            if let Some(reason) = signals.detect_takeover_reason(vault_available) {
                if !should_suspend_for_protected_reason(guard_mode, &reason) {
                    return Ok(PostActionHostOutcome::AdvisoryNotice(
                        format_protected_page_advisory_notice(&reason),
                    ));
                }
                let resumed = execute_protected_page_takeover(
                    tool_name,
                    sess,
                    ctx,
                    reason,
                    live_url,
                    live_title,
                    true_origin,
                )
                .await?;
                return Ok(PostActionHostOutcome::TakeoverResumed(resumed));
            }
        }
    }

    Ok(PostActionHostOutcome::Clean)
}

async fn tool_browser_navigate(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let nav_action = args
        .get("action")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "goto".to_string());
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if matches!(nav_action.as_str(), "back" | "forward" | "reload") {
        if ctx.browser_sessions.is_some() {
            let acquired =
                match resolve_and_lock_session("browser_navigate", &args, ctx, None).await {
                    Ok(a) => a,
                    Err(err_res) => return err_res,
                };
            let sess = acquired.session();
            let gate_info = match sess.prepare_step("browser_navigate", None, None).await {
                Ok(g) => g,
                Err(e) => return HermesToolResult::err("browser_navigate", e.to_string()),
            };
            let backend = sess.backend();
            let baseline = capture_pre_action_baseline(backend.as_ref()).await;
            let start = Instant::now();
            let op_res = match nav_action.as_str() {
                "back" => backend.go_back().await,
                "forward" => backend.go_forward().await,
                "reload" => backend.reload().await,
                _ => unreachable!(),
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            return match op_res {
                Ok(()) => {
                    let fb = observe_after_browser_action(
                        &backend,
                        &format!(
                            "Performed browser_navigate action '{nav_action}' ({elapsed_ms}ms)"
                        ),
                        &baseline,
                        PostActionConfig {
                            initial_wait_ms: 80,
                            settle_budget_ms: 400,
                            pending_request_cap_ms: 900,
                            include_snapshot,
                            auto_snapshot_on_change: true,
                            max_elements: 100,
                            max_text_chars: 2400,
                            typed_text: None,
                        submit_key: None,
                        },
                        json!({ "ok": true, "action": nav_action, "duration_ms": elapsed_ms }),
                    )
                    .await;
                    let final_url = fb.url.clone().unwrap_or_default();
                    sess.emit_step_completed(
                        gate_info.step_index,
                        "browser_navigate",
                        elapsed_ms,
                        None,
                        (!final_url.is_empty()).then_some(final_url.clone()),
                    );
                    emit_session_live_frame_with_title(
                        sess,
                        (!final_url.is_empty()).then_some(final_url.as_str()),
                        fb.title.as_deref(),
                        "运行中 · 已切换页面",
                        false,
                        None,
                        None,
                    )
                    .await;
                    let mut final_output = fb.output;
                    match post_action_host_enforce_and_record(
                        "browser_navigate",
                        &nav_action,
                        true,
                        ProtectedPageGuardMode::Navigation,
                        None,
                        sess,
                        ctx,
                        (!final_url.is_empty()).then_some(final_url.as_str()),
                        fb.title.as_deref(),
                    )
                    .await
                    {
                        Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                            final_output = resumed_snapshot;
                        }
                        Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                            final_output = format!("{final_output}\n\n{note}");
                        }
                        Ok(PostActionHostOutcome::Clean) => {}
                        Err(err) => {
                            return HermesToolResult::err("browser_navigate", err);
                        }
                    }
                    attach_resumed_context(
                        HermesToolResult::ok("browser_navigate", final_output, Some(fb.structured)),
                        &gate_info,
                    )
                }
                Err(e) => {
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_navigate",
                        elapsed_ms,
                        e.to_string(),
                    );
                    HermesToolResult::err("browser_navigate", e.to_string())
                }
            };
        }
        let backend = match resolve_fallback_backend("browser_navigate", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        let op_res = match nav_action.as_str() {
            "back" => backend.go_back().await,
            "forward" => backend.go_forward().await,
            "reload" => backend.reload().await,
            _ => unreachable!(),
        };
        return match op_res {
            Ok(()) => HermesToolResult::ok(
                "browser_navigate",
                format!("Performed browser_navigate action '{nav_action}'"),
                Some(json!({ "ok": true, "action": nav_action })),
            ),
            Err(e) => HermesToolResult::err("browser_navigate", e.to_string()),
        };
    }

    let Some(url) = args
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("browser_navigate", "Missing required 'url'");
    };
    let origin = match validate_browser_navigation_url(url, ctx).await {
        Ok(o) => o,
        Err(err) => return HermesToolResult::err("browser_navigate", err),
    };

    if ctx.browser_sessions.is_some() {
        let acquired =
            match resolve_and_lock_session("browser_navigate", &args, ctx, Some(&origin)).await {
                Ok(a) => a,
                Err(err_res) => return err_res,
            };
        let sess = acquired.session();
        // Do NOT broadcast the unapproved target URL in `StepStarted` before domain approval
        // completes; otherwise Desktop UI listeners can mirror/load the unapproved URL before the
        // user clicks Allow.
        let gate_info = match sess.prepare_step("browser_navigate", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_navigate", e.to_string()),
        };

        if let Err(err) =
            enforce_origin_policy_and_approval("browser_navigate", url, ctx, sess).await
        {
            sess.emit_step_failed(gate_info.step_index, "browser_navigate", 0, &err);
            return HermesToolResult::err("browser_navigate", err);
        }

        if sess.auto_pause_on_sensitive_origin() && origin.is_high_sensitivity() {
            if let Err(e) = sess
                .request_takeover_and_wait(
                    "High-sensitivity origin navigation requires user confirmation or takeover",
                    true,
                    true,
                )
                .await
            {
                sess.emit_step_failed(gate_info.step_index, "browser_navigate", 0, e.to_string());
                return HermesToolResult::err("browser_navigate", e.to_string());
            }
        }

        sess.emit_action_status(format!("Opening {}", origin.host()), None, None);
        let start = Instant::now();
        let mut nav_res: Result<(String, Option<Value>), BotBrowserError> = match sess.source() {
            SessionBackendSource::Orchestrator { orchestrator, .. } => orchestrator
                .browser_navigate(sess.session_id(), url)
                .await
                .map(|r| (r.url.clone(), serde_json::to_value(&r).ok())),
            SessionBackendSource::Registered(backend) => backend
                .navigate(url)
                .await
                .map(|r| (r.url.clone(), serde_json::to_value(&r).ok())),
        };
        if let Err(ref err) = nav_res {
            match try_approve_backend_origin_error("browser_navigate", err, ctx, sess).await {
                Ok(true) => {
                    nav_res = match sess.source() {
                        SessionBackendSource::Orchestrator { orchestrator, .. } => orchestrator
                            .browser_navigate(sess.session_id(), url)
                            .await
                            .map(|r| (r.url.clone(), serde_json::to_value(&r).ok())),
                        SessionBackendSource::Registered(backend) => backend
                            .navigate(url)
                            .await
                            .map(|r| (r.url.clone(), serde_json::to_value(&r).ok())),
                    };
                }
                Ok(false) => {}
                Err(denied_msg) => {
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_navigate",
                        elapsed_ms,
                        &denied_msg,
                    );
                    return HermesToolResult::err("browser_navigate", denied_msg);
                }
            }
        }
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match nav_res {
            Ok((final_url, mut val)) => {
                let redacted_url = redact_url_for_trace(&final_url);
                if let Some(Value::Object(ref mut map)) = val {
                    if map.contains_key("url") {
                        map.insert("url".to_string(), json!(redacted_url));
                    }
                }
                let base_val = val.unwrap_or_else(|| json!({ "ok": true, "url": redacted_url }));
                let backend = sess.backend();
                let fb = observe_after_browser_action(
                    &backend,
                    &format!(
                        "Navigated session '{}' to {}",
                        sess.session_id(),
                        redacted_url
                    ),
                    &PreActionBaseline::default(),
                    PostActionConfig {
                        initial_wait_ms: 60,
                        settle_budget_ms: 350,
                        pending_request_cap_ms: 800,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 100,
                        max_text_chars: 2400,
                        typed_text: None,
                        submit_key: None,
                    },
                    base_val,
                )
                .await;
                sess.record_navigate(&final_url, elapsed_ms);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_navigate",
                    elapsed_ms,
                    None,
                    Some(final_url.clone()),
                );
                emit_session_live_frame_with_title(
                    sess,
                    Some(&final_url),
                    fb.title.as_deref(),
                    "运行中 · 已打开页面",
                    false,
                    None,
                    None,
                )
                .await;
                let mut final_output = fb.output;
                match post_action_host_enforce_and_record(
                    "browser_navigate",
                    "navigate",
                    true,
                    ProtectedPageGuardMode::Navigation,
                    None,
                    sess,
                    ctx,
                    Some(&final_url),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => {
                        return HermesToolResult::err("browser_navigate", err);
                    }
                }
                let tool_res =
                    HermesToolResult::ok("browser_navigate", final_output, Some(fb.structured));
                attach_resumed_context(tool_res, &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_navigate",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_navigate", e.to_string())
            }
        };
    }

    let session_id = resolve_session_id(&args, ctx);
    let redacted_url = redact_url_for_trace(url);
    if let Some(orch) = ctx.bot_browser.as_ref() {
        return match orch.browser_navigate(&session_id, url).await {
            Ok(mut res) => {
                if !res.url.is_empty() && !res.url.eq_ignore_ascii_case("about:blank") {
                    if let Err(err) = validate_browser_navigation_url(&res.url, ctx).await {
                        let _ = orch.browser_navigate(&session_id, "about:blank").await;
                        return HermesToolResult::err("browser_navigate", err);
                    }
                }
                res.url = redact_url_for_trace(&res.url);
                HermesToolResult::ok(
                    "browser_navigate",
                    format!("Navigated browser session '{session_id}' to {redacted_url}"),
                    serde_json::to_value(&res).ok(),
                )
            }
            Err(e) => HermesToolResult::err("browser_navigate", e.to_string()),
        };
    }

    let bridge = match direct_browser_cdp_bridge("browser_navigate", &args, ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match bridge.navigate(url).await {
        Ok(raw) => HermesToolResult::ok(
            "browser_navigate",
            format!("Navigated browser page to {redacted_url}"),
            Some(
                json!({ "session_id": session_id, "url": redacted_url, "origin": origin.as_str(), "cdp": raw }),
            ),
        ),
        Err(e) => HermesToolResult::err("browser_navigate", e.to_string()),
    }
}

async fn tool_browser_snapshot(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let selector = args
        .get("selector")
        .or_else(|| args.get("css_selector"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scope_str = args
        .get("scope")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let root_ref = args
        .get("root_ref")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let include_stable_locators = args
        .get("include_stable_locators")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let max_elements = args
        .get("max_elements")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 500));
    let capture_opts = bot_browser::SnapshotCaptureOptions {
        scope: bot_browser::SnapshotScope::from_str_loose(scope_str, root_ref),
        root_selector: selector.map(ToString::to_string),
        include_stable_locators,
        include_compact_tree: true,
        include_ax_tree: true,
    };

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_snapshot", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let loc = selector
            .map(SemanticLocator::by_css)
            .or_else(|| root_ref.map(SemanticLocator::by_ref_id));
        let gate_info = match sess
            .prepare_step("browser_snapshot", loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_snapshot", e.to_string()),
        };
        sess.emit_action_status("Capturing page snapshot...", None, None);
        let start = Instant::now();
        let snap_res = sess.backend().snapshot_dom_with_options(&capture_opts).await;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match snap_res {
            Ok(mut snapshot) => {
                redact_snapshot_for_observation(&mut snapshot);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_snapshot",
                    elapsed_ms,
                    loc,
                    Some(snapshot.url.clone()),
                );
                let mut tool_res = snapshot_to_tool_result(&snapshot, max_elements);
                let pre_signals = PageProtectionSignals::from_snapshot(&snapshot);
                match post_action_host_enforce_and_record(
                    "browser_snapshot",
                    "snapshot",
                    false,
                    ProtectedPageGuardMode::ObserveOnly,
                    Some(pre_signals),
                    sess,
                    ctx,
                    Some(&snapshot.url),
                    Some(&snapshot.title),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        tool_res = HermesToolResult::ok(
                            "browser_snapshot",
                            resumed_snapshot,
                            Some(json!({ "ok": true, "takeover_resumed": true })),
                        );
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        tool_res.output = format!("{}\n\n{note}", tool_res.output);
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_snapshot", err),
                }
                attach_resumed_context(tool_res, &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_snapshot",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_snapshot", e.to_string())
            }
        };
    }

    let session_id = resolve_session_id(&args, ctx);
    if let Some(orch) = ctx.bot_browser.as_ref() {
        let snap_res = match orch.ensure_session_backend(&session_id, None).await {
            Ok(backend) => backend.snapshot_dom_with_options(&capture_opts).await,
            Err(e) => Err(e),
        };
        return match snap_res {
            Ok(mut snapshot) => {
                redact_snapshot_for_observation(&mut snapshot);
                snapshot_to_tool_result(&snapshot, max_elements)
            }
            Err(e) => HermesToolResult::err("browser_snapshot", e.to_string()),
        };
    }

    let bridge = match direct_browser_cdp_bridge("browser_snapshot", &args, ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match bridge
        .capture_redacted_snapshot_with_options(&capture_opts)
        .await
    {
        Ok(mut snapshot) => {
            redact_snapshot_for_observation(&mut snapshot);
            snapshot_to_tool_result(&snapshot, max_elements)
        }
        Err(e) => HermesToolResult::err("browser_snapshot", e.to_string()),
    }
}

async fn tool_browser_click(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let selector = args
        .get("selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let locator = parse_semantic_locator(&args, true);
    let effective_selector = selector.or(locator.css_selector.as_deref());
    let x = args.get("x").and_then(|v| v.as_f64());
    let y = args.get("y").and_then(|v| v.as_f64());
    let dblclick = args
        .get("dblclick")
        .or_else(|| args.get("double_click"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let right_click = args
        .get("right_click")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let button = if right_click {
        PointerButton::Right
    } else {
        match args
            .get("button")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("right") | Some("secondary") => PointerButton::Right,
            Some("middle") | Some("auxiliary") => PointerButton::Middle,
            _ => PointerButton::Left,
        }
    };
    let click_count = args
        .get("click_count")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 3) as u8)
        .unwrap_or(if dblclick { 2 } else { 1 });
    let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let delay_ms = args
        .get("delay_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(2_000);
    let position = args
        .get("position")
        .and_then(|v| v.as_object())
        .and_then(|obj| {
            let px = obj.get("x").and_then(|v| v.as_f64())?;
            let py = obj.get("y").and_then(|v| v.as_f64())?;
            Some(bot_browser::ClickPosition { x: px, y: py })
        });
    let click_options = bot_browser::ClickOptions {
        button,
        click_count,
        delay_ms,
        position,
        force,
    };
    let has_advanced_click = button != PointerButton::Left
        || click_count > 1
        || force
        || delay_ms > 0
        || click_options.position.is_some();
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let switch_to_popup = args
        .get("switch_to_popup")
        .or_else(|| args.get("auto_switch_popup"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_click", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess
            .prepare_step("browser_click", opt_loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_click", e.to_string()),
        };
        match pre_action_block_payment_or_captcha("browser_click", sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(gate_info.step_index, "browser_click", 0, opt_loc, None);
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_click",
                        resumed_snapshot,
                        Some(
                            json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true }),
                        ),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(gate_info.step_index, "browser_click", 0, &err);
                return HermesToolResult::err("browser_click", err);
            }
        }
        let known_tabs_before = ctx
            .browser_sessions
            .as_ref()
            .map(|r| snapshot_known_accessible_tabs(r, ctx))
            .unwrap_or_default();
        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();
        let use_orch = !has_advanced_click
            && matches!(sess.source(), SessionBackendSource::Orchestrator { .. })
            && (x.is_some()
                || (effective_selector.is_some() && !has_non_css_semantic_fields(&locator)));
        let click_res: Result<Value, BotBrowserError> = if use_orch {
            match sess.source() {
                SessionBackendSource::Orchestrator { orchestrator, .. } => orchestrator
                    .browser_click(sess.session_id(), effective_selector, x, y)
                    .await
                    .and_then(|r| {
                        serde_json::to_value(&r).map_err(|e| BotBrowserError::Cdp(e.to_string()))
                    }),
                _ => unreachable!(),
            }
        } else if !locator.is_empty() {
            let fut_res = if has_advanced_click {
                backend
                    .click_locator_with_options(&locator, &click_options)
                    .await
            } else {
                backend.click_locator(&locator).await
            };
            fut_res.and_then(|r| {
                serde_json::to_value(&r).map_err(|e| BotBrowserError::Cdp(e.to_string()))
            })
        } else if let (Some(px), Some(py)) = (x, y) {
            if has_advanced_click {
                backend
                    .click_coords_with_options(px, py, &click_options)
                    .await
                    .and_then(|r| {
                        serde_json::to_value(&r).map_err(|e| BotBrowserError::Cdp(e.to_string()))
                    })
            } else {
                let _ = backend
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Move,
                        x: px,
                        y: py,
                        button: PointerButton::None,
                        click_count: 0,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers: 0,
                    })
                    .await;
                match backend
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Down,
                        x: px,
                        y: py,
                        button: PointerButton::Left,
                        click_count: 1,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers: 0,
                    })
                    .await
                {
                    Ok(()) => {
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                        backend
                            .dispatch_pointer_event(PointerInputEvent {
                                kind: PointerEventKind::Up,
                                x: px,
                                y: py,
                                button: PointerButton::Left,
                                click_count: 1,
                                delta_x: 0.0,
                                delta_y: 0.0,
                                modifiers: 0,
                            })
                            .await
                            .map(|()| {
                                json!({ "ok": true, "operation": "click_coords", "x": px, "y": py })
                            })
                    }
                    Err(e) => Err(e),
                }
            }
        } else {
            Err(BotBrowserError::Cdp(
                "Provide a ref_id / semantic locator / 'selector' or ('x', 'y')".to_string(),
            ))
        };
        let mut click_res = click_res;
        if let Err(ref err) = click_res {
            match try_approve_backend_origin_error("browser_click", err, ctx, sess).await {
                Ok(true) => {
                    click_res = Ok(json!({
                        "ok": true,
                        "operation": "click",
                        "origin_approved": true
                    }));
                }
                Ok(false) => {}
                Err(denied_msg) => {
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_click",
                        elapsed_ms,
                        &denied_msg,
                    );
                    return HermesToolResult::err("browser_click", denied_msg);
                }
            }
        }
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match click_res {
            Ok(val) => {
                let target_desc = opt_loc
                    .as_ref()
                    .map(|l| l.display_label())
                    .or_else(|| x.zip(y).map(|(px, py)| format!("({:.0},{:.0})", px, py)))
                    .unwrap_or_else(|| "target".to_string());
                let resolved_x = val.get("x").and_then(Value::as_f64).or(x);
                let resolved_y = val.get("y").and_then(Value::as_f64).or(y);
                sess.emit_action_status(
                    format!("Clicked {}", target_desc.chars().take(28).collect::<String>()),
                    resolved_x,
                    resolved_y,
                );
                let mut fb = observe_after_browser_action(
                    &backend,
                    &format!("Clicked {target_desc} ({elapsed_ms}ms)"),
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 90,
                        settle_budget_ms: 420,
                        pending_request_cap_ms: 900,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1800,
                        typed_text: None,
                        submit_key: None,
                    },
                    val,
                )
                .await;
                let opened_popups =
                    collect_new_popups_after_action(sess, ctx, &known_tabs_before).await;
                let mut auto_switched_id: Option<String> = None;
                let mut focus_ui_action: Option<HermesUiAction> = None;
                let mut popup_snap_text: Option<String> = None;
                if !opened_popups.is_empty() {
                    if switch_to_popup {
                        if let (Some(latest_pop), Some(registry)) =
                            (opened_popups.last(), ctx.browser_sessions.as_ref())
                        {
                            if let Some(pop_sess) = registry.get_session(&latest_pop.tab_id) {
                                focus_ui_action = Some(focus_tab_in_host_and_emit(
                                    registry,
                                    &pop_sess,
                                    (!latest_pop.url.is_empty()).then(|| latest_pop.url.clone()),
                                    (!latest_pop.title.is_empty())
                                        .then(|| latest_pop.title.clone()),
                                    ctx,
                                ));
                                auto_switched_id = Some(latest_pop.tab_id.clone());
                                if include_snapshot {
                                    let vp = bot_browser::SnapshotCaptureOptions::viewport();
                                    if let Ok(Ok(mut snap)) = tokio::time::timeout(
                                        std::time::Duration::from_secs(4),
                                        pop_sess.backend().snapshot_dom_with_options(&vp),
                                    )
                                    .await
                                    {
                                        redact_snapshot_for_observation(&mut snap);
                                        popup_snap_text = Some(format_snapshot_compact_for_llm(
                                            &snap, 80, 1800, false,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    if let Value::Object(ref mut map) = fb.structured {
                        map.insert("opened_popups".to_string(), json!(&opened_popups));
                        if let Some(ref sid) = auto_switched_id {
                            map.insert("switched_to_tab_id".to_string(), json!(sid));
                        }
                    }
                }
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                if let Some(ref rec_loc) = opt_loc {
                    sess.record_click(page_url.clone(), rec_loc.clone(), elapsed_ms);
                }
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_click",
                    elapsed_ms,
                    opt_loc,
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                let mut final_output = fb.output;
                if !opened_popups.is_empty() {
                    final_output.push_str(&format_opened_popups_block(
                        &opened_popups,
                        auto_switched_id.as_deref(),
                    ));
                    if let Some(snap_txt) = popup_snap_text {
                        final_output.push('\n');
                        final_output.push_str(&snap_txt);
                    }
                }
                match post_action_host_enforce_and_record(
                    "browser_click",
                    "click",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_click", err),
                }
                let mut tool_res =
                    HermesToolResult::ok("browser_click", final_output, Some(fb.structured));
                if let Some(act) = focus_ui_action {
                    tool_res = tool_res.with_ui_action(act);
                }
                attach_resumed_context(tool_res, &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_click",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_click", e.to_string())
            }
        };
    }

    let session_id = resolve_session_id(&args, ctx);
    if let Some(orch) = ctx.bot_browser.as_ref() {
        return match orch
            .browser_click(&session_id, effective_selector, x, y)
            .await
        {
            Ok(res) => serialize_tool_json("browser_click", &res),
            Err(e) => HermesToolResult::err("browser_click", e.to_string()),
        };
    }

    let bridge = match direct_browser_cdp_bridge("browser_click", &args, ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    if let Some(sel) = effective_selector {
        return match bridge.click_selector(sel).await {
            Ok(res) => HermesToolResult::ok(
                "browser_click",
                format!("Clicked selector '{sel}'"),
                Some(res),
            ),
            Err(e) => HermesToolResult::err("browser_click", e.to_string()),
        };
    }
    if let (Some(px), Some(py)) = (x, y) {
        return match bridge.click_coords(px, py).await {
            Ok(res) => HermesToolResult::ok(
                "browser_click",
                format!("Clicked coordinates ({px}, {py})"),
                Some(res),
            ),
            Err(e) => HermesToolResult::err("browser_click", e.to_string()),
        };
    }
    HermesToolResult::err(
        "browser_click",
        "Provide a ref_id / semantic locator / 'selector' or ('x', 'y')",
    )
}

async fn tool_browser_hover(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let locator = parse_semantic_locator(&args, true);
    let x = args.get("x").and_then(|v| v.as_f64());
    let y = args.get("y").and_then(|v| v.as_f64());
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_hover", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess
            .prepare_step("browser_hover", opt_loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_hover", e.to_string()),
        };
        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();
        let hover_res: Result<Value, BotBrowserError> = if !locator.is_empty() {
            backend.hover_locator(&locator).await.and_then(|r| {
                serde_json::to_value(&r).map_err(|e| BotBrowserError::Cdp(e.to_string()))
            })
        } else if let (Some(px), Some(py)) = (x, y) {
            backend
                .dispatch_pointer_event(PointerInputEvent {
                    kind: PointerEventKind::Move,
                    x: px,
                    y: py,
                    button: PointerButton::None,
                    click_count: 0,
                    delta_x: 0.0,
                    delta_y: 0.0,
                    modifiers: 0,
                })
                .await
                .map(|()| json!({ "ok": true, "operation": "hover_coords", "x": px, "y": py }))
        } else {
            Err(BotBrowserError::Cdp(
                "Provide a ref_id / semantic locator / 'selector' or ('x', 'y')".to_string(),
            ))
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match hover_res {
            Ok(val) => {
                let target_desc = opt_loc
                    .as_ref()
                    .map(|l| l.display_label())
                    .or_else(|| x.zip(y).map(|(px, py)| format!("({:.0},{:.0})", px, py)))
                    .unwrap_or_else(|| "target".to_string());
                let resolved_x = val.get("x").and_then(Value::as_f64).or(x);
                let resolved_y = val.get("y").and_then(Value::as_f64).or(y);
                sess.emit_action_status(
                    format!("Hovering {}", target_desc.chars().take(28).collect::<String>()),
                    resolved_x,
                    resolved_y,
                );
                let fb = observe_after_browser_action(
                    &backend,
                    &format!("Hovered {target_desc} ({elapsed_ms}ms)"),
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 60,
                        settle_budget_ms: 220,
                        pending_request_cap_ms: 500,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1200,
                        typed_text: None,
                        submit_key: None,
                    },
                    val,
                )
                .await;
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_hover",
                    elapsed_ms,
                    opt_loc,
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                attach_resumed_context(
                    HermesToolResult::ok("browser_hover", fb.output, Some(fb.structured)),
                    &gate_info,
                )
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_hover",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_hover", e.to_string())
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_hover", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    if !locator.is_empty() {
        return match backend.hover_locator(&locator).await {
            Ok(res) => serialize_tool_json("browser_hover", &res),
            Err(e) => HermesToolResult::err("browser_hover", e.to_string()),
        };
    }
    if let (Some(px), Some(py)) = (x, y) {
        return match backend
            .dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Move,
                x: px,
                y: py,
                button: PointerButton::None,
                click_count: 0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: 0,
            })
            .await
        {
            Ok(()) => HermesToolResult::ok(
                "browser_hover",
                format!("Hovered coordinates ({px}, {py})"),
                Some(json!({ "ok": true, "operation": "hover_coords", "x": px, "y": py })),
            ),
            Err(e) => HermesToolResult::err("browser_hover", e.to_string()),
        };
    }
    HermesToolResult::err(
        "browser_hover",
        "Provide a ref_id / semantic locator / 'selector' or ('x', 'y')",
    )
}

async fn tool_browser_type(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_text) = args.get("text").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("browser_type", "Missing required 'text'");
    };
    let selector = args
        .get("selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let locator = parse_semantic_locator(&args, false);
    let effective_selector = selector.or(locator.css_selector.as_deref());
    let explicit_submit = args
        .get("submit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let clear_first = args
        .get("clear_first")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let (text, submit) = split_type_text_and_submit(raw_text, explicit_submit);
    let newline_only_submit = text.is_empty() && !raw_text.is_empty() && submit;
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(submit);
    let param_hint = args
        .get("parameter_name_hint")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_type", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess
            .prepare_step("browser_type", opt_loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_type", e.to_string()),
        };

        let start = Instant::now();
        if is_sensitive_locator(&locator, effective_selector) {
            let err_msg = "Refusing to type into password/OTP/token field via browser_type; use vault_request_card / vault_fill.";
            sess.emit_step_failed(
                gate_info.step_index,
                "browser_type",
                start.elapsed().as_millis() as u64,
                err_msg,
            );
            return HermesToolResult::err("browser_type", err_msg);
        }

        match pre_action_block_payment_or_captcha("browser_type", sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_type",
                    start.elapsed().as_millis() as u64,
                    opt_loc,
                    None,
                );
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_type",
                        resumed_snapshot,
                        Some(
                            json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true }),
                        ),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_type",
                    start.elapsed().as_millis() as u64,
                    &err,
                );
                return HermesToolResult::err("browser_type", err);
            }
        }

        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let use_orch = clear_first
            && matches!(sess.source(), SessionBackendSource::Orchestrator { .. })
            && !has_non_css_semantic_fields(&locator);

        let type_res: Result<Value, BotBrowserError> = if newline_only_submit {
            match backend
                .press_key_with_options("Enter", opt_loc.as_ref(), 0)
                .await
            {
                Ok(outcome) => serde_json::to_value(&outcome)
                    .map_err(|e| BotBrowserError::Cdp(e.to_string())),
                Err(e) => Err(e),
            }
        } else if use_orch {
            match sess.source() {
                SessionBackendSource::Orchestrator { orchestrator, .. } => orchestrator
                    .browser_type(sess.session_id(), effective_selector, text, submit)
                    .await
                    .and_then(|r| {
                        serde_json::to_value(&r).map_err(|e| BotBrowserError::Cdp(e.to_string()))
                    }),
                _ => unreachable!(),
            }
        } else if !locator.is_empty() {
            let fill_res = if clear_first {
                backend.fill_locator(&locator, text, false).await
            } else {
                backend
                    .fill_locator_with_options(
                        &locator,
                        text,
                        &bot_browser::FillOptions {
                            is_secret: false,
                            clear_first: false,
                        },
                    )
                    .await
            };
            match fill_res {
                Ok(outcome) => {
                    if submit {
                        // Pass `None` locator: `fill_locator` already focused the target and
                        // recorded `window.__fabushiLastResolved`; re-resolving/re-clicking can
                        // fail if filling mutated `text_anchor`/DOM or dismiss an autocomplete popup.
                        match backend.press_key_with_options("Enter", None, 0).await {
                            Ok(_) => serde_json::to_value(&outcome)
                                .map_err(|e| BotBrowserError::Cdp(e.to_string())),
                            Err(e) => Err(e),
                        }
                    } else {
                        serde_json::to_value(&outcome)
                            .map_err(|e| BotBrowserError::Cdp(e.to_string()))
                    }
                }
                Err(e) => Err(e),
            }
        } else {
            // Keep clear-before-type semantics consistent with fill_locator when typing into
            // the currently focused element without an explicit locator, while ALWAYS enforcing
            // sensitivity and readonly/disabled/editable checks before dispatching characters
            // (even when `clear_first == false`).
            let pre_check_js = if clear_first {
                CLEAR_FOCUSED_EDITABLE_JS
            } else {
                CHECK_FOCUSED_EDITABLE_SENSITIVITY_JS
            };
            let clear_guard = match backend.eval_js(pre_check_js).await {
                Ok(ref val) => check_clear_focused_editable_result(val),
                Err(_) => Ok(()),
            };
            if let Err(e) = clear_guard {
                Err(e)
            } else {
                let mut err_opt = None;
                if let Some(bridge) = backend.cdp_bridge() {
                    let segments: Vec<&str> = text.split('\n').collect();
                    for (idx, seg) in segments.iter().enumerate() {
                        if !seg.is_empty() {
                            if let Err(e) = bridge.insert_text(seg).await {
                                err_opt = Some(e);
                                break;
                            }
                        }
                        if idx + 1 < segments.len() {
                            if let Err(e) = backend.press_key_with_options("Enter", None, 0).await {
                                err_opt = Some(e);
                                break;
                            }
                        }
                    }
                } else {
                    for ch in text.chars() {
                        let step_err = if ch == '\n' {
                            backend
                                .press_key_with_options("Enter", None, 0)
                                .await
                                .err()
                        } else {
                            let s = ch.to_string();
                            backend
                                .dispatch_key_event(KeyInputEvent {
                                    kind: KeyEventKind::Char,
                                    key: "Unidentified".to_string(),
                                    code: None,
                                    text: Some(s.clone()),
                                    unmodified_text: Some(s),
                                    windows_virtual_key_code: None,
                                    native_virtual_key_code: None,
                                    modifiers: 0,
                                })
                                .await
                                .err()
                        };
                        if let Some(e) = step_err {
                            err_opt = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = err_opt {
                    Err(e)
                } else if submit {
                    match backend.press_key_with_options("Enter", None, 0).await {
                        Ok(_) => Ok(json!({
                            "ok": true,
                            "chars_typed": text.chars().count(),
                            "submitted": true
                        })),
                        Err(e) => Err(e),
                    }
                } else {
                    Ok(json!({
                        "ok": true,
                        "chars_typed": text.chars().count(),
                        "submitted": false
                    }))
                }
            }
        };
        let mut type_res = type_res;
        if let Err(ref err) = type_res {
            match try_approve_backend_origin_error("browser_type", err, ctx, sess).await {
                Ok(true) => {
                    type_res = Ok(json!({
                        "ok": true,
                        "chars_typed": text.chars().count(),
                        "submitted": submit,
                        "origin_approved": true
                    }));
                }
                Ok(false) => {}
                Err(denied_msg) => {
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_type",
                        elapsed_ms,
                        &denied_msg,
                    );
                    return HermesToolResult::err("browser_type", denied_msg);
                }
            }
        }
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match type_res {
            Ok(val) => {
                let target_desc = opt_loc
                    .as_ref()
                    .map(|l| l.display_label())
                    .unwrap_or_else(|| "focused element".to_string());
                let resolved_x = val.get("x").and_then(Value::as_f64);
                let resolved_y = val.get("y").and_then(Value::as_f64);
                sess.emit_action_status(
                    format!("Typing in {}", target_desc.chars().take(24).collect::<String>()),
                    resolved_x,
                    resolved_y,
                );
                let summary = if newline_only_submit {
                    format!("Pressed Enter in {target_desc} ({elapsed_ms}ms)")
                } else if submit {
                    format!(
                        "Typed {} char(s) into {} and pressed Enter ({elapsed_ms}ms)",
                        text.chars().count(),
                        target_desc
                    )
                } else {
                    format!(
                        "Typed {} char(s) into {} ({elapsed_ms}ms)",
                        text.chars().count(),
                        target_desc
                    )
                };
                let fb = observe_after_browser_action(
                    &backend,
                    &summary,
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: if submit { 90 } else { 50 },
                        settle_budget_ms: if submit { 420 } else { 180 },
                        pending_request_cap_ms: if submit { 900 } else { 500 },
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1400,
                        typed_text: (!newline_only_submit).then(|| text.to_string()),
                        submit_key: submit.then(|| "Enter".to_string()),
                    },
                    val,
                )
                .await;
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                if !newline_only_submit {
                    if let Some(ref rec_loc) = opt_loc {
                        sess.record_fill(
                            page_url.clone(),
                            rec_loc.clone(),
                            text,
                            false,
                            None,
                            param_hint,
                            elapsed_ms,
                        );
                    }
                }
                if submit {
                    sess.record_press_key(page_url.clone(), "Enter".to_string(), 0);
                }
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_type",
                    elapsed_ms,
                    opt_loc,
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                let mut final_output = fb.output;
                match post_action_host_enforce_and_record(
                    "browser_type",
                    "type",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_type", err),
                }
                attach_resumed_context(
                    HermesToolResult::ok("browser_type", final_output, Some(fb.structured)),
                    &gate_info,
                )
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_type",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_type", e.to_string())
            }
        };
    }

    if is_sensitive_locator(&locator, effective_selector) {
        return HermesToolResult::err(
            "browser_type",
            "Refusing to type into password/OTP/token field via browser_type; use vault_request_card / vault_fill.",
        );
    }

    let session_id = resolve_session_id(&args, ctx);
    if let Some(orch) = ctx.bot_browser.as_ref() {
        return match orch
            .browser_type(&session_id, effective_selector, text, submit)
            .await
        {
            Ok(res) => serialize_tool_json("browser_type", &res),
            Err(e) => HermesToolResult::err("browser_type", e.to_string()),
        };
    }
    let bridge = match direct_browser_cdp_bridge("browser_type", &args, ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    if let Some(sel) = effective_selector {
        let sel_json = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".to_string());
        let focus_expr = format!("document.querySelector({sel_json})?.focus()");
        if let Err(e) = bridge.evaluate_script(&focus_expr).await {
            return HermesToolResult::err("browser_type", e.to_string());
        }
    }
    if !newline_only_submit {
        if let Ok(ref val) = bridge.evaluate_script(CLEAR_FOCUSED_EDITABLE_JS).await {
            if let Err(e) = check_clear_focused_editable_result(val) {
                return HermesToolResult::err("browser_type", e.to_string());
            }
        }
    }
    let insert_res = if text.is_empty() {
        Ok(())
    } else {
        bridge.insert_text(text).await.map(|_| ())
    };
    match insert_res {
        Ok(_) => {
            if submit {
                for payload in [
                    json!({
                        "type": "rawKeyDown",
                        "key": "Enter",
                        "code": "Enter",
                        "windowsVirtualKeyCode": 13,
                        "nativeVirtualKeyCode": 13
                    }),
                    json!({
                        "type": "char",
                        "key": "Enter",
                        "code": "Enter",
                        "text": "\r",
                        "unmodifiedText": "\r",
                        "windowsVirtualKeyCode": 13,
                        "nativeVirtualKeyCode": 13
                    }),
                    json!({
                        "type": "keyUp",
                        "key": "Enter",
                        "code": "Enter",
                        "windowsVirtualKeyCode": 13,
                        "nativeVirtualKeyCode": 13
                    }),
                ] {
                    if let Err(e) = bridge
                        .transport()
                        .send_command("Input.dispatchKeyEvent", payload)
                        .await
                    {
                        return HermesToolResult::err("browser_type", e.to_string());
                    }
                }
            }
            HermesToolResult::ok(
                "browser_type",
                format!("Typed {} character(s)", text.chars().count()),
                Some(json!({ "chars_typed": text.chars().count(), "submitted": submit })),
            )
        }
        Err(e) => HermesToolResult::err("browser_type", e.to_string()),
    }
}

async fn tool_browser_screenshot(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let full_page = args
        .get("full_page")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let (png_bytes, gate_info_opt, session_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_screenshot", &args, ctx, None).await
        {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("browser_screenshot", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_screenshot", e.to_string()),
        };
        let start = Instant::now();
        let shot_res = match sess.source() {
            SessionBackendSource::Orchestrator { orchestrator, .. } => {
                orchestrator
                    .browser_screenshot(sess.session_id(), full_page)
                    .await
            }
            SessionBackendSource::Registered(backend) => backend.capture_screenshot().await,
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        match shot_res {
            Ok(bytes) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_screenshot",
                    elapsed_ms,
                    None,
                    None,
                );
                (bytes, Some(gate_info), Some(Arc::clone(sess)))
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_screenshot",
                    elapsed_ms,
                    e.to_string(),
                );
                return HermesToolResult::err("browser_screenshot", e.to_string());
            }
        }
    } else {
        let session_id = resolve_session_id(&args, ctx);
        let bytes = if let Some(orch) = ctx.bot_browser.as_ref() {
            match orch.browser_screenshot(&session_id, full_page).await {
                Ok(bytes) => bytes,
                Err(e) => return HermesToolResult::err("browser_screenshot", e.to_string()),
            }
        } else {
            let bridge = match direct_browser_cdp_bridge("browser_screenshot", &args, ctx) {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            match bridge.capture_screenshot_png(full_page).await {
                Ok(bytes) => bytes,
                Err(e) => return HermesToolResult::err("browser_screenshot", e.to_string()),
            }
        };
        (bytes, None, None)
    };
    if let Some(ref sess) = session_opt {
        emit_session_live_frame(
            sess,
            None,
            "已同步浏览器画面",
            false,
            None,
            Some(png_bytes.clone()),
        )
        .await;
    }

    let mut out_path = None;
    if ctx.browser_subagent_session_id.is_some() {
        // For isolated browser subagents, NEVER honor caller-supplied `output_path` so
        // read-only `references/` files staged by the host can never be overwritten.
        if let Some(ref sandbox) = ctx.browser_sandbox {
            let shot_name = format!(
                "_screenshot_step{}_{}.png",
                gate_info_opt.as_ref().map(|g| g.step_index).unwrap_or(0),
                uuid::Uuid::new_v4().simple()
            );
            if let Ok(saved_path) = sandbox.stage_reference_bytes(&shot_name, &png_bytes) {
                if let Some(ref facts) = ctx.browser_host_facts {
                    facts.set_latest_screenshot_path(Some(saved_path.clone()));
                }
                out_path = Some(saved_path.display().to_string());
            }
        }
    } else if let Some(raw_p) = args.get("output_path").and_then(|v| v.as_str()) {
        if let Ok(sec) = ctx.security.read() {
            if let Ok(resolved) = sec.validate_path(Path::new(raw_p)) {
                if let Some(parent) = resolved.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::write(&resolved, &png_bytes).is_ok() {
                    if let Some(ref facts) = ctx.browser_host_facts {
                        facts.set_latest_screenshot_path(Some(resolved.clone()));
                    }
                    out_path = Some(resolved.display().to_string());
                }
            }
        }
    } else if let Some(ref sandbox) = ctx.browser_sandbox {
        let shot_name = format!(
            "_screenshot_step{}_{}.png",
            gate_info_opt.as_ref().map(|g| g.step_index).unwrap_or(0),
            uuid::Uuid::new_v4().simple()
        );
        if let Ok(saved_path) = sandbox.stage_reference_bytes(&shot_name, &png_bytes) {
            if let Some(ref facts) = ctx.browser_host_facts {
                facts.set_latest_screenshot_path(Some(saved_path.clone()));
            }
            out_path = Some(saved_path.display().to_string());
        }
    }

    let img_dims = parse_png_dimensions(&png_bytes);
    let viewport_meta = if let Some(ref sess) = session_opt {
        let js = "({ width: Number(window.innerWidth || 0), height: Number(window.innerHeight || 0), device_pixel_ratio: Number(window.devicePixelRatio || 1) })";
        tokio::time::timeout(
            std::time::Duration::from_millis(500),
            sess.backend().eval_js(js),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
    } else {
        None
    };
    let vp_w = viewport_meta
        .as_ref()
        .and_then(|v| v.get("width"))
        .and_then(Value::as_f64)
        .filter(|&w| w > 0.0);
    let vp_h = viewport_meta
        .as_ref()
        .and_then(|v| v.get("height"))
        .and_then(Value::as_f64)
        .filter(|&h| h > 0.0);
    let dpr = viewport_meta
        .as_ref()
        .and_then(|v| v.get("device_pixel_ratio"))
        .and_then(Value::as_f64)
        .filter(|&d| d > 0.0)
        .or_else(|| match (img_dims, vp_w) {
            (Some((iw, _)), Some(vw)) if vw > 0.0 => Some((iw as f64) / vw),
            _ => None,
        });

    let mut summary = format!("Captured browser screenshot ({} bytes", png_bytes.len());
    if let Some((iw, ih)) = img_dims {
        summary.push_str(&format!(", image={}x{}px", iw, ih));
    }
    if let (Some(vw), Some(vh)) = (vp_w, vp_h) {
        summary.push_str(&format!(
            ", viewport={:.0}x{:.0} CSS px, dpr={:.2}; click/hover x,y use CSS viewport pixels",
            vw,
            vh,
            dpr.unwrap_or(1.0)
        ));
    }
    summary.push(')');

    let mut structured = json!({"format": "png", "byte_len": png_bytes.len(), "output_path": out_path, "coordinate_space": "css_pixels", });
    if let Some((iw, ih)) = img_dims {
        structured["image_width"] = json!(iw);
        structured["image_height"] = json!(ih);
    }
    if let (Some(vw), Some(vh)) = (vp_w, vp_h) {
        structured["viewport_width"] = json!(vw);
        structured["viewport_height"] = json!(vh);
    }
    if let Some(d) = dpr {
        structured["device_pixel_ratio"] = json!(d);
    }

    if let Some(ref sess) = session_opt {
        match post_action_host_enforce_and_record(
            "browser_screenshot",
            "screenshot",
            false,
            ProtectedPageGuardMode::ObserveOnly,
            None,
            sess,
            ctx,
            None,
            None,
        )
        .await
        {
            Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                summary = format!("{summary}\n\n{note}");
            }
            Ok(PostActionHostOutcome::Clean) | Ok(PostActionHostOutcome::TakeoverResumed(_)) => {}
            Err(err) => return HermesToolResult::err("browser_screenshot", err),
        }
    }

    let b64 = base64_encode(&png_bytes);
    let res = HermesToolResult::ok("browser_screenshot", summary, Some(structured)).with_artifact(
        HermesToolArtifact {
            kind: "image".into(),
            name: "browser_screenshot.png".into(),
            mime_type: "image/png".into(),
            path: out_path,
            data_base64: Some(b64),
            metadata: json!({ "source": "cef_engine" }),
        },
    );
    if let Some(ref gate_info) = gate_info_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

async fn tool_browser_press_key(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let parsed = match parse_press_key_args(&args) {
        Ok(p) => p,
        Err(msg) => return HermesToolResult::err("browser_press_key", msg),
    };
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_press_key", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess
            .prepare_step("browser_press_key", parsed.locator.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_press_key", e.to_string()),
        };
        match pre_action_block_payment_or_captcha("browser_press_key", sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_press_key",
                    0,
                    parsed.locator.clone(),
                    None,
                );
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_press_key",
                        resumed_snapshot,
                        Some(
                            json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true }),
                        ),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(gate_info.step_index, "browser_press_key", 0, &err);
                return HermesToolResult::err("browser_press_key", err);
            }
        }
        let known_tabs_before = ctx
            .browser_sessions
            .as_ref()
            .map(|r| snapshot_known_accessible_tabs(r, ctx))
            .unwrap_or_default();
        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();
        let res = backend
            .press_key_with_options(
                &parsed.dispatch_key,
                parsed.locator.as_ref(),
                parsed.modifier_mask,
            )
            .await;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(outcome) => {
                if outcome.x.is_some() || outcome.y.is_some() {
                    sess.emit_action_status(
                        format!("Pressing {}", parsed.display_chord),
                        outcome.x,
                        outcome.y,
                    );
                }
                let base_val = serde_json::to_value(&outcome).unwrap_or_else(|_| {
                    json!({
                        "ok": true,
                        "operation": "press_key",
                        "key": parsed.display_chord,
                        "modifiers": parsed.modifier_mask
                    })
                });
                let is_submit_key = parsed.resolved.is_enter
                    || parsed.resolved.key.eq_ignore_ascii_case("Escape");
                let summary = match &parsed.locator {
                    Some(loc) => format!(
                        "Pressed key '{}' on {} ({elapsed_ms}ms)",
                        parsed.display_chord,
                        loc.display_label()
                    ),
                    None => format!("Pressed key '{}' ({elapsed_ms}ms)", parsed.display_chord),
                };
                let mut fb = observe_after_browser_action(
                    &backend,
                    &summary,
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: if is_submit_key { 90 } else { 50 },
                        settle_budget_ms: if is_submit_key { 400 } else { 180 },
                        pending_request_cap_ms: if is_submit_key { 900 } else { 450 },
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1600,
                        typed_text: None,
                        submit_key: parsed
                            .resolved
                            .is_enter
                            .then(|| parsed.display_chord.clone()),
                    },
                    base_val,
                )
                .await;
                let opened_popups =
                    collect_new_popups_after_action(sess, ctx, &known_tabs_before).await;
                if !opened_popups.is_empty() {
                    if let Value::Object(ref mut map) = fb.structured {
                        map.insert("opened_popups".to_string(), json!(&opened_popups));
                    }
                }
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                sess.record_press_key(page_url.clone(), parsed.display_chord.clone(), elapsed_ms);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_press_key",
                    elapsed_ms,
                    parsed.locator,
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                let mut final_output = fb.output;
                if !opened_popups.is_empty() {
                    final_output.push_str(&format_opened_popups_block(&opened_popups, None));
                }
                match post_action_host_enforce_and_record(
                    "browser_press_key",
                    "press_key",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_press_key", err),
                }
                attach_resumed_context(
                    HermesToolResult::ok("browser_press_key", final_output, Some(fb.structured)),
                    &gate_info,
                )
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_press_key",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_press_key", e.to_string())
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_press_key", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match backend
        .press_key_with_options(
            &parsed.dispatch_key,
            parsed.locator.as_ref(),
            parsed.modifier_mask,
        )
        .await
    {
        Ok(outcome) => serialize_tool_json("browser_press_key", &outcome),
        Err(e) => HermesToolResult::err("browser_press_key", e.to_string()),
    }
}

async fn tool_browser_scroll(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let delta_x = args.get("delta_x").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let delta_y = args
        .get("delta_y")
        .and_then(|v| v.as_f64())
        .unwrap_or(400.0);
    let locator = parse_semantic_locator(&args, false);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_scroll", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess.prepare_step("browser_scroll", opt_loc.clone(), None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_scroll", e.to_string()),
        };
        let backend = sess.backend();
        sess.emit_action_status(
            if !locator.is_empty() {
                "Scrolling target into view..."
            } else if delta_y >= 0.0 {
                "Scrolling down page..."
            } else {
                "Scrolling up page..."
            },
            None,
            None,
        );
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();
        let res = if !locator.is_empty() {
            match backend.scroll_target_into_view_or_container(&locator).await {
                Ok(outcome) => Ok(outcome),
                Err(BotBrowserError::Unsupported(_)) => backend.scroll(delta_x, delta_y).await,
                Err(e) => Err(e),
            }
        } else {
            backend.scroll(delta_x, delta_y).await
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(outcome) => {
                let base_val = serde_json::to_value(&outcome).unwrap_or_else(|_| {
                    json!({ "ok": true, "operation": "scroll", "delta_x": delta_x, "delta_y": delta_y })
                });
                let summary = if !locator.is_empty() {
                    format!(
                        "Scrolled {} into view ({elapsed_ms}ms)",
                        locator.display_label()
                    )
                } else {
                    format!("Scrolled by ({delta_x:.0}, {delta_y:.0}) ({elapsed_ms}ms)")
                };
                let fb = observe_after_browser_action(
                    &backend,
                    &summary,
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 60,
                        settle_budget_ms: 200,
                        pending_request_cap_ms: 450,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1400,
                        typed_text: None,
                        submit_key: None,
                    },
                    base_val,
                )
                .await;
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                sess.record_scroll(page_url.clone(), delta_x, delta_y, elapsed_ms);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_scroll",
                    elapsed_ms,
                    opt_loc,
                    page_url.clone(),
                );
                let mut final_output = fb.output;
                match post_action_host_enforce_and_record(
                    "browser_scroll",
                    "scroll",
                    false,
                    ProtectedPageGuardMode::ObserveOnly,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_scroll", err),
                }
                attach_resumed_context(
                    HermesToolResult::ok("browser_scroll", final_output, Some(fb.structured)),
                    &gate_info,
                )
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_scroll",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_scroll", e.to_string())
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_scroll", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match backend.scroll(delta_x, delta_y).await {
        Ok(outcome) => serialize_tool_json("browser_scroll", &outcome),
        Err(e) => HermesToolResult::err("browser_scroll", e.to_string()),
    }
}

async fn tool_browser_wait_for(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let locator = parse_semantic_locator(&args, true);
    let selector_gone = args
        .get("selector_gone")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let text_contains = args
        .get("text_contains")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let text_absent = args
        .get("text_absent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url_contains = args
        .get("url_contains")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url_pattern = args
        .get("url_pattern")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url_changed_from = args
        .get("url_changed_from")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let wait_function = args
        .get("function")
        .or_else(|| args.get("expression"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let polling_ms = args
        .get("polling_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(150)
        .clamp(25, 5_000);
    let explicit_state = match args
        .get("state")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("visible") => Some(bot_browser::WaitElementState::Visible),
        Some("hidden") => Some(bot_browser::WaitElementState::Hidden),
        Some("attached") => Some(bot_browser::WaitElementState::Attached),
        Some("detached") => Some(bot_browser::WaitElementState::Detached),
        Some(other) => {
            return HermesToolResult::err(
                "browser_wait_for",
                format!(
                    "Invalid wait state '{other}'; expected one of: visible, hidden, attached, detached"
                ),
            );
        }
        None => None,
    };
    let wait_event = args
        .get("event")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            args.get("wait_for_popup")
                .and_then(Value::as_bool)
                .filter(|b| *b)
                .map(|_| "popup".to_string())
        })
        .or_else(|| {
            args.get("wait_for_download")
                .and_then(Value::as_bool)
                .filter(|b| *b)
                .map(|_| "download".to_string())
        });
    let has_page_conditions = selector_gone.is_some()
        || text_contains.is_some()
        || text_absent.is_some()
        || url_contains.is_some()
        || url_changed_from.is_some();

    if locator.is_empty()
        && !has_page_conditions
        && url_pattern.is_none()
        && wait_function.is_none()
        && wait_event.is_none()
    {
        return HermesToolResult::err(
            "browser_wait_for",
            "Provide a ref_id, semantic locator, selector, state, function, url_pattern, event (popup|download|file_chooser), or condition (selector_gone, text_contains, text_absent, url_contains, url_changed_from)",
        );
    }
    let is_download_wait = wait_event.as_deref() == Some("download");
    let timeout_ms = if is_download_wait {
        args.get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(60_000)
            .clamp(100, 180_000)
    } else {
        args.get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(5_000)
            .clamp(50, 30_000)
    };
    let abort_on_toast_error = args
        .get("abort_on_toast_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_wait_for", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess
            .prepare_step("browser_wait_for", opt_loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_wait_for", e.to_string()),
        };
        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();

        // v3 event waits: popup / download / file_chooser
        if let Some(ref ev_kind) = wait_event {
            let auto_switch_popup = args
                .get("auto_switch")
                .or_else(|| args.get("switch_to_popup"))
                .or_else(|| args.get("switch"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut focus_ui_action: Option<HermesUiAction> = None;
            let res = match ev_kind.as_str() {
                "popup" => {
                    // Check if a popup child tab was already adopted from this session before sleeping.
                    let existing_child = ctx.browser_sessions.as_ref().and_then(|reg| {
                        let _ = reg.sync_live_cef_popups_for_chat(ctx.chat_id);
                        reg.child_sessions_for_opener(sess.session_id(), ctx.chat_id)
                            .into_iter()
                            .last()
                    });
                    let resolved_popup = match backend.wait_for_popup(if existing_child.is_some() { 150 } else { timeout_ms }).await {
                        Ok(popup) => {
                            let mapped_sid = if let Some(ref reg) = ctx.browser_sessions {
                                let _ = reg.sync_live_cef_popups_for_chat(ctx.chat_id);
                                let parsed_cef = parse_cef_tab_id_loose(&popup.target_id);
                                parsed_cef
                                    .and_then(|cid| {
                                        backend
                                            .cef_surface_target()
                                            .and_then(|(h, _)| reg.find_session_id_by_cef_tab(&h, cid))
                                    })
                                    .or_else(|| {
                                        reg.get_session(&popup.target_id)
                                            .filter(|_| reg.can_chat_access_tab(&popup.target_id, ctx.chat_id))
                                            .map(|_| popup.target_id.clone())
                                    })
                                    .or_else(|| {
                                        reg.child_sessions_for_opener(sess.session_id(), ctx.chat_id)
                                            .into_iter()
                                            .last()
                                    })
                                    .unwrap_or_else(|| popup.target_id.clone())
                            } else {
                                popup.target_id.clone()
                            };
                            Ok((mapped_sid, popup))
                        }
                        Err(err) => {
                            if let (Some(child_sid), Some(reg)) = (existing_child, ctx.browser_sessions.as_ref()) {
                                let (u, t) = if let Some(cs) = reg.get_session(&child_sid) {
                                    wait_briefly_for_popup_metadata(&cs, String::new(), String::new()).await
                                } else {
                                    (String::new(), String::new())
                                };
                                Ok((
                                    child_sid.clone(),
                                    bot_browser::types::PopupEvent {
                                        target_id: child_sid,
                                        url: u,
                                        title: t,
                                        opener_target_id: Some(sess.session_id().to_string()),
                                        opener_frame_id: None,
                                        opened_at_ms: chrono::Utc::now().timestamp_millis(),
                                    },
                                ))
                            } else {
                                Err(err)
                            }
                        }
                    };
                    match resolved_popup {
                        Ok((tab_id, mut popup)) => {
                            if let Some(ref reg) = ctx.browser_sessions {
                                if let Some(pop_sess) = reg.get_session(&tab_id) {
                                    let (u, t) = wait_briefly_for_popup_metadata(
                                        &pop_sess,
                                        popup.url.clone(),
                                        popup.title.clone(),
                                    )
                                    .await;
                                    popup.url = u;
                                    popup.title = t;
                                    if auto_switch_popup {
                                        focus_ui_action = Some(focus_tab_in_host_and_emit(
                                            reg,
                                            &pop_sess,
                                            (!popup.url.is_empty()).then(|| popup.url.clone()),
                                            (!popup.title.is_empty()).then(|| popup.title.clone()),
                                            ctx,
                                        ));
                                    }
                                }
                            }
                            let elapsed_ms = start.elapsed().as_millis() as u64;
                            let mut summary = format!(
                                "Popup opened: tab_id={} url={} title={:?} ({elapsed_ms}ms)",
                                tab_id,
                                redact_url_for_trace(&popup.url),
                                popup.title
                            );
                            if auto_switch_popup && focus_ui_action.is_some() {
                                summary.push_str(&format!("\n✅ Switched active tab to '{tab_id}'."));
                            } else {
                                summary.push_str(&format!(
                                    "\n👉 Call `browser_tabs(action=\"switch\", tab_id=\"{tab_id}\")` to switch to this tab."
                                ));
                            }
                            Ok((
                                summary,
                                json!({
                                    "ok": true,
                                    "event": "popup",
                                    "tab_id": tab_id,
                                    "switched": focus_ui_action.is_some(),
                                    "popup": popup,
                                    "duration_ms": elapsed_ms
                                }),
                            ))
                        }
                        Err(e) => Err(e),
                    }
                }
                "download" => backend.wait_for_download(timeout_ms).await.and_then(|dl| {
                    if is_dangerous_download(&dl.file_name, "") {
                        return Err(BotBrowserError::PermissionDenied(format!(
                            "Blocked dangerous executable/installer browser download '{}'",
                            dl.file_name
                        )));
                    }
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    if let Some(ref facts) = ctx.browser_host_facts {
                        facts.record_download(dl.clone());
                    }
                    let summary = format!(
                        "Download completed: '{}' ({} bytes, sha256={}) at {} ({elapsed_ms}ms)",
                        dl.file_name,
                        dl.size_bytes,
                        dl.sha256,
                        dl.sandbox_path.display()
                    );
                    Ok((summary, json!({ "ok": true, "event": "download", "download": dl, "duration_ms": elapsed_ms })))
                }),
                "file_chooser" | "filechooser" => {
                    backend.wait_for_file_chooser(timeout_ms).await.map(|fc| {
                        let elapsed_ms = start.elapsed().as_millis() as u64;
                        let summary = format!(
                            "FileChooser intercepted: mode={} frame={} backend_node_id={:?} ({elapsed_ms}ms)",
                            fc.mode, fc.frame_id, fc.backend_node_id
                        );
                        (summary, json!({ "ok": true, "event": "file_chooser", "file_chooser": fc, "duration_ms": elapsed_ms }))
                    })
                }
                other => Err(BotBrowserError::ScriptValidation(format!(
                    "Unknown wait event '{other}'; expected popup, download, or file_chooser"
                ))),
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            return match res {
                Ok((summary, structured)) => {
                    sess.emit_step_completed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        opt_loc,
                        None,
                    );
                    let mut tool_res =
                        HermesToolResult::ok("browser_wait_for", summary, Some(structured));
                    if let Some(act) = focus_ui_action {
                        tool_res = tool_res.with_ui_action(act);
                    }
                    attach_resumed_context(tool_res, &gate_info)
                }
                Err(e) => {
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        e.to_string(),
                    );
                    HermesToolResult::err("browser_wait_for", e.to_string())
                }
            };
        }

        // v3 isolated read-only function predicate wait
        if let Some(expr) = wait_function {
            if let Err(err) = bot_browser::validate_readonly_eval_expression(expr) {
                return HermesToolResult::err("browser_wait_for", err.to_string());
            }
            if sess.session_id().starts_with("chrome:") {
                return HermesToolResult::err(
                    "browser_wait_for",
                    "wait_for_function is disabled on Chrome extension tabs; use selector/text/URL conditions.",
                );
            }
            let res = backend.wait_for_function(expr, timeout_ms, polling_ms).await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            return match res {
                Ok(eval_res) => {
                    let redacted = SecretRedactor::new().redact_text(&eval_res.text).0;
                    let fb = observe_after_browser_action(
                        &backend,
                        &format!("Function predicate matched ({elapsed_ms}ms): {redacted}"),
                        &baseline,
                        PostActionConfig {
                            initial_wait_ms: 0,
                            settle_budget_ms: 0,
                            pending_request_cap_ms: 0,
                            include_snapshot,
                            auto_snapshot_on_change: false,
                            max_elements: 80,
                            max_text_chars: 1600,
                            typed_text: None,
                            submit_key: None,
                        },
                        json!({
                            "ok": true,
                            "operation": "wait_for_function",
                            "duration_ms": elapsed_ms,
                            "value": eval_res.value,
                            "text": redacted,
                        }),
                    )
                    .await;
                    sess.emit_step_completed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        opt_loc,
                        fb.url.clone(),
                    );
                    attach_resumed_context(
                        HermesToolResult::ok("browser_wait_for", fb.output, Some(fb.structured)),
                        &gate_info,
                    )
                }
                Err(e) => {
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        e.to_string(),
                    );
                    HermesToolResult::err("browser_wait_for", e.to_string())
                }
            };
        }

        // v3 glob / regex URL pattern wait
        if let Some(pattern) = url_pattern {
            let res = backend.wait_for_url_match(pattern, timeout_ms).await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            return match res {
                Ok(matched_url) => {
                    let safe_url = redact_url_for_trace(&matched_url);
                    let fb = observe_after_browser_action(
                        &backend,
                        &format!("URL matched '{pattern}' -> {safe_url} ({elapsed_ms}ms)"),
                        &baseline,
                        PostActionConfig {
                            initial_wait_ms: 0,
                            settle_budget_ms: 0,
                            pending_request_cap_ms: 0,
                            include_snapshot,
                            auto_snapshot_on_change: false,
                            max_elements: 80,
                            max_text_chars: 1600,
                            typed_text: None,
                            submit_key: None,
                        },
                        json!({
                            "ok": true,
                            "operation": "wait_for_url_match",
                            "pattern": pattern,
                            "url": safe_url,
                            "duration_ms": elapsed_ms,
                        }),
                    )
                    .await;
                    sess.emit_step_completed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        opt_loc,
                        Some(matched_url),
                    );
                    attach_resumed_context(
                        HermesToolResult::ok("browser_wait_for", fb.output, Some(fb.structured)),
                        &gate_info,
                    )
                }
                Err(e) => {
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        e.to_string(),
                    );
                    HermesToolResult::err("browser_wait_for", e.to_string())
                }
            };
        }

        // v3 element state wait (hidden / detached / attached / explicit visible)
        if !locator.is_empty() && !has_page_conditions {
            if let Some(wait_state) = explicit_state {
                let res = backend
                    .wait_for_locator_state(&locator, wait_state, timeout_ms)
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match res {
                    Ok(outcome) => {
                        let base_val = serde_json::to_value(&outcome).unwrap_or_else(|_| {
                            json!({ "ok": true, "operation": "wait_for_locator_state" })
                        });
                        let fb = observe_after_browser_action(
                            &backend,
                            &format!(
                                "Locator {} reached state {:?} ({elapsed_ms}ms)",
                                locator.display_label(),
                                wait_state
                            ),
                            &baseline,
                            PostActionConfig {
                                initial_wait_ms: 0,
                                settle_budget_ms: 0,
                                pending_request_cap_ms: 0,
                                include_snapshot,
                                auto_snapshot_on_change: true,
                                max_elements: 80,
                                max_text_chars: 1600,
                                typed_text: None,
                                submit_key: None,
                            },
                            base_val,
                        )
                        .await;
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "browser_wait_for",
                            elapsed_ms,
                            Some(locator),
                            fb.url.clone(),
                        );
                        attach_resumed_context(
                            HermesToolResult::ok(
                                "browser_wait_for",
                                fb.output,
                                Some(fb.structured),
                            ),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "browser_wait_for",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("browser_wait_for", e.to_string())
                    }
                };
            }
        }

        if has_page_conditions {
            let deadline = Instant::now() + std::time::Duration::from_millis(timeout_ms);
            let sel_present = locator.css_selector.as_deref();
            loop {
                match sess
                    .passive_observe_page_since(
                        sel_present,
                        selector_gone,
                        text_contains,
                        text_absent,
                        None,
                        baseline.seq,
                    )
                    .await
                {
                    Ok(obs) => {
                        let cond_ok = sel_present
                            .is_none_or(|_| obs.selector_present == Some(true))
                            && selector_gone.is_none_or(|_| obs.selector_gone == Some(true))
                            && text_contains.is_none_or(|_| obs.text_contains == Some(true))
                            && text_absent.is_none_or(|_| obs.text_absent == Some(true))
                            && url_contains.is_none_or(|needle| obs.url.contains(needle))
                            && url_changed_from.is_none_or(|prev| obs.url != prev);

                        let err_toasts: Vec<BrowserTransientEvent> = obs
                            .transient_events
                            .iter()
                            .filter(|e| e.is_error_or_warning())
                            .cloned()
                            .collect();

                        if cond_ok {
                            let elapsed_ms = start.elapsed().as_millis() as u64;
                            let fb = observe_after_browser_action(
                                &backend,
                                &format!("Wait condition matched ({elapsed_ms}ms)"),
                                &baseline,
                                PostActionConfig {
                                    initial_wait_ms: 0,
                                    settle_budget_ms: 0,
                                    pending_request_cap_ms: 0,
                                    include_snapshot,
                                    auto_snapshot_on_change: false,
                                    max_elements: 80,
                                    max_text_chars: 1800,
                                    typed_text: None,
                        submit_key: None,
                                },
                                json!({"ok": true, "operation": "wait_for_condition", "matched": true, "duration_ms": elapsed_ms, "url": obs.url, }),
                            )
                            .await;
                            sess.emit_step_completed(
                                gate_info.step_index,
                                "browser_wait_for",
                                elapsed_ms,
                                opt_loc,
                                Some(obs.url.clone()),
                            );
                            let mut final_output = fb.output;
                            match post_action_host_enforce_and_record(
                                "browser_wait_for",
                                "wait_for",
                                false,
                                ProtectedPageGuardMode::ObserveOnly,
                                None,
                                sess,
                                ctx,
                                Some(&obs.url),
                                fb.title.as_deref(),
                            )
                            .await
                            {
                                Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                                    final_output = resumed_snapshot;
                                }
                                Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                                    final_output = format!("{final_output}\n\n{note}");
                                }
                                Ok(PostActionHostOutcome::Clean) => {}
                                Err(err) => return HermesToolResult::err("browser_wait_for", err),
                            }
                            return attach_resumed_context(
                                HermesToolResult::ok(
                                    "browser_wait_for",
                                    final_output,
                                    Some(fb.structured),
                                ),
                                &gate_info,
                            );
                        }

                        if abort_on_toast_error && !err_toasts.is_empty() {
                            let elapsed_ms = start.elapsed().as_millis() as u64;
                            let toast_summary = err_toasts
                                .iter()
                                .map(|e| e.text.as_str())
                                .collect::<Vec<_>>()
                                .join("; ");
                            let fb = observe_after_browser_action(
                                &backend,
                                &format!(
                                    "Wait aborted early ({elapsed_ms}ms): page emitted transient alert/error: {toast_summary}"
                                ),
                                &baseline,
                                PostActionConfig {
                                    initial_wait_ms: 0,
                                    settle_budget_ms: 0,
                                    pending_request_cap_ms: 0,
                                    include_snapshot,
                                    auto_snapshot_on_change: false,
                                    max_elements: 80,
                                    max_text_chars: 1600,
                                    typed_text: None,
                        submit_key: None,
                                },
                                json!({
                                    "ok": true,
                                    "operation": "wait_for_condition",
                                    "matched": false,
                                    "aborted_on_toast_error": true,
                                    "duration_ms": elapsed_ms,
                                    "url": obs.url,
                                    "transient_events": err_toasts,
                                }),
                            )
                            .await;
                            sess.emit_step_completed(
                                gate_info.step_index,
                                "browser_wait_for",
                                elapsed_ms,
                                opt_loc,
                                Some(obs.url.clone()),
                            );
                            let mut final_output = fb.output;
                            match post_action_host_enforce_and_record(
                                "browser_wait_for",
                                "wait_for",
                                false,
                                ProtectedPageGuardMode::ObserveOnly,
                                None,
                                sess,
                                ctx,
                                Some(&obs.url),
                                fb.title.as_deref(),
                            )
                            .await
                            {
                                Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                                    final_output = resumed_snapshot;
                                }
                                Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                                    final_output = format!("{final_output}\n\n{note}");
                                }
                                Ok(PostActionHostOutcome::Clean) => {}
                                Err(err) => return HermesToolResult::err("browser_wait_for", err),
                            }
                            return attach_resumed_context(
                                HermesToolResult::ok(
                                    "browser_wait_for",
                                    final_output,
                                    Some(fb.structured),
                                ),
                                &gate_info,
                            );
                        }
                    }
                    Err(e) => {
                        let elapsed_ms = start.elapsed().as_millis() as u64;
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "browser_wait_for",
                            elapsed_ms,
                            e.to_string(),
                        );
                        return HermesToolResult::err("browser_wait_for", e.to_string());
                    }
                }
                if Instant::now() >= deadline {
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    let fb = observe_after_browser_action(
                        &backend,
                        &format!("Timed out after {elapsed_ms}ms waiting for browser condition"),
                        &baseline,
                        PostActionConfig {
                            initial_wait_ms: 0,
                            settle_budget_ms: 0,
                            pending_request_cap_ms: 0,
                            include_snapshot,
                            auto_snapshot_on_change: false,
                            max_elements: 60,
                            max_text_chars: 1200,
                            typed_text: None,
                        submit_key: None,
                        },
                        json!({ "ok": false, "timed_out": true, "duration_ms": elapsed_ms }),
                    )
                    .await;
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_wait_for",
                        elapsed_ms,
                        "condition wait timed out".to_string(),
                    );
                    match post_action_host_enforce_and_record(
                        "browser_wait_for",
                        "wait_for_timeout",
                        false,
                        ProtectedPageGuardMode::ObserveOnly,
                        None,
                        sess,
                        ctx,
                        fb.url.as_deref(),
                        fb.title.as_deref(),
                    )
                    .await
                    {
                        Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                            return attach_resumed_context(
                                HermesToolResult::ok(
                                    "browser_wait_for",
                                    resumed_snapshot,
                                    Some(json!({ "ok": true, "takeover_resumed": true })),
                                ),
                                &gate_info,
                            );
                        }
                        Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                            return HermesToolResult::err(
                                "browser_wait_for",
                                format!("{}\n\n{note}", fb.output),
                            );
                        }
                        Ok(PostActionHostOutcome::Clean) => {
                            return HermesToolResult::err("browser_wait_for", fb.output);
                        }
                        Err(err) => return HermesToolResult::err("browser_wait_for", err),
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(160)).await;
            }
        }

        let res = backend.wait_for_locator(&locator, timeout_ms).await;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(outcome) => {
                let base_val = serde_json::to_value(&outcome)
                    .unwrap_or_else(|_| json!({ "ok": true, "operation": "wait_for" }));
                let fb = observe_after_browser_action(
                    &backend,
                    &format!("Located {} ({elapsed_ms}ms)", locator.display_label()),
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 0,
                        settle_budget_ms: 0,
                        pending_request_cap_ms: 0,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1600,
                        typed_text: None,
                        submit_key: None,
                    },
                    base_val,
                )
                .await;
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                sess.record_wait_for(page_url.clone(), locator.clone(), timeout_ms, elapsed_ms);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_wait_for",
                    elapsed_ms,
                    Some(locator),
                    page_url.clone(),
                );
                let mut final_output = fb.output;
                match post_action_host_enforce_and_record(
                    "browser_wait_for",
                    "wait_for",
                    false,
                    ProtectedPageGuardMode::ObserveOnly,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_wait_for", err),
                }
                attach_resumed_context(
                    HermesToolResult::ok("browser_wait_for", final_output, Some(fb.structured)),
                    &gate_info,
                )
            }
            Err(e) => {
                // Capture any transient error/warning toast that explains WHY the locator never appeared!
                let extra_fb = observe_after_browser_action(
                    &backend,
                    &format!("Wait failed: {e}"),
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 0,
                        settle_budget_ms: 0,
                        pending_request_cap_ms: 0,
                        include_snapshot: false,
                        auto_snapshot_on_change: false,
                        max_elements: 0,
                        max_text_chars: 0,
                        typed_text: None,
                        submit_key: None,
                    },
                    json!({ "ok": false }),
                )
                .await;
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_wait_for",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_wait_for", extra_fb.output)
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_wait_for", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    if locator.is_empty() {
        return HermesToolResult::err(
            "browser_wait_for",
            "Condition-only wait requires an attached browser session; provide a locator or attach a session",
        );
    }
    match backend.wait_for_locator(&locator, timeout_ms).await {
        Ok(outcome) => serialize_tool_json("browser_wait_for", &outcome),
        Err(e) => HermesToolResult::err("browser_wait_for", e.to_string()),
    }
}

async fn tool_browser_select_option(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let locator = parse_semantic_locator(&args, false);
    let selector = args
        .get("selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let option_unified = args
        .get("option")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(option_unified);
    let value = args
        .get("value")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(option_unified);
    let index = args
        .get("index")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let multi_choices: Option<Vec<bot_browser::SelectChoice>> = {
        let has_multi_field = args.get("values").is_some()
            || args.get("labels").is_some()
            || args.get("indices").is_some()
            || args.get("selections").is_some();
        if has_multi_field {
            let mut choices = Vec::new();
            if let Some(arr) = args.get("values").and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        choices.push(bot_browser::SelectChoice::Value(s.to_string()));
                    }
                }
            }
            if let Some(arr) = args.get("labels").and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        choices.push(bot_browser::SelectChoice::Label(s.to_string()));
                    }
                }
            }
            if let Some(arr) = args.get("indices").and_then(Value::as_array) {
                for v in arr {
                    if let Some(n) = v.as_u64() {
                        choices.push(bot_browser::SelectChoice::Index(n as usize));
                    }
                }
            }
            if let Some(arr) = args.get("selections").and_then(Value::as_array) {
                for item in arr {
                    if let Ok(parsed) =
                        serde_json::from_value::<bot_browser::SelectChoice>(item.clone())
                    {
                        choices.push(parsed);
                    } else if let Some(obj) = item.as_object() {
                        if let Some(v) = obj.get("value").and_then(Value::as_str) {
                            choices.push(bot_browser::SelectChoice::Value(v.to_string()));
                        } else if let Some(l) = obj.get("label").and_then(Value::as_str) {
                            choices.push(bot_browser::SelectChoice::Label(l.to_string()));
                        } else if let Some(i) = obj.get("index").and_then(Value::as_u64) {
                            choices.push(bot_browser::SelectChoice::Index(i as usize));
                        }
                    } else if let Some(s) = item.as_str() {
                        choices.push(bot_browser::SelectChoice::Value(s.to_string()));
                    } else if let Some(n) = item.as_u64() {
                        choices.push(bot_browser::SelectChoice::Index(n as usize));
                    }
                }
            }
            Some(choices)
        } else {
            None
        }
    };
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if locator.is_empty() {
        return HermesToolResult::err(
            "browser_select_option",
            "Provide a ref_id, semantic locator (test_id, aria_label, role, text_anchor, name_attr), or selector identifying the select/dropdown control",
        );
    }
    if multi_choices.is_none() && label.is_none() && value.is_none() && index.is_none() {
        return HermesToolResult::err(
            "browser_select_option",
            "Provide 'option' (or 'label', 'value', 'index', or multi-select 'values'/'labels'/'indices'/'selections') specifying which dropdown item(s) to select",
        );
    }
    if is_sensitive_locator(&locator, selector) {
        return HermesToolResult::err(
            "browser_select_option",
            "Refusing to manipulate sensitive credential field via browser_select_option.",
        );
    }

    if ctx.browser_sessions.is_some() {
        let acquired =
            match resolve_and_lock_session("browser_select_option", &args, ctx, None).await {
                Ok(a) => a,
                Err(err_res) => return err_res,
            };
        let sess = acquired.session();
        let gate_info = match sess
            .prepare_step("browser_select_option", Some(locator.clone()), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_select_option", e.to_string()),
        };
        match pre_action_block_payment_or_captcha("browser_select_option", sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_select_option",
                    0,
                    Some(locator),
                    None,
                );
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_select_option",
                        resumed_snapshot,
                        Some(
                            json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true }),
                        ),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(gate_info.step_index, "browser_select_option", 0, &err);
                return HermesToolResult::err("browser_select_option", err);
            }
        }
        let backend = sess.backend();
        let baseline = capture_pre_action_baseline(backend.as_ref()).await;
        let start = Instant::now();
        let res = if let Some(ref choices) = multi_choices {
            backend.select_options_multi(&locator, choices).await
        } else {
            backend
                .select_option_locator(&locator, label, value, index)
                .await
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(outcome) => {
                let chosen = outcome
                    .extracted_text
                    .clone()
                    .or_else(|| label.map(ToString::to_string))
                    .or_else(|| value.map(ToString::to_string))
                    .or_else(|| index.map(|i| format!("#{i}")))
                    .unwrap_or_default();
                sess.emit_action_status(
                    format!("Selected {}", chosen.chars().take(24).collect::<String>()),
                    outcome.x,
                    outcome.y,
                );
                let base_val = serde_json::to_value(&outcome).unwrap_or_else(
                    |_| json!({ "ok": true, "operation": "select_option", "selected": chosen }),
                );
                let fb = observe_after_browser_action(
                    &backend,
                    &format!(
                        "Selected {:?} on {} ({elapsed_ms}ms)",
                        chosen,
                        locator.display_label()
                    ),
                    &baseline,
                    PostActionConfig {
                        initial_wait_ms: 90,
                        settle_budget_ms: 380,
                        pending_request_cap_ms: 900,
                        include_snapshot,
                        auto_snapshot_on_change: true,
                        max_elements: 80,
                        max_text_chars: 1800,
                        typed_text: None,
                        submit_key: None,
                    },
                    base_val,
                )
                .await;
                let page_url = match fb.url.clone() {
                    Some(u) if !u.is_empty() => Some(u),
                    _ => backend.current_url().await.ok(),
                };
                sess.record_click(page_url.clone(), locator.clone(), elapsed_ms);
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_select_option",
                    elapsed_ms,
                    Some(locator),
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                let mut final_output = fb.output;
                match post_action_host_enforce_and_record(
                    "browser_select_option",
                    "select_option",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_select_option", err),
                }
                attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_select_option",
                        final_output,
                        Some(fb.structured),
                    ),
                    &gate_info,
                )
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_select_option",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_select_option", e.to_string())
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_select_option", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match backend
        .select_option_locator(&locator, label, value, index)
        .await
    {
        Ok(outcome) => serialize_tool_json("browser_select_option", &outcome),
        Err(e) => HermesToolResult::err("browser_select_option", e.to_string()),
    }
}

fn hard_stop_kind_from_resumed_text(resumed: &str, origin: String) -> (String, bot_browser::HardStopKind) {
    if resumed.contains("PAYMENT_REQUIRED") {
        let r = TakeoverReason::Payment {
            origin,
            signal: "protected_payment_page".to_string(),
        };
        return (r.code().to_string(), bot_browser::HardStopKind::Takeover(r));
    }
    if resumed.contains("CAPTCHA_CHALLENGE") {
        let r = TakeoverReason::Captcha {
            origin,
            signal: "protected_captcha_page".to_string(),
        };
        return (r.code().to_string(), bot_browser::HardStopKind::Takeover(r));
    }
    if resumed.contains("AUTH_REQUIRED") {
        let r = TakeoverReason::Login {
            origin,
            signal: "protected_auth_page".to_string(),
            vault_available: false,
        };
        return (r.code().to_string(), bot_browser::HardStopKind::Takeover(r));
    }
    if resumed.contains("DOMAIN_APPROVAL") {
        let host = NormalizedOrigin::parse(&origin)
            .map(|o| o.host().to_string())
            .unwrap_or_else(|_| origin.clone());
        let r = TakeoverReason::DomainApproval {
            origin,
            host,
            is_loopback: false,
            display_warning: None,
        };
        return (r.code().to_string(), bot_browser::HardStopKind::Takeover(r));
    }
    let r = TakeoverReason::SensitiveAction {
        origin,
        description: "Protected page takeover triggered".to_string(),
    };
    (r.code().to_string(), bot_browser::HardStopKind::Takeover(r))
}

async fn check_user_control_hard_stop(
    sess: &Arc<BrowserAutomationSession>,
    step_index: usize,
    step_name: &str,
) -> Option<bot_browser::HardStopReceipt> {
    if matches!(
        sess.control_mode(),
        BrowserControlMode::UserTakeover { .. } | BrowserControlMode::WaitingForTakeover { .. }
    ) {
        let current_url = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            sess.backend().current_url(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|u| redact_url_for_trace(&u));
        let origin = current_url
            .as_deref()
            .and_then(|u| NormalizedOrigin::parse(u).ok())
            .map(|o| o.as_str().to_string())
            .unwrap_or_default();
        return Some(bot_browser::HardStopReceipt {
            code: "USER_CONTROL_ACTIVE".to_string(),
            reason: bot_browser::HardStopKind::UserControl {
                origin,
                reason: "User holds active control of this browser tab".to_string(),
            },
            step_index,
            step_name: step_name.to_string(),
            guidance: "Browser automation halted because the user has taken control of this tab. Stop immediately and wait for user handback before retrying.".to_string(),
            current_url,
        });
    }
    None
}

async fn check_protected_page_non_blocking_hard_stop(
    sess: &Arc<BrowserAutomationSession>,
    ctx: &HermesToolContext,
    guard_mode: ProtectedPageGuardMode,
    step_index: usize,
    step_name: &str,
) -> Option<bot_browser::HardStopReceipt> {
    if !should_enforce_origin_policy(ctx) {
        return None;
    }
    let backend = sess.backend();
    let live_url = tokio::time::timeout(std::time::Duration::from_secs(3), backend.current_url())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    if live_url.is_empty() || live_url.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    let signals = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        backend.inspect_page_protection_signals(),
    )
    .await
    .ok()
    .and_then(Result::ok)?;
    let true_origin = NormalizedOrigin::parse(&live_url)
        .ok()
        .map(|o| o.as_str().to_string());
    let vault_available = resolve_vault_available_for_origin(ctx, sess, true_origin.as_deref());
    let reason = signals.detect_takeover_reason(vault_available)?;
    if !should_suspend_for_protected_reason(guard_mode, &reason) {
        return None;
    }
    let code = reason.code().to_string();
    let guidance = format!(
        "{code}: Mandatory human takeover required on {}. Stop immediately and ask the user to complete this protected step directly in the browser; do NOT retry or bypass.",
        reason.origin()
    );
    if let Some(ref facts) = ctx.browser_host_facts {
        facts.record_takeover(reason.clone());
    }
    if let Some(ref ptx) = ctx.browser_parent_event_tx {
        let _ = ptx
            .send(HermesEvent::BrowserTakeoverRequired {
                subagent_session_id: ctx.browser_subagent_session_id.clone(),
                browser_session_id: sess.session_id().to_string(),
                reason: reason.clone(),
            })
            .await;
    }
    let _ = sess
        .request_structured_takeover_and_wait(&guidance, Some(reason.clone()), false, true)
        .await;
    Some(bot_browser::HardStopReceipt {
        code,
        reason: bot_browser::HardStopKind::Takeover(reason),
        step_index,
        step_name: step_name.to_string(),
        guidance,
        current_url: Some(redact_url_for_trace(&live_url)),
    })
}

fn format_hard_stop_tool_result(
    tool_name: &str,
    hs: &bot_browser::HardStopReceipt,
    total_steps: usize,
    duration_ms: u64,
    gate_opt: Option<&StepGateInfo>,
) -> HermesToolResult {
    let output = format!(
        "[HARD_STOP: {}] {tool_name} halted at step {} ({}) — partial logs quarantined:\n{}",
        hs.code,
        hs.step_index + 1,
        hs.step_name,
        hs.guidance
    );
    let structured = json!({
        "ok": false,
        "hard_stopped": true,
        "quarantined": true,
        "hard_stop": hs,
        "completed": 0,
        "total": total_steps,
        "duration_ms": duration_ms,
        "steps": [],
        "receipts": [],
        "logs": [],
        "transient_events": [],
    });
    let res = HermesToolResult::ok(tool_name, output, Some(structured));
    if let Some(gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

async fn tool_browser_batch(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(actions) = args.get("actions").and_then(|v| v.as_array()) else {
        return HermesToolResult::err("browser_batch", "Missing required 'actions' array");
    };
    if actions.is_empty() {
        return HermesToolResult::err("browser_batch", "'actions' array must not be empty");
    }
    if actions.len() > 15 {
        return HermesToolResult::err(
            "browser_batch",
            "Too many actions in a single browser_batch (max 15)",
        );
    }
    let stop_on_toast_error = args
        .get("stop_on_toast_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let stop_on_navigation = args
        .get("stop_on_navigation")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let wait_for_takeover = args
        .get("wait_for_takeover")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let (mut backend, mut sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_batch", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let gate_info = match sess.prepare_step("browser_batch", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_batch", e.to_string()),
        };
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info))
    } else {
        let backend = match resolve_fallback_backend("browser_batch", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        (backend, None, None)
    };

    let known_tabs_before = ctx
        .browser_sessions
        .as_ref()
        .map(|r| snapshot_known_accessible_tabs(r, ctx))
        .unwrap_or_default();
    let mut focus_ui_action: Option<HermesUiAction> = None;
    let overall_start = Instant::now();
    let initial_baseline = capture_pre_action_baseline(backend.as_ref()).await;
    let mut cur_seq = initial_baseline.seq;
    let mut cur_url = initial_baseline.url.clone();
    let mut quarantine = bot_browser::HardStopQuarantine::new();
    let mut step_logs: Vec<Value> = Vec::with_capacity(actions.len());
    let mut all_events: Vec<BrowserTransientEvent> = Vec::new();
    let mut advisory_notices: Vec<String> = Vec::new();
    let mut seen_event_seqs = std::collections::HashSet::new();
    let mut stopped_reason: Option<String> = None;
    let mut last_action_was_click_like = false;

    for (idx, step) in actions.iter().enumerate() {
        let kind = step
            .get("action")
            .or_else(|| step.get("type"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let is_mutating = matches!(
            kind.as_str(),
            "click" | "type" | "fill" | "select" | "select_option" | "press_key"
        );

        // P0 Security Guard: Pre-action user-control & payment/CAPTCHA enforcement BEFORE any mutation.
        if let Some((_, ref sess)) = sess_opt {
            if let Some(hs) = check_user_control_hard_stop(sess, idx, &kind).await {
                quarantine.mark_hard_stop(hs);
                break;
            }
            if is_mutating {
                if !wait_for_takeover {
                    if let Some(hs) = check_protected_page_non_blocking_hard_stop(
                        sess,
                        ctx,
                        ProtectedPageGuardMode::Navigation,
                        idx,
                        &kind,
                    )
                    .await
                    {
                        quarantine.mark_hard_stop(hs);
                        break;
                    }
                } else {
                    match pre_action_block_payment_or_captcha("browser_batch", sess, ctx).await {
                        Ok(Some(resumed_snapshot)) => {
                            let origin = NormalizedOrigin::parse(&cur_url)
                                .map(|o| o.as_str().to_string())
                                .unwrap_or_default();
                            let (code, reason) =
                                hard_stop_kind_from_resumed_text(&resumed_snapshot, origin);
                            quarantine.mark_hard_stop(bot_browser::HardStopReceipt {
                                code,
                                reason,
                                step_index: idx,
                                step_name: kind.clone(),
                                guidance: resumed_snapshot,
                                current_url: (!cur_url.is_empty())
                                    .then(|| redact_url_for_trace(&cur_url)),
                            });
                            break;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            let origin = NormalizedOrigin::parse(&cur_url)
                                .map(|o| o.as_str().to_string())
                                .unwrap_or_default();
                            let (code, reason) = hard_stop_kind_from_resumed_text(&err, origin);
                            quarantine.mark_hard_stop(bot_browser::HardStopReceipt {
                                code,
                                reason,
                                step_index: idx,
                                step_name: kind.clone(),
                                guidance: err,
                                current_url: (!cur_url.is_empty())
                                    .then(|| redact_url_for_trace(&cur_url)),
                            });
                            break;
                        }
                    }
                }
            }
            sess.emit_action_status(
                format!("Batch {}/{}: {kind}", idx + 1, actions.len()),
                step.get("x").and_then(Value::as_f64),
                step.get("y").and_then(Value::as_f64),
            );
        }

        let step_start = Instant::now();
        let mut step_desc = kind.clone();
        let mut resolved_xy: Option<(f64, f64)> = None;
        let step_res: Result<String, String> = match kind.as_str() {
            "click" => {
                last_action_was_click_like = true;
                let loc = parse_step_locator(step, true);
                let x = step.get("x").and_then(|v| v.as_f64());
                let y = step.get("y").and_then(|v| v.as_f64());
                if !loc.is_empty() {
                    step_desc = format!("click {}", loc.display_label());
                    match backend.click_locator(&loc).await {
                        Ok(outcome) => {
                            resolved_xy = outcome.x.zip(outcome.y);
                            if let Some((_, ref sess)) = sess_opt {
                                sess.record_click(
                                    (!cur_url.is_empty()).then(|| cur_url.clone()),
                                    loc,
                                    step_start.elapsed().as_millis() as u64,
                                );
                            }
                            Ok("clicked".to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    }
                } else if let (Some(px), Some(py)) = (x, y) {
                    step_desc = format!("click ({px:.0},{py:.0})");
                    resolved_xy = Some((px, py));
                    let _ = backend
                        .dispatch_pointer_event(PointerInputEvent {
                            kind: PointerEventKind::Move,
                            x: px,
                            y: py,
                            button: PointerButton::None,
                            click_count: 0,
                            delta_x: 0.0,
                            delta_y: 0.0,
                            modifiers: 0,
                        })
                        .await;
                    match backend
                        .dispatch_pointer_event(PointerInputEvent {
                            kind: PointerEventKind::Down,
                            x: px,
                            y: py,
                            button: PointerButton::Left,
                            click_count: 1,
                            delta_x: 0.0,
                            delta_y: 0.0,
                            modifiers: 0,
                        })
                        .await
                    {
                        Ok(()) => {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                            backend
                                .dispatch_pointer_event(PointerInputEvent {
                                    kind: PointerEventKind::Up,
                                    x: px,
                                    y: py,
                                    button: PointerButton::Left,
                                    click_count: 1,
                                    delta_x: 0.0,
                                    delta_y: 0.0,
                                    modifiers: 0,
                                })
                                .await
                                .map(|()| "clicked".to_string())
                                .map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    Err("click step requires a locator or (x, y)".to_string())
                }
            }
            "type" | "fill" => {
                let raw_text = step
                    .get("text")
                    .or_else(|| step.get("value"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let explicit_submit = step
                    .get("submit")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let (text, submit) = split_type_text_and_submit(raw_text, explicit_submit);
                last_action_was_click_like = submit;
                let loc = parse_step_locator(step, false);
                let raw_sel = step.get("selector").and_then(|v| v.as_str());
                if is_sensitive_locator(&loc, raw_sel) {
                    Err("Refusing to type into sensitive password/OTP/token field in browser_batch; use vault_request_card / vault_fill.".to_string())
                } else if !loc.is_empty() {
                    step_desc = format!("type into {}", loc.display_label());
                    match backend.fill_locator(&loc, text, false).await {
                        Ok(outcome) => {
                            resolved_xy = outcome.x.zip(outcome.y);
                            if submit {
                                if let Err(e) = backend
                                    .press_key_with_options("Enter", None, 0)
                                    .await
                                {
                                    Err(e.to_string())
                                } else {
                                    if let Some((_, ref sess)) = sess_opt {
                                        sess.record_fill(
                                            (!cur_url.is_empty()).then(|| cur_url.clone()),
                                            loc,
                                            text,
                                            false,
                                            None,
                                            None,
                                            step_start.elapsed().as_millis() as u64,
                                        );
                                        sess.record_press_key(
                                            (!cur_url.is_empty()).then(|| cur_url.clone()),
                                            "Enter".to_string(),
                                            0,
                                        );
                                    }
                                    Ok(format!(
                                        "typed {} char(s) and pressed Enter",
                                        text.chars().count()
                                    ))
                                }
                            } else {
                                if let Some((_, ref sess)) = sess_opt {
                                    sess.record_fill(
                                        (!cur_url.is_empty()).then(|| cur_url.clone()),
                                        loc,
                                        text,
                                        false,
                                        None,
                                        None,
                                        step_start.elapsed().as_millis() as u64,
                                    );
                                }
                                Ok(format!("typed {} char(s)", text.chars().count()))
                            }
                        }
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    Err(
                        "type step requires a locator (ref_id / selector / aria_label / name_attr)"
                            .to_string(),
                    )
                }
            }
            "select" | "select_option" => {
                last_action_was_click_like = true;
                let loc = parse_step_locator(step, false);
                let raw_sel = step.get("selector").and_then(|v| v.as_str());
                let opt_u = step
                    .get("option")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let lbl = step
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(opt_u);
                let val = step
                    .get("value")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(opt_u);
                let index = step
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                if is_sensitive_locator(&loc, raw_sel) {
                    Err("Refusing to manipulate sensitive field in browser_batch.".to_string())
                } else if loc.is_empty() {
                    Err("select step requires a locator".to_string())
                } else if lbl.is_none() && val.is_none() && index.is_none() {
                    Err("select step requires 'option', 'label', 'value', or 'index'".to_string())
                } else {
                    step_desc = format!(
                        "select {:?} on {}",
                        lbl.or(val).unwrap_or("#index"),
                        loc.display_label()
                    );
                    match backend.select_option_locator(&loc, lbl, val, index).await {
                        Ok(outcome) => {
                            resolved_xy = outcome.x.zip(outcome.y);
                            if let Some((_, ref sess)) = sess_opt {
                                sess.record_click(
                                    (!cur_url.is_empty()).then(|| cur_url.clone()),
                                    loc,
                                    step_start.elapsed().as_millis() as u64,
                                );
                            }
                            Ok(format!(
                                "selected {}",
                                outcome
                                    .extracted_text
                                    .unwrap_or_else(|| "option".to_string())
                            ))
                        }
                        Err(e) => Err(e.to_string()),
                    }
                }
            }
            "press_key" => match parse_press_key_args(step) {
                Ok(parsed) => {
                    last_action_was_click_like = parsed.resolved.is_enter
                        || parsed.resolved.key.eq_ignore_ascii_case("Escape");
                    step_desc = match &parsed.locator {
                        Some(loc) => format!(
                            "press_key {} on {}",
                            parsed.display_chord,
                            loc.display_label()
                        ),
                        None => format!("press_key {}", parsed.display_chord),
                    };
                    match backend
                        .press_key_with_options(
                            &parsed.dispatch_key,
                            parsed.locator.as_ref(),
                            parsed.modifier_mask,
                        )
                        .await
                    {
                        Ok(outcome) => {
                            resolved_xy = outcome.x.zip(outcome.y);
                            if let Some((_, ref sess)) = sess_opt {
                                sess.record_press_key(
                                    (!cur_url.is_empty()).then(|| cur_url.clone()),
                                    parsed.display_chord.clone(),
                                    step_start.elapsed().as_millis() as u64,
                                );
                            }
                            Ok(format!("pressed {}", parsed.display_chord))
                        }
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(msg) => Err(format!("press_key step: {msg}")),
            },
            "hover" => {
                last_action_was_click_like = false;
                let loc = parse_semantic_locator(step, true);
                if loc.is_empty() {
                    Err("hover step requires a locator".to_string())
                } else {
                    step_desc = format!("hover {}", loc.display_label());
                    backend
                        .hover_locator(&loc)
                        .await
                        .map(|o| {
                            resolved_xy = o.x.zip(o.y);
                            "hovered".to_string()
                        })
                        .map_err(|e| e.to_string())
                }
            }
            "scroll" => {
                last_action_was_click_like = false;
                let dx = step.get("delta_x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let dy = step
                    .get("delta_y")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(400.0);
                step_desc = format!("scroll ({dx:.0},{dy:.0})");
                backend
                    .scroll(dx, dy)
                    .await
                    .map(|_| "scrolled".to_string())
                    .map_err(|e| e.to_string())
            }
            "wait" => {
                last_action_was_click_like = false;
                let ms = step
                    .get("ms")
                    .or_else(|| step.get("timeout_ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(200)
                    .clamp(10, 3_000);
                step_desc = format!("wait {ms}ms");
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                Ok(format!("waited {ms}ms"))
            }
            "switch_tab" => {
                last_action_was_click_like = false;
                step_desc = "switch_tab".to_string();
                if let Some(ref registry) = ctx.browser_sessions {
                    let query = bot_browser::BrowserRunTabQuery {
                        label: step
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        target_id: step
                            .get("target_id")
                            .or_else(|| step.get("tab_id"))
                            .or_else(|| step.get("session_id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        index: step
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize),
                        url: step
                            .get("url")
                            .or_else(|| step.get("url_contains"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        title: step
                            .get("title")
                            .or_else(|| step.get("title_contains"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                    };
                    let reqs = requesters_for_context(registry, ctx);
                    match resolve_accessible_tab_id_flexible(
                        registry,
                        &reqs,
                        ctx.chat_id,
                        None,
                        &query,
                    )
                    .await
                    {
                        Ok(target_sid) => {
                            if let Some(next_sess) = registry.get_session(&target_sid) {
                                backend = next_sess.backend();
                                cur_url = backend.current_url().await.unwrap_or_default();
                                cur_seq = backend
                                    .host_observer_events_since(0, 1)
                                    .last()
                                    .map_or(0, |e| e.seq);
                                let next_title = backend.page_title().await.ok();
                                focus_ui_action = Some(focus_tab_in_host_and_emit(
                                    registry,
                                    &next_sess,
                                    (!cur_url.is_empty()).then(|| cur_url.clone()),
                                    next_title,
                                    ctx,
                                ));
                                if let Some((_, ref mut active_s)) = sess_opt {
                                    *active_s = next_sess;
                                }
                                Ok(format!("switched to tab '{target_sid}'"))
                            } else {
                                Err(format!("Browser tab '{target_sid}' not found"))
                            }
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    Err("switch_tab requires BrowserSessionRegistry".to_string())
                }
            }
            "wait_for_popup" => {
                last_action_was_click_like = false;
                let timeout_ms = step
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(5_000)
                    .clamp(100, 30_000);
                let auto_switch = step
                    .get("auto_switch")
                    .or_else(|| step.get("switch"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                step_desc = format!("wait_for_popup ({timeout_ms}ms)");
                let pop_res = backend.wait_for_popup(timeout_ms).await;
                if let Some(ref registry) = ctx.browser_sessions {
                    let _ = registry.sync_live_cef_popups_for_chat(ctx.chat_id);
                    let opener_sid = sess_opt
                        .as_ref()
                        .map(|(_, s)| s.session_id().to_string())
                        .unwrap_or_default();
                    let found_sid = match &pop_res {
                        Ok(pop) => parse_cef_tab_id_loose(&pop.target_id)
                            .and_then(|cid| {
                                backend
                                    .cef_surface_target()
                                    .and_then(|(h, _)| registry.find_session_id_by_cef_tab(&h, cid))
                            })
                            .or_else(|| {
                                registry
                                    .get_session(&pop.target_id)
                                    .filter(|_| {
                                        registry.can_chat_access_tab(&pop.target_id, ctx.chat_id)
                                    })
                                    .map(|_| pop.target_id.clone())
                            })
                            .or_else(|| {
                                registry
                                    .child_sessions_for_opener(&opener_sid, ctx.chat_id)
                                    .into_iter()
                                    .last()
                            }),
                        Err(_) => registry
                            .child_sessions_for_opener(&opener_sid, ctx.chat_id)
                            .into_iter()
                            .find(|sid| !known_tabs_before.contains(sid)),
                    };
                    if let Some(target_sid) = found_sid {
                        if auto_switch {
                            if let Some(next_sess) = registry.get_session(&target_sid) {
                                let (u, t) = wait_briefly_for_popup_metadata(
                                    &next_sess,
                                    String::new(),
                                    String::new(),
                                )
                                .await;
                                backend = next_sess.backend();
                                cur_url = u.clone();
                                cur_seq = backend
                                    .host_observer_events_since(0, 1)
                                    .last()
                                    .map_or(0, |e| e.seq);
                                focus_ui_action = Some(focus_tab_in_host_and_emit(
                                    registry,
                                    &next_sess,
                                    (!u.is_empty()).then_some(u),
                                    (!t.is_empty()).then_some(t),
                                    ctx,
                                ));
                                if let Some((_, ref mut active_s)) = sess_opt {
                                    *active_s = next_sess;
                                }
                                Ok(format!("popup '{target_sid}' opened and switched"))
                            } else {
                                Ok(format!("popup '{target_sid}' opened"))
                            }
                        } else {
                            Ok(format!("popup '{target_sid}' opened"))
                        }
                    } else {
                        match pop_res {
                            Ok(pop) => Ok(format!("popup '{}' opened ({})", pop.target_id, pop.url)),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                } else {
                    match pop_res {
                        Ok(pop) => Ok(format!("popup '{}' opened ({})", pop.target_id, pop.url)),
                        Err(e) => Err(e.to_string()),
                    }
                }
            }
            other => Err(format!(
                "Unsupported batch action '{other}'; use click, type, select, press_key, hover, scroll, wait, switch_tab, or wait_for_popup"
            )),
        };

        if let (Some((_, sess)), Some((rx, ry))) = (&sess_opt, resolved_xy) {
            sess.emit_action_status(
                step_desc.chars().take(32).collect::<String>(),
                Some(rx),
                Some(ry),
            );
        }

        let step_ms = step_start.elapsed().as_millis() as u64;
        match step_res {
            Ok(detail) => {
                quarantine.push_log(format!("  {}. ✅ {step_desc}: {detail}", idx + 1));
                quarantine.push_receipt(bot_browser::ActionReceipt {
                    step_index: idx,
                    action: step_desc.clone(),
                    ok: true,
                    duration_ms: step_ms,
                    url: (!cur_url.is_empty()).then(|| cur_url.clone()),
                    detail: Some(detail.clone()),
                    saved_var: None,
                    value: None,
                    popups: Vec::new(),
                    dialog: None,
                    transient_events: Vec::new(),
                });
                step_logs.push(json!({"step": idx + 1, "action": step_desc, "ok": true, "detail": detail, "duration_ms": step_ms, }));
            }
            Err(err_msg) => {
                quarantine.push_log(format!("  {}. ❌ {step_desc}: {err_msg}", idx + 1));
                step_logs.push(json!({
                    "step": idx + 1,
                    "action": step_desc,
                    "ok": false,
                    "error": err_msg,
                    "duration_ms": step_ms,
                }));
                stopped_reason = Some(format!("step {} failed: {err_msg}", idx + 1));
                break;
            }
        }

        // Fast inter-step probe to catch transient error toasts or navigation immediately.
        let is_last = idx + 1 == actions.len();
        let (init_w, settle_w, pending_w) = if is_last && last_action_was_click_like {
            (90, 420, 900)
        } else if last_action_was_click_like {
            (50, 180, 500)
        } else {
            (30, 90, 250)
        };
        let mut navigated = false;
        let mut hit_err_toast: Option<String> = None;
        if let Some(mut probe) = adaptive_post_action_probe(
            backend.as_ref(),
            cur_seq,
            &cur_url,
            init_w,
            settle_w,
            pending_w,
        )
        .await
        {
            redact_post_action_probe(&mut probe);
            cur_seq = probe.seq.max(cur_seq);
            for ev in probe.events {
                if seen_event_seqs.insert(ev.seq) {
                    if stop_on_toast_error && ev.is_error_or_warning() && hit_err_toast.is_none() {
                        hit_err_toast = Some(ev.text.clone());
                    }
                    all_events.push(ev);
                }
            }
            navigated = !cur_url.is_empty() && !probe.url.is_empty() && probe.url != cur_url;
            if !probe.url.is_empty() {
                cur_url = probe.url.clone();
            }
        }

        // P0 Security Guard: Post-action host enforcement (origin/SSRF redirect check, uploads wipe,
        // HostFacts sync, and Payment/CAPTCHA/Auth takeover with HardStopQuarantine).
        if let Some((_, ref sess)) = sess_opt {
            if is_mutating || navigated {
                let guard_mode = if is_mutating {
                    ProtectedPageGuardMode::EnforceAll
                } else {
                    ProtectedPageGuardMode::Navigation
                };
                if !wait_for_takeover {
                    if let Some(hs) = check_protected_page_non_blocking_hard_stop(
                        sess, ctx, guard_mode, idx, &kind,
                    )
                    .await
                    {
                        quarantine.mark_hard_stop(hs);
                        break;
                    }
                }
                match post_action_host_enforce_and_record(
                    "browser_batch",
                    &kind,
                    navigated,
                    if wait_for_takeover {
                        guard_mode
                    } else {
                        ProtectedPageGuardMode::ObserveOnly
                    },
                    None,
                    sess,
                    ctx,
                    (!cur_url.is_empty()).then_some(cur_url.as_str()),
                    None,
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        let origin = NormalizedOrigin::parse(&cur_url)
                            .map(|o| o.as_str().to_string())
                            .unwrap_or_default();
                        let (code, reason) =
                            hard_stop_kind_from_resumed_text(&resumed_snapshot, origin);
                        quarantine.mark_hard_stop(bot_browser::HardStopReceipt {
                            code,
                            reason,
                            step_index: idx,
                            step_name: kind.clone(),
                            guidance: resumed_snapshot,
                            current_url: (!cur_url.is_empty())
                                .then(|| redact_url_for_trace(&cur_url)),
                        });
                        break;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        if !advisory_notices.contains(&note) {
                            advisory_notices.push(note);
                        }
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => {
                        let origin = NormalizedOrigin::parse(&cur_url)
                            .map(|o| o.as_str().to_string())
                            .unwrap_or_default();
                        let (code, reason) = hard_stop_kind_from_resumed_text(&err, origin);
                        quarantine.mark_hard_stop(bot_browser::HardStopReceipt {
                            code,
                            reason,
                            step_index: idx,
                            step_name: kind.clone(),
                            guidance: err,
                            current_url: (!cur_url.is_empty())
                                .then(|| redact_url_for_trace(&cur_url)),
                        });
                        break;
                    }
                }
            }
        }

        if let Some(err_txt) = hit_err_toast {
            if !is_last {
                stopped_reason = Some(format!(
                    "stopped after step {} due to transient alert/error: {}",
                    idx + 1,
                    err_txt
                ));
                break;
            }
        }
        if stop_on_navigation && navigated && !is_last {
            stopped_reason = Some(format!(
                "stopped after step {} because page navigated to {}",
                idx + 1,
                cur_url
            ));
            break;
        }
    }

    let total_ms = overall_start.elapsed().as_millis() as u64;
    if let bot_browser::QuarantineOutput::HardStopped(hs) = quarantine.into_output() {
        if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_batch",
                total_ms,
                None,
                hs.current_url.clone(),
            );
        }
        return format_hard_stop_tool_result(
            "browser_batch",
            &hs,
            actions.len(),
            total_ms,
            gate_opt.as_ref(),
        );
    }

    let viewport_opts = bot_browser::SnapshotCaptureOptions::viewport();
    let snapshot_opt = if include_snapshot {
        match tokio::time::timeout(
            std::time::Duration::from_millis(4000),
            backend.snapshot_dom_with_options(&viewport_opts),
        )
        .await
        {
            Ok(Ok(mut snap)) => {
                redact_snapshot_for_observation(&mut snap);
                for ev in &snap.transient_events {
                    if (initial_baseline.seq == 0 || ev.seq > initial_baseline.seq)
                        && seen_event_seqs.insert(ev.seq)
                    {
                        all_events.push(ev.clone());
                    }
                }
                Some(snap)
            }
            _ => None,
        }
    } else {
        None
    };

    let mut out = String::with_capacity(1024);
    let completed = step_logs
        .iter()
        .filter(|s| s.get("ok").and_then(Value::as_bool) == Some(true))
        .count();
    out.push_str(&format!(
        "Executed browser_batch: {completed}/{} action(s) succeeded ({total_ms}ms)",
        actions.len()
    ));
    if let Some(ref reason) = stopped_reason {
        out.push_str(&format!(" — {reason}"));
    }
    out.push('\n');
    for log in &step_logs {
        let n = log.get("step").and_then(Value::as_u64).unwrap_or(0);
        let act = log.get("action").and_then(Value::as_str).unwrap_or("");
        if log.get("ok").and_then(Value::as_bool) == Some(true) {
            let det = log.get("detail").and_then(Value::as_str).unwrap_or("ok");
            out.push_str(&format!("  {n}. ✅ {act}: {det}\n"));
        } else {
            let err = log.get("error").and_then(Value::as_str).unwrap_or("failed");
            out.push_str(&format!("  {n}. ❌ {act}: {err}\n"));
        }
    }
    let opened_popups = if let Some((_, ref sess)) = sess_opt {
        collect_new_popups_after_action(sess, ctx, &known_tabs_before).await
    } else {
        Vec::new()
    };
    if !opened_popups.is_empty() {
        let switched_id = focus_ui_action
            .as_ref()
            .and_then(|a| a.payload.get("session_id").and_then(Value::as_str));
        out.push_str(&format_opened_popups_block(&opened_popups, switched_id));
    }
    if !all_events.is_empty() {
        out.push_str(&format_transient_events_block(
            &all_events,
            "⚡ Transient / Alert Messages (captured during batch):",
        ));
    }
    if let Some(ref snap) = snapshot_opt {
        if let Some(ref dlg) = snap.active_dialog {
            out.push_str(&format!("⚠️ Active Browser Dialog: {dlg}\n"));
        }
        if !snap.inline_errors.is_empty() {
            out.push_str("⚠️ Inline Validation Errors:\n");
            for err in &snap.inline_errors {
                out.push_str(&format!("- {err}\n"));
            }
        }
        out.push('\n');
        out.push_str(&format_snapshot_compact_for_llm(snap, 80, 1800, true));
    }
    for note in &advisory_notices {
        out.push_str(&format!("\n{note}\n"));
    }

    let final_url = snapshot_opt
        .as_ref()
        .map(|s| s.url.clone())
        .filter(|u| !u.is_empty())
        .or_else(|| (!cur_url.is_empty()).then_some(cur_url.clone()));
    let final_title = snapshot_opt
        .as_ref()
        .map(|s| s.title.clone())
        .filter(|t| !t.is_empty());

    if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
        sess.emit_step_completed(
            gate_info.step_index,
            "browser_batch",
            total_ms,
            None,
            final_url.clone(),
        );
        emit_session_live_frame_with_title(
            sess,
            final_url.as_deref(),
            final_title.as_deref(),
            "浏览器运行中",
            false,
            None,
            None,
        )
        .await;
    }

    let structured = json!({
        "ok": stopped_reason.is_none() || completed > 0,
        "completed": completed,
        "total": actions.len(),
        "duration_ms": total_ms,
        "stopped_reason": stopped_reason,
        "steps": step_logs,
        "transient_events": all_events,
        "opened_popups": opened_popups,
        "url": final_url,
        "title": final_title,
    });
    let mut res = HermesToolResult::ok(
        "browser_batch",
        out.trim_end().to_string(),
        Some(structured),
    );
    if let Some(act) = focus_ui_action {
        res = res.with_ui_action(act);
    }
    if let Some(ref gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

#[derive(Debug, Clone, Serialize)]
struct DiscoveredPopupSummary {
    tab_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    opener_tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cef_tab_id: Option<u64>,
    url: String,
    title: String,
}

fn parse_cef_tab_id_loose(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(id) = trimmed.parse::<u64>() {
        return Some(id);
    }
    for prefix in ["cef-tab-", "cef_tab_", "atab_pop_", "tab_cef_"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Ok(id) = rest.parse::<u64>() {
                return Some(id);
            }
        }
    }
    None
}

fn requesters_for_context(
    registry: &super::browser_session::BrowserSessionRegistry,
    ctx: &HermesToolContext,
) -> Vec<String> {
    ctx.user_id
        .map(|uid| vec![uid.to_string()])
        .or_else(|| registry.default_extension_member_id().map(|m| vec![m]))
        .unwrap_or_default()
}

fn ensure_session_sandbox_bound(
    sess: &BrowserAutomationSession,
    ctx: &HermesToolContext,
    is_isolated_subagent: bool,
) -> Result<Arc<bot_browser::SessionSandbox>, String> {
    let orch_opt = resolve_orchestrator_for_session(ctx, sess);
    let sandbox = match ctx
        .browser_sandbox
        .clone()
        .or_else(|| sess.backend().bound_sandbox())
        .or_else(|| {
            orch_opt
                .as_ref()
                .and_then(|o| o.session_sandbox(sess.session_id()))
        }) {
        Some(sb) => sb,
        None if !is_isolated_subagent => {
            let base_dir = ctx.workspace_root.join(".fabushi_browser_sandbox");
            match bot_browser::SessionSandbox::new(&base_dir, sess.session_id()) {
                Ok(sb) => Arc::new(sb),
                Err(e) => {
                    return Err(format!("Failed creating isolated browser upload sandbox: {e}"));
                }
            }
        }
        None => {
            return Err("No isolated SessionSandbox bound to this browser session".to_string());
        }
    };
    if let Some(ref orch) = orch_opt {
        orch.bind_session_sandbox(sess.session_id(), Arc::clone(&sandbox));
    }
    sess.backend().bind_sandbox(Arc::clone(&sandbox));
    Ok(sandbox)
}

fn focus_tab_in_host_and_emit(
    registry: &super::browser_session::BrowserSessionRegistry,
    sess: &BrowserAutomationSession,
    url: Option<String>,
    title: Option<String>,
    ctx: &HermesToolContext,
) -> HermesUiAction {
    let sid = sess.session_id().to_string();
    registry.set_active_session_id(Some(sid.clone()));
    if let Some((host, cef_tid)) = sess.backend().cef_surface_target() {
        host.focus_tab(cef_tid);
    }
    registry.emit_tab_focused(sid.clone(), url, title);
    let ui_action = HermesUiAction {
        action_type: "browser_tab_focused".to_string(),
        payload: json!({ "session_id": sid }),
    };
    ctx.emit_ui(&ui_action);
    ui_action
}

fn snapshot_known_accessible_tabs(
    registry: &super::browser_session::BrowserSessionRegistry,
    ctx: &HermesToolContext,
) -> std::collections::HashSet<String> {
    let _ = registry.sync_live_cef_popups_for_chat(ctx.chat_id);
    let reqs = requesters_for_context(registry, ctx);
    registry
        .list_merged_tabs_for_chat(&reqs, ctx.chat_id)
        .into_iter()
        .map(|t| t.tab_id)
        .collect()
}

async fn wait_briefly_for_popup_metadata(
    sess: &BrowserAutomationSession,
    initial_url: String,
    initial_title: String,
) -> (String, String) {
    let mut url = initial_url;
    let mut title = initial_title;
    let backend = sess.backend();
    let deadline = Instant::now() + std::time::Duration::from_millis(350);
    loop {
        let url_blank = url.trim().is_empty() || url.eq_ignore_ascii_case("about:blank");
        if url_blank {
            if let Ok(Ok(u)) = tokio::time::timeout(
                std::time::Duration::from_millis(120),
                backend.current_url(),
            )
            .await
            {
                if !u.trim().is_empty() {
                    url = u;
                }
            }
        }
        if title.trim().is_empty() {
            if let Ok(Ok(t)) = tokio::time::timeout(
                std::time::Duration::from_millis(120),
                backend.page_title(),
            )
            .await
            {
                if !t.trim().is_empty() {
                    title = t;
                }
            }
        }
        let still_blank = url.trim().is_empty() || url.eq_ignore_ascii_case("about:blank");
        if !still_blank || Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(70)).await;
    }
    (url, title)
}

async fn collect_new_popups_after_action(
    sess: &BrowserAutomationSession,
    ctx: &HermesToolContext,
    known_tab_ids: &std::collections::HashSet<String>,
) -> Vec<DiscoveredPopupSummary> {
    let raw_events = sess.backend().take_recent_popups();
    let mut out: Vec<DiscoveredPopupSummary> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    if let Some(ref registry) = ctx.browser_sessions {
        let adopted = registry.sync_live_cef_popups_for_chat(ctx.chat_id);
        for item in adopted {
            if (item.newly_registered || !known_tab_ids.contains(&item.session_id))
                && seen_ids.insert(item.session_id.clone())
            {
                let (url, title) = if let Some(child_sess) = registry.get_session(&item.session_id)
                {
                    wait_briefly_for_popup_metadata(&child_sess, item.url, item.title).await
                } else {
                    (item.url, item.title)
                };
                out.push(DiscoveredPopupSummary {
                    tab_id: item.session_id,
                    opener_tab_id: Some(item.opener_session_id),
                    cef_tab_id: item.cef_tab_id,
                    url: redact_url_for_trace(&url),
                    title,
                });
            }
        }

        // Also detect WKWebView or desktop-registered child tabs that appeared during the action.
        for child_sid in registry.child_sessions_for_opener(sess.session_id(), ctx.chat_id) {
            if !known_tab_ids.contains(&child_sid) && seen_ids.insert(child_sid.clone()) {
                let (url, title, cef_tid) = if let Some(child_sess) = registry.get_session(&child_sid)
                {
                    let tid = child_sess.backend().cef_surface_target().map(|(_, t)| t);
                    let (u, t) =
                        wait_briefly_for_popup_metadata(&child_sess, String::new(), String::new())
                            .await;
                    (u, t, tid)
                } else {
                    (String::new(), String::new(), None)
                };
                out.push(DiscoveredPopupSummary {
                    tab_id: child_sid,
                    opener_tab_id: Some(sess.session_id().to_string()),
                    cef_tab_id: cef_tid,
                    url: redact_url_for_trace(&url),
                    title,
                });
            }
        }

        // Check any raw PopupEvent emitted directly by the backend that wasn't matched yet.
        let host_opt = sess.backend().cef_surface_target().map(|(h, _)| h);
        for ev in raw_events {
            let parsed_cef = parse_cef_tab_id_loose(&ev.target_id);
            let mapped_sid = parsed_cef
                .and_then(|cid| {
                    host_opt
                        .as_ref()
                        .and_then(|h| registry.find_session_id_by_cef_tab(h, cid))
                })
                .or_else(|| {
                    registry
                        .get_session(&ev.target_id)
                        .filter(|_| registry.can_chat_access_tab(&ev.target_id, ctx.chat_id))
                        .map(|_| ev.target_id.clone())
                })
                .unwrap_or_else(|| ev.target_id.clone());
            if seen_ids.insert(mapped_sid.clone()) {
                let (url, title) = if let Some(child_sess) = registry.get_session(&mapped_sid) {
                    wait_briefly_for_popup_metadata(&child_sess, ev.url, ev.title).await
                } else {
                    (ev.url, ev.title)
                };
                out.push(DiscoveredPopupSummary {
                    tab_id: mapped_sid,
                    opener_tab_id: Some(sess.session_id().to_string()),
                    cef_tab_id: parsed_cef,
                    url: redact_url_for_trace(&url),
                    title,
                });
            }
        }
    } else {
        for ev in raw_events {
            if seen_ids.insert(ev.target_id.clone()) {
                out.push(DiscoveredPopupSummary {
                    tab_id: ev.target_id.clone(),
                    opener_tab_id: ev.opener_target_id,
                    cef_tab_id: parse_cef_tab_id_loose(&ev.target_id),
                    url: redact_url_for_trace(&ev.url),
                    title: ev.title,
                });
            }
        }
    }

    out
}

fn format_opened_popups_block(
    popups: &[DiscoveredPopupSummary],
    auto_switched_to: Option<&str>,
) -> String {
    if popups.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n🪟 New Browser Tab / Popup Opened:\n");
    for p in popups {
        let title_str = if p.title.trim().is_empty() {
            "(loading)"
        } else {
            p.title.as_str()
        };
        let url_str = if p.url.trim().is_empty() {
            "about:blank"
        } else {
            p.url.as_str()
        };
        s.push_str(&format!(
            "- tab_id={} title={:?} url={}\n",
            p.tab_id, title_str, url_str
        ));
    }
    if let Some(switched_id) = auto_switched_to {
        s.push_str(&format!(
            "✅ Automatically switched active browser tab to '{}' (snapshot below reflects the new tab).\n",
            switched_id
        ));
    } else if let Some(first) = popups.last() {
        s.push_str(&format!(
            "👉 To work in this new tab, call `browser_tabs(action=\"switch\", tab_id=\"{}\")` or `browser_run` with `{{\"action\": \"switch_tab\", \"target_id\": \"{}\"}}` (or `\"label\": \"latest\"`).\n",
            first.tab_id, first.tab_id
        ));
    }
    s
}

async fn resolve_accessible_tab_id_flexible(
    registry: &super::browser_session::BrowserSessionRegistry,
    requesters: &[String],
    caller_chat_id: Option<i64>,
    space_id: Option<&str>,
    query: &bot_browser::BrowserRunTabQuery,
) -> Result<String, String> {
    let _ = registry.sync_live_cef_popups_for_chat(caller_chat_id);
    let tabs = registry.list_merged_tabs_for_chat(requesters, caller_chat_id);
    if tabs.is_empty() {
        return Err("No accessible browser tabs are currently open for this chat.".to_string());
    }

    let lbl_opt = query
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tid_opt = query
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url_opt = query
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title_opt = query
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let active_id = registry.active_session_id_for_chat(caller_chat_id);
    let is_accessible = |sid: &str| tabs.iter().any(|t| t.tab_id == sid);

    // 1. Direct tab_id / ledger label resolution (strictly within accessible tabs).
    for cand in [tid_opt, lbl_opt].into_iter().flatten() {
        if is_accessible(cand) {
            return Ok(cand.to_string());
        }
        let via_ledger = registry.resolve_tab_or_label(space_id, cand);
        if !via_ledger.is_empty() && is_accessible(&via_ledger) {
            return Ok(via_ledger);
        }
        if let Some(suffix) = cand.strip_prefix("wkpop_") {
            let alt = format!("atab_wkpop_{suffix}");
            if is_accessible(&alt) {
                return Ok(alt);
            }
        } else if let Some(suffix) = cand.strip_prefix("atab_wkpop_") {
            let alt = format!("wkpop_{suffix}");
            if is_accessible(&alt) {
                return Ok(alt);
            }
        }
        if cand.starts_with("chrome:") {
            // Allow explicitly referencing an eligible shared Chrome extension tab even if not yet cached.
            if tabs.iter().any(|t| t.tab_id == cand) {
                return Ok(cand.to_string());
            }
        }
    }

    // 2. Match by CEF tab ID (`cef-tab-7`, `7`, `atab_pop_7`, etc.).
    for cand in [tid_opt, lbl_opt].into_iter().flatten() {
        if let Some(cef_tid) = parse_cef_tab_id_loose(cand) {
            for tab in &tabs {
                if let Some(sess) = registry.get_session(&tab.tab_id) {
                    if sess
                        .backend()
                        .cef_surface_target()
                        .is_some_and(|(_, t)| t == cef_tid)
                    {
                        return Ok(tab.tab_id.clone());
                    }
                }
            }
        }
    }

    // 3. Smart relative/popup keywords (`latest`, `newest`, `popup`, `last`, `opener`, `previous`, `first`, `main`, `next`).
    let resolve_keyword = |kw: &str| -> Option<String> {
        match kw.to_ascii_lowercase().as_str() {
            "latest" | "newest" | "popup" | "new" | "last" => {
                // Prefer a popup/child tab different from the currently active tab.
                tabs.iter()
                    .rev()
                    .find(|t| {
                        active_id.as_deref() != Some(t.tab_id.as_str())
                            && registry.tab_opener(&t.tab_id).is_some()
                    })
                    .or_else(|| {
                        tabs.iter()
                            .rev()
                            .find(|t| active_id.as_deref() != Some(t.tab_id.as_str()))
                    })
                    .or_else(|| tabs.last())
                    .map(|t| t.tab_id.clone())
            }
            "opener" | "parent" | "previous" | "prev" | "back" => {
                if let Some(ref cur) = active_id {
                    if let Some(opener) = registry.tab_opener(cur) {
                        if is_accessible(&opener) {
                            return Some(opener);
                        }
                    }
                    if let Some(pos) = tabs.iter().position(|t| &t.tab_id == cur) {
                        if pos > 0 {
                            return Some(tabs[pos - 1].tab_id.clone());
                        }
                    }
                }
                tabs.first().map(|t| t.tab_id.clone())
            }
            "first" | "main" | "primary" => tabs.first().map(|t| t.tab_id.clone()),
            "next" => {
                if let Some(ref cur) = active_id {
                    if let Some(pos) = tabs.iter().position(|t| &t.tab_id == cur) {
                        return Some(tabs[(pos + 1) % tabs.len()].tab_id.clone());
                    }
                }
                tabs.last().map(|t| t.tab_id.clone())
            }
            _ => None,
        }
    };
    for cand in [lbl_opt, tid_opt].into_iter().flatten() {
        if let Some(found) = resolve_keyword(cand) {
            return Ok(found);
        }
    }

    // 4. Match `p1`, `p2`, ... 1-based shorthand when no TaskSpace ledger is attached.
    for cand in [lbl_opt, tid_opt].into_iter().flatten() {
        if let Some(rest) = cand.strip_prefix('p').or_else(|| cand.strip_prefix('P')) {
            if let Ok(one_based) = rest.parse::<usize>() {
                if one_based >= 1 && one_based <= tabs.len() {
                    return Ok(tabs[one_based - 1].tab_id.clone());
                }
            }
        }
    }

    // 5. Fetch live URL/title for accessible tabs for substring matching & diagnostics.
    let mut enriched: Vec<(String, String, String)> = Vec::with_capacity(tabs.len());
    for tab in &tabs {
        let mut u = tab.url.clone().unwrap_or_default();
        let mut t = tab.title.clone().unwrap_or_default();
        if !tab.is_chrome_extension {
            if let Some(sess) = registry.get_session(&tab.tab_id) {
                let backend = sess.backend();
                if u.is_empty() {
                    if let Ok(Ok(live_u)) = tokio::time::timeout(
                        std::time::Duration::from_millis(400),
                        backend.current_url(),
                    )
                    .await
                    {
                        u = live_u;
                    }
                }
                if t.is_empty() {
                    if let Ok(Ok(live_t)) = tokio::time::timeout(
                        std::time::Duration::from_millis(400),
                        backend.page_title(),
                    )
                    .await
                    {
                        t = live_t;
                    }
                }
            }
        }
        enriched.push((tab.tab_id.clone(), u, t));
    }

    if let Some(url_needle) = url_opt {
        let low = url_needle.to_ascii_lowercase();
        if let Some((sid, _, _)) = enriched
            .iter()
            .rev()
            .find(|(_, u, _)| u.to_ascii_lowercase().contains(&low))
        {
            return Ok(sid.clone());
        }
    }
    if let Some(title_needle) = title_opt {
        let low = title_needle.to_ascii_lowercase();
        if let Some((sid, _, _)) = enriched
            .iter()
            .rev()
            .find(|(_, _, t)| t.to_ascii_lowercase().contains(&low))
        {
            return Ok(sid.clone());
        }
    }
    if let Some(idx) = query.index {
        if let Some(tab) = tabs.get(idx) {
            return Ok(tab.tab_id.clone());
        }
    }
    if let Some(needle) = lbl_opt.or(tid_opt) {
        let low = needle.to_ascii_lowercase();
        if let Some((sid, _, _)) = enriched.iter().rev().find(|(_, u, t)| {
            t.to_ascii_lowercase().contains(&low) || u.to_ascii_lowercase().contains(&low)
        }) {
            return Ok(sid.clone());
        }
    }
    if lbl_opt.is_none()
        && tid_opt.is_none()
        && url_opt.is_none()
        && title_opt.is_none()
        && query.index.is_none()
    {
        if let Some(found) = resolve_keyword("popup") {
            return Ok(found);
        }
    }

    let avail: Vec<String> = enriched
        .iter()
        .enumerate()
        .map(|(i, (sid, u, t))| {
            let label_hint = registry
                .find_tab_ledger_membership(sid)
                .map(|(_, l, _)| l)
                .unwrap_or_else(|| format!("p{}", i + 1));
            format!(
                "{label_hint}:{sid} title={:?} url={}",
                t,
                redact_url_for_trace(u)
            )
        })
        .collect();
    Err(format!(
        "Could not resolve target browser tab; available accessible tabs: [{}]",
        avail.join("; ")
    ))
}

struct RegistryBrowserRunTabHost {
    registry: Arc<super::browser_session::BrowserSessionRegistry>,
    orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    chat_id: Option<i64>,
    requesters: Vec<String>,
    active_sess: Arc<crate::sync_lock::RwLock<Arc<BrowserAutomationSession>>>,
    host_facts: Option<Arc<bot_browser::HostFactsCollector>>,
}

impl RegistryBrowserRunTabHost {
    async fn build_tab_info(
        &self,
        sid: &str,
        fallback_label: String,
        active_id: Option<&str>,
    ) -> bot_browser::BrowserRunTabInfo {
        let mut url = String::new();
        let mut title = String::new();
        let mut cef_tab_id = None;
        if let Some(sess) = self.registry.get_session(sid) {
            let backend = sess.backend();
            cef_tab_id = backend.cef_surface_target().map(|(_, t)| t);
            if let Ok(Ok(u)) =
                tokio::time::timeout(std::time::Duration::from_millis(350), backend.current_url())
                    .await
            {
                url = u;
            }
            if let Ok(Ok(t)) =
                tokio::time::timeout(std::time::Duration::from_millis(350), backend.page_title())
                    .await
            {
                title = t;
            }
        }
        let label = self
            .registry
            .find_tab_ledger_membership(sid)
            .map(|(_, l, _)| l)
            .unwrap_or(fallback_label);
        bot_browser::BrowserRunTabInfo {
            tab_id: sid.to_string(),
            label,
            url,
            title,
            opener_tab_id: self.registry.tab_opener(sid),
            cef_tab_id,
            active: active_id == Some(sid),
            opened_by: self.registry.tab_origin(sid),
        }
    }
}

#[async_trait::async_trait]
impl bot_browser::BrowserRunTabHost for RegistryBrowserRunTabHost {
    async fn list_tabs(&self) -> Vec<bot_browser::BrowserRunTabInfo> {
        let _ = self.registry.sync_live_cef_popups_for_chat(self.chat_id);
        let tabs = self
            .registry
            .list_merged_tabs_for_chat(&self.requesters, self.chat_id);
        let active_id = self.registry.active_session_id_for_chat(self.chat_id);
        let mut out = Vec::with_capacity(tabs.len());
        for (idx, tab) in tabs.into_iter().enumerate() {
            let mut info = self
                .build_tab_info(&tab.tab_id, format!("p{}", idx + 1), active_id.as_deref())
                .await;
            if info.url.is_empty() {
                if let Some(u) = tab.url {
                    info.url = u;
                }
            }
            if info.title.is_empty() {
                if let Some(t) = tab.title {
                    info.title = t;
                }
            }
            out.push(info);
        }
        out
    }

    async fn open_tab(
        &self,
        url: Option<&str>,
    ) -> Result<bot_browser::ResolvedRunTab, BotBrowserError> {
        let new_tab_id = format!("atab_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let opener_sess = self.active_sess.read().clone();
        let opener_sid = opener_sess.session_id().to_string();
        let origin_hint = url.and_then(|u| NormalizedOrigin::parse(u).ok());
        let sess = self
            .registry
            .resolve_session_for_chat(
                Some(&new_tab_id),
                &new_tab_id,
                self.chat_id,
                self.orchestrator.as_ref(),
                None,
                origin_hint.as_ref(),
            )
            .await?;
        if let Some(sb) = opener_sess.backend().bound_sandbox() {
            sess.backend().bind_sandbox(sb);
        }
        self.registry.mark_tab_origin(&new_tab_id, PageOrigin::Agent);
        self.registry
            .set_tab_visibility(new_tab_id.clone(), self.chat_id, true);
        self.registry
            .record_tab_opener(new_tab_id.clone(), opener_sid.clone());
        if let Some((space_id, _, _)) = self.registry.find_tab_ledger_membership(&opener_sid) {
            let _ = self
                .registry
                .add_tab_to_space(&space_id, &new_tab_id, PageOrigin::Agent);
        }
        if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
            sess.backend().navigate(u).await?;
        }
        *self.active_sess.write() = Arc::clone(&sess);
        self.registry.set_active_session_id(Some(new_tab_id.clone()));
        if let Some((host, tid)) = sess.backend().cef_surface_target() {
            host.focus_tab(tid);
        }
        let info = self
            .build_tab_info(&new_tab_id, String::new(), Some(&new_tab_id))
            .await;
        self.registry.emit_tab_focused(
            new_tab_id,
            (!info.url.is_empty()).then(|| info.url.clone()),
            (!info.title.is_empty()).then(|| info.title.clone()),
        );
        Ok(bot_browser::ResolvedRunTab {
            info,
            backend: sess.backend(),
        })
    }

    async fn switch_tab(
        &self,
        query: &bot_browser::BrowserRunTabQuery,
    ) -> Result<bot_browser::ResolvedRunTab, BotBrowserError> {
        let resolved_sid = resolve_accessible_tab_id_flexible(
            &self.registry,
            &self.requesters,
            self.chat_id,
            None,
            query,
        )
        .await
        .map_err(BotBrowserError::ScriptReplay)?;

        let sess = if let Some(existing) = self.registry.get_session(&resolved_sid) {
            existing
        } else if resolved_sid.starts_with("chrome:") {
            self.registry.resolve_chrome_extension_session(
                &self.requesters,
                &resolved_sid,
                self.host_facts.clone(),
            )?
        } else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "Browser tab '{resolved_sid}' is no longer open"
            )));
        };

        *self.active_sess.write() = Arc::clone(&sess);
        self.registry
            .set_active_session_id(Some(resolved_sid.clone()));
        if let Some((host, tid)) = sess.backend().cef_surface_target() {
            host.focus_tab(tid);
        }
        let info = self
            .build_tab_info(&resolved_sid, String::new(), Some(&resolved_sid))
            .await;
        self.registry.emit_tab_focused(
            resolved_sid,
            (!info.url.is_empty()).then(|| info.url.clone()),
            (!info.title.is_empty()).then(|| info.title.clone()),
        );
        Ok(bot_browser::ResolvedRunTab {
            info,
            backend: sess.backend(),
        })
    }

    async fn close_tab(
        &self,
        query: &bot_browser::BrowserRunTabQuery,
    ) -> Result<bot_browser::BrowserRunTabInfo, BotBrowserError> {
        let resolved_sid = resolve_accessible_tab_id_flexible(
            &self.registry,
            &self.requesters,
            self.chat_id,
            None,
            query,
        )
        .await
        .map_err(BotBrowserError::ScriptReplay)?;

        if self.registry.is_tab_protected_from_close(&resolved_sid) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "Refusing to close user-opened or protected tab '{resolved_sid}'"
            )));
        }
        let info = self
            .build_tab_info(&resolved_sid, String::new(), None)
            .await;
        if let Some(sess) = self.registry.get_session(&resolved_sid) {
            let _ = sess.backend().close().await;
        }
        self.registry.record_tab_closed_in_ledgers(&resolved_sid);
        let _ = self.registry.unregister_backend(&resolved_sid);
        if let Some(orch) = self
            .orchestrator
            .as_ref()
            .cloned()
            .or_else(|| self.registry.orchestrator())
        {
            let _ = orch.close_session(&resolved_sid).await;
            let _ = orch.unbind_session_profile(&resolved_sid);
        }
        Ok(info)
    }

    async fn adopt_popup(
        &self,
        opener_tab_id: &str,
        popup: &bot_browser::types::PopupEvent,
    ) -> Option<bot_browser::ResolvedRunTab> {
        let _ = self.registry.sync_live_cef_popups_for_chat(self.chat_id);
        let parsed_cef = parse_cef_tab_id_loose(&popup.target_id);
        let opener_sess = self
            .registry
            .get_session(opener_tab_id)
            .unwrap_or_else(|| self.active_sess.read().clone());

        let child_sid = if let (Some((host, _)), Some(cid)) =
            (opener_sess.backend().cef_surface_target(), parsed_cef)
        {
            self.registry.find_session_id_by_cef_tab(&host, cid)
        } else {
            None
        }
        .or_else(|| {
            self.registry
                .get_session(&popup.target_id)
                .filter(|_| self.registry.can_chat_access_tab(&popup.target_id, self.chat_id))
                .map(|_| popup.target_id.clone())
        })
        .or_else(|| {
            self.registry
                .child_sessions_for_opener(opener_sess.session_id(), self.chat_id)
                .into_iter()
                .last()
        })?;

        let child_sess = self.registry.get_session(&child_sid)?;
        if !self.registry.can_chat_access_tab(&child_sid, self.chat_id) {
            return None;
        }
        self.registry
            .record_tab_opener(child_sid.clone(), opener_sess.session_id().to_string());
        if child_sess.backend().bound_sandbox().is_none() {
            if let Some(sb) = opener_sess.backend().bound_sandbox() {
                child_sess.backend().bind_sandbox(sb);
            }
        }
        let mut info = self
            .build_tab_info(&child_sid, String::new(), None)
            .await;
        if info.url.is_empty() && !popup.url.is_empty() {
            info.url = popup.url.clone();
        }
        if info.title.is_empty() && !popup.title.is_empty() {
            info.title = popup.title.clone();
        }
        Some(bot_browser::ResolvedRunTab {
            info,
            backend: child_sess.backend(),
        })
    }

    async fn on_active_tab_changed(&self, tab: &bot_browser::ResolvedRunTab) {
        if let Some(sess) = self.registry.get_session(&tab.info.tab_id) {
            *self.active_sess.write() = Arc::clone(&sess);
            if let Some((host, tid)) = sess.backend().cef_surface_target() {
                host.focus_tab(tid);
            }
        }
        self.registry
            .set_active_session_id(Some(tab.info.tab_id.clone()));
        self.registry.emit_tab_focused(
            tab.info.tab_id.clone(),
            (!tab.info.url.is_empty()).then(|| tab.info.url.clone()),
            (!tab.info.title.is_empty()).then(|| tab.info.title.clone()),
        );
    }
}

struct CodeHostTabState {
    next_label_num: u64,
    label_to_sid: std::collections::BTreeMap<String, String>,
    sid_to_label: std::collections::HashMap<String, String>,
}

struct RegistryBrowserCodeHost {
    registry: Arc<super::browser_session::BrowserSessionRegistry>,
    orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    chat_id: Option<i64>,
    requesters: Vec<String>,
    active_sess: Arc<crate::sync_lock::RwLock<Arc<BrowserAutomationSession>>>,
    default_space_id: u64,
    default_space_name: String,
    sandbox: Option<Arc<bot_browser::SessionSandbox>>,
    host_facts: Option<Arc<bot_browser::HostFactsCollector>>,
    state: crate::sync_lock::RwLock<CodeHostTabState>,
}

impl RegistryBrowserCodeHost {
    #[allow(clippy::too_many_arguments)]
    fn new(
        registry: Arc<super::browser_session::BrowserSessionRegistry>,
        orchestrator: Option<Arc<BotBrowserOrchestrator>>,
        chat_id: Option<i64>,
        requesters: Vec<String>,
        active_sess: Arc<crate::sync_lock::RwLock<Arc<BrowserAutomationSession>>>,
        initial_sid: String,
        default_space_id: u64,
        default_space_name: String,
        sandbox: Option<Arc<bot_browser::SessionSandbox>>,
        host_facts: Option<Arc<bot_browser::HostFactsCollector>>,
    ) -> Self {
        let mut label_to_sid = std::collections::BTreeMap::new();
        let mut sid_to_label = std::collections::HashMap::new();
        label_to_sid.insert("p1".to_string(), initial_sid.clone());
        sid_to_label.insert(initial_sid, "p1".to_string());
        let host = Self {
            registry,
            orchestrator,
            chat_id,
            requesters,
            active_sess,
            default_space_id,
            default_space_name,
            sandbox,
            host_facts,
            state: crate::sync_lock::RwLock::new(CodeHostTabState {
                next_label_num: 2,
                label_to_sid,
                sid_to_label,
            }),
        };
        host.sync_accessible_tabs();
        host
    }

    fn sync_accessible_tabs(&self) -> Vec<(String, String)> {
        let _ = self.registry.sync_live_cef_popups_for_chat(self.chat_id);
        let tabs = self
            .registry
            .list_merged_tabs_for_chat(&self.requesters, self.chat_id);
        let mut st = self.state.write();
        for tab in &tabs {
            if !st.sid_to_label.contains_key(&tab.tab_id) {
                let lbl = loop {
                    let c = format!("p{}", st.next_label_num);
                    st.next_label_num += 1;
                    if !st.label_to_sid.contains_key(&c) {
                        break c;
                    }
                };
                st.label_to_sid.insert(lbl.clone(), tab.tab_id.clone());
                st.sid_to_label.insert(tab.tab_id.clone(), lbl);
            }
        }
        st.label_to_sid
            .iter()
            .filter(|(_, sid)| {
                self.registry.get_session(sid).is_some()
                    && self.registry.can_chat_access_tab(sid, self.chat_id)
            })
            .map(|(lbl, sid)| (lbl.clone(), sid.clone()))
            .collect()
    }

    fn assign_or_get_label(&self, sid: &str) -> String {
        let mut st = self.state.write();
        if let Some(existing) = st.sid_to_label.get(sid) {
            return existing.clone();
        }
        let lbl = loop {
            let c = format!("p{}", st.next_label_num);
            st.next_label_num += 1;
            if !st.label_to_sid.contains_key(&c) {
                break c;
            }
        };
        st.label_to_sid.insert(lbl.clone(), sid.to_string());
        st.sid_to_label.insert(sid.to_string(), lbl.clone());
        lbl
    }
}

#[async_trait::async_trait]
impl bot_browser::BrowserCodeHost for RegistryBrowserCodeHost {
    async fn default_space(
        &self,
        preferred_space_id: Option<u64>,
        preferred_space_name: Option<&str>,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let space_id = preferred_space_id.unwrap_or(self.default_space_id);
        let name = preferred_space_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_space_name)
            .to_string();
        let summaries = self.list_pages(space_id).await?;
        let pages = summaries
            .into_iter()
            .map(|p| bot_browser::RoundStatusPage {
                label: p.label,
                title: p.title,
                target_id: p.target_id,
                opened_by: p.opened_by,
                created_in_task: p.created_in_task,
            })
            .collect();
        Ok(bot_browser::CodeRunnerTaskSpaceInfo {
            space_id,
            name,
            ownership: "agent".to_string(),
            state: bot_browser::RoundSpaceState::Ready,
            created_by_user: false,
            pages,
        })
    }

    async fn list_task_spaces(
        &self,
    ) -> Result<Vec<bot_browser::CodeRunnerTaskSpaceInfo>, BotBrowserError> {
        Ok(vec![
            self.default_space(Some(self.default_space_id), Some(&self.default_space_name))
                .await?,
        ])
    }

    async fn create_task_space(
        &self,
        name: &str,
        _profile_id: Option<&str>,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        self.default_space(Some(self.default_space_id), Some(name))
            .await
    }

    async fn use_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let name = name_or_id.as_str();
        let id = name_or_id.as_u64();
        self.default_space(id, name).await
    }

    async fn claim_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        self.use_task_space(name_or_id).await
    }

    async fn take_over_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        self.use_task_space(name_or_id).await
    }

    async fn list_pages(
        &self,
        _space_id: u64,
    ) -> Result<Vec<bot_browser::CodeRunnerTabSummary>, BotBrowserError> {
        let pairs = self.sync_accessible_tabs();
        let active_sid = self.active_sess.read().session_id().to_string();
        let mut out = Vec::with_capacity(pairs.len());
        for (label, sid) in pairs {
            let mut url = String::new();
            let mut title = String::new();
            if let Some(sess) = self.registry.get_session(&sid) {
                let backend = sess.backend();
                if let Ok(Ok(u)) = tokio::time::timeout(
                    std::time::Duration::from_millis(350),
                    backend.current_url(),
                )
                .await
                {
                    url = u;
                }
                if let Ok(Ok(t)) = tokio::time::timeout(
                    std::time::Duration::from_millis(350),
                    backend.page_title(),
                )
                .await
                {
                    title = t;
                }
            }
            let opened_by = self.registry.tab_origin(&sid);
            out.push(bot_browser::CodeRunnerTabSummary {
                label,
                title: if title.is_empty() { url.clone() } else { title },
                target_id: sid.clone(),
                opened_by,
                url,
                active: sid == active_sid,
                created_in_task: opened_by == PageOrigin::Agent,
            });
        }
        Ok(out)
    }

    async fn new_page(
        &self,
        _space_id: u64,
        initial_url: Option<&str>,
    ) -> Result<bot_browser::CodeRunnerTabSummary, BotBrowserError> {
        let new_tab_id = format!("atab_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let opener_sess = self.active_sess.read().clone();
        let opener_sid = opener_sess.session_id().to_string();
        let origin_hint = initial_url.and_then(|u| NormalizedOrigin::parse(u).ok());
        let sess = self
            .registry
            .resolve_session_for_chat(
                Some(&new_tab_id),
                &new_tab_id,
                self.chat_id,
                self.orchestrator.as_ref(),
                None,
                origin_hint.as_ref(),
            )
            .await?;
        if let Some(sb) = opener_sess
            .backend()
            .bound_sandbox()
            .or_else(|| self.sandbox.clone())
        {
            sess.backend().bind_sandbox(sb);
        }
        self.registry.mark_tab_origin(&new_tab_id, PageOrigin::Agent);
        self.registry
            .set_tab_visibility(new_tab_id.clone(), self.chat_id, true);
        self.registry
            .record_tab_opener(new_tab_id.clone(), opener_sid);
        if let Some(u) = initial_url.filter(|s| !s.trim().is_empty()) {
            sess.backend().navigate(u).await?;
        }
        *self.active_sess.write() = Arc::clone(&sess);
        self.registry
            .set_active_session_id(Some(new_tab_id.clone()));
        if let Some((host, tid)) = sess.backend().cef_surface_target() {
            host.focus_tab(tid);
        }
        let url = sess.backend().current_url().await.unwrap_or_default();
        let title = sess.backend().page_title().await.unwrap_or_default();
        self.registry.emit_tab_focused(
            new_tab_id.clone(),
            (!url.is_empty()).then(|| url.clone()),
            (!title.is_empty()).then(|| title.clone()),
        );
        let label = self.assign_or_get_label(&new_tab_id);
        Ok(bot_browser::CodeRunnerTabSummary {
            label,
            title: if title.is_empty() { url.clone() } else { title },
            target_id: new_tab_id,
            opened_by: PageOrigin::Agent,
            url,
            active: true,
            created_in_task: true,
        })
    }

    async fn close_page(&self, _space_id: u64, label: &str) -> Result<(), BotBrowserError> {
        let sid = {
            let st = self.state.read();
            st.label_to_sid
                .get(label)
                .cloned()
                .unwrap_or_else(|| label.to_string())
        };
        if self.registry.is_tab_protected_from_close(&sid) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "Refusing to close user-opened or protected page '{label}' ({sid})"
            )));
        }
        if let Some(sess) = self.registry.get_session(&sid) {
            let _ = sess.backend().close().await;
        }
        self.registry.record_tab_closed_in_ledgers(&sid);
        let _ = self.registry.unregister_backend(&sid);
        {
            let mut st = self.state.write();
            if let Some(lbl) = st.sid_to_label.remove(&sid) {
                st.label_to_sid.remove(&lbl);
            }
        }
        Ok(())
    }

    async fn hand_off_space(
        &self,
        space_id: u64,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let mut info = self
            .default_space(Some(space_id), Some(&self.default_space_name))
            .await?;
        info.ownership = "user".to_string();
        info.state = bot_browser::RoundSpaceState::UserControl;
        Ok(info)
    }

    async fn finish_space(
        &self,
        space_id: u64,
        _keep: &Value,
    ) -> Result<bot_browser::CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let mut info = self
            .default_space(Some(space_id), Some(&self.default_space_name))
            .await?;
        info.state = bot_browser::RoundSpaceState::Finished;
        Ok(info)
    }

    async fn resolve_page_backend(
        &self,
        _space_id: u64,
        label: &str,
    ) -> Result<Arc<dyn BrowserSessionBackend>, BotBrowserError> {
        let _ = self.sync_accessible_tabs();
        let sid = {
            let st = self.state.read();
            st.label_to_sid
                .get(label)
                .cloned()
                .unwrap_or_else(|| label.to_string())
        };
        if let Some(sess) = self.registry.get_session(&sid) {
            if self.registry.can_chat_access_tab(&sid, self.chat_id) {
                *self.active_sess.write() = Arc::clone(&sess);
                self.registry.set_active_session_id(Some(sid.clone()));
                if let Some((host, tid)) = sess.backend().cef_surface_target() {
                    host.focus_tab(tid);
                }
                return Ok(sess.backend());
            }
        }
        // Fallback to active session if label was default "p1".
        if label == "p1" {
            return Ok(self.active_sess.read().backend());
        }
        Err(BotBrowserError::ScriptReplay(format!(
            "Page '{label}' not found in accessible browser tabs"
        )))
    }

    fn sandbox_for_page(
        &self,
        _space_id: u64,
        label: &str,
    ) -> Option<Arc<bot_browser::SessionSandbox>> {
        let sid = self.state.read().label_to_sid.get(label).cloned();
        if let Some(s) = sid.and_then(|id| self.registry.get_session(&id)) {
            if let Some(sb) = s.backend().bound_sandbox() {
                return Some(sb);
            }
        }
        self.active_sess
            .read()
            .backend()
            .bound_sandbox()
            .or_else(|| self.sandbox.clone())
    }

    fn host_facts(&self) -> Option<Arc<bot_browser::HostFactsCollector>> {
        self.host_facts.clone()
    }

    async fn register_popup_page(
        &self,
        _space_id: u64,
        opener_label: &str,
        popup: &bot_browser::types::PopupEvent,
    ) -> Result<Option<bot_browser::CodeRunnerTabSummary>, BotBrowserError> {
        let _ = self.registry.sync_live_cef_popups_for_chat(self.chat_id);
        let opener_sid = self
            .state
            .read()
            .label_to_sid
            .get(opener_label)
            .cloned()
            .unwrap_or_else(|| self.active_sess.read().session_id().to_string());
        let opener_sess = self
            .registry
            .get_session(&opener_sid)
            .unwrap_or_else(|| self.active_sess.read().clone());
        let parsed_cef = parse_cef_tab_id_loose(&popup.target_id);
        let child_sid = if let (Some((host, _)), Some(cid)) =
            (opener_sess.backend().cef_surface_target(), parsed_cef)
        {
            self.registry.find_session_id_by_cef_tab(&host, cid)
        } else {
            None
        }
        .or_else(|| {
            self.registry
                .get_session(&popup.target_id)
                .filter(|_| self.registry.can_chat_access_tab(&popup.target_id, self.chat_id))
                .map(|_| popup.target_id.clone())
        })
        .or_else(|| {
            self.registry
                .child_sessions_for_opener(opener_sess.session_id(), self.chat_id)
                .into_iter()
                .last()
        });

        let Some(child_sid) = child_sid else {
            return Ok(None);
        };
        let Some(child_sess) = self.registry.get_session(&child_sid) else {
            return Ok(None);
        };
        if !self.registry.can_chat_access_tab(&child_sid, self.chat_id) {
            return Ok(None);
        }
        self.registry
            .record_tab_opener(child_sid.clone(), opener_sess.session_id().to_string());
        if child_sess.backend().bound_sandbox().is_none() {
            if let Some(sb) = opener_sess
                .backend()
                .bound_sandbox()
                .or_else(|| self.sandbox.clone())
            {
                child_sess.backend().bind_sandbox(sb);
            }
        }
        let label = self.assign_or_get_label(&child_sid);
        let (url, title) =
            wait_briefly_for_popup_metadata(&child_sess, popup.url.clone(), popup.title.clone())
                .await;
        Ok(Some(bot_browser::CodeRunnerTabSummary {
            label,
            title: if title.is_empty() { url.clone() } else { title },
            target_id: child_sid,
            opened_by: PageOrigin::Agent,
            url,
            active: false,
            created_in_task: true,
        }))
    }
}

struct HostBrowserRunGuard<'a> {
    active_sess: Arc<crate::sync_lock::RwLock<Arc<BrowserAutomationSession>>>,
    ctx: &'a HermesToolContext,
    wait_for_takeover: bool,
    advisory_notices: std::sync::Mutex<Vec<String>>,
}

impl HostBrowserRunGuard<'_> {
    fn current_sess(&self) -> Arc<BrowserAutomationSession> {
        self.active_sess.read().clone()
    }
}

#[async_trait::async_trait]
impl bot_browser::BrowserRunGuard for HostBrowserRunGuard<'_> {
    async fn before_step(
        &self,
        step_index: usize,
        step: &bot_browser::BrowserRunStep,
        is_mutating: bool,
    ) -> Result<bot_browser::GuardDecision, BotBrowserError> {
        let sess = self.current_sess();
        let step_name = step.action.action_name();
        if let Some(hs) = check_user_control_hard_stop(&sess, step_index, step_name).await {
            return Ok(bot_browser::GuardDecision::HardStop(hs));
        }

        match &step.action {
            bot_browser::BrowserRunStepAction::Fill {
                locator, is_secret, ..
            } => {
                if *is_secret || is_sensitive_locator(locator, locator.css_selector.as_deref()) {
                    return Err(BotBrowserError::PermissionDenied(
                        "Refusing to fill password/OTP/token field in browser_run; use vault_request_card / vault_fill.".to_string(),
                    ));
                }
            }
            bot_browser::BrowserRunStepAction::SelectOption { locator, .. }
            | bot_browser::BrowserRunStepAction::PasteRich { locator, .. } => {
                if is_sensitive_locator(locator, locator.css_selector.as_deref()) {
                    return Err(BotBrowserError::PermissionDenied(
                        "Refusing to manipulate sensitive credential field in browser_run."
                            .to_string(),
                    ));
                }
            }
            bot_browser::BrowserRunStepAction::Navigate { url } => {
                if let Err(err) = validate_browser_navigation_url(url, self.ctx).await {
                    return Err(BotBrowserError::OriginDenied {
                        code: "NAVIGATION_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
                if let Err(err) =
                    enforce_origin_policy_and_approval("browser_run", url, self.ctx, &sess)
                        .await
                {
                    return Err(BotBrowserError::OriginDenied {
                        code: "ORIGIN_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
            }
            bot_browser::BrowserRunStepAction::PageFetch { url, .. } => {
                if let Err(err) = validate_browser_navigation_url(url, self.ctx).await {
                    return Err(BotBrowserError::OriginDenied {
                        code: "NAVIGATION_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
                let source_url = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    sess.backend().current_url(),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
                if let Err(err) = enforce_download_origin_policy_and_approval(
                    "browser_run",
                    url,
                    source_url.as_deref(),
                    self.ctx,
                    &sess,
                )
                .await
                {
                    return Err(BotBrowserError::OriginDenied {
                        code: "ORIGIN_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
            }
            bot_browser::BrowserRunStepAction::NewTab { url: Some(url) } => {
                if let Err(err) = validate_browser_navigation_url(url, self.ctx).await {
                    return Err(BotBrowserError::OriginDenied {
                        code: "NAVIGATION_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
                if let Err(err) =
                    enforce_origin_policy_and_approval("browser_run", url, self.ctx, &sess)
                        .await
                {
                    return Err(BotBrowserError::OriginDenied {
                        code: "ORIGIN_POLICY_DENIED".to_string(),
                        reason: err,
                    });
                }
            }
            bot_browser::BrowserRunStepAction::EvalReadonly { expression }
            | bot_browser::BrowserRunStepAction::WaitForFunction { expression, .. } => {
                if sess.session_id().starts_with("chrome:") {
                    return Err(BotBrowserError::Unsupported(
                        "JavaScript evaluation is disabled on Chrome extension tabs".to_string(),
                    ));
                }
                bot_browser::validate_readonly_eval_expression(expression)?;
            }
            bot_browser::BrowserRunStepAction::UploadFiles { paths, .. } => {
                if paths.is_empty() {
                    return Err(BotBrowserError::ScriptValidation(
                        "upload_files step requires at least one sandbox filename".to_string(),
                    ));
                }
                for raw in paths {
                    validate_single_segment_filename(raw).map_err(|e| {
                        BotBrowserError::PermissionDenied(format!(
                            "Rejected upload filename '{raw}' in browser_run: single-segment sandbox filename required ({e:?})"
                        ))
                    })?;
                }
                ensure_session_sandbox_bound(
                    &sess,
                    self.ctx,
                    self.ctx.browser_subagent_session_id.is_some(),
                )
                .map_err(BotBrowserError::PermissionDenied)?;
            }
            _ => {}
        }

        if is_mutating && !step.action.is_navigation() {
            if !self.wait_for_takeover {
                if let Some(hs) = check_protected_page_non_blocking_hard_stop(
                    &sess,
                    self.ctx,
                    ProtectedPageGuardMode::Navigation,
                    step_index,
                    step_name,
                )
                .await
                {
                    return Ok(bot_browser::GuardDecision::HardStop(hs));
                }
            } else {
                match pre_action_block_payment_or_captcha("browser_run", &sess, self.ctx).await {
                    Ok(Some(resumed_snapshot)) => {
                        let cur_url = sess.backend().current_url().await.ok();
                        let origin = cur_url
                            .as_deref()
                            .and_then(|u| NormalizedOrigin::parse(u).ok())
                            .map(|o| o.as_str().to_string())
                            .unwrap_or_default();
                        let (code, reason) =
                            hard_stop_kind_from_resumed_text(&resumed_snapshot, origin);
                        return Ok(bot_browser::GuardDecision::HardStop(
                            bot_browser::HardStopReceipt {
                                code,
                                reason,
                                step_index,
                                step_name: step_name.to_string(),
                                guidance: resumed_snapshot,
                                current_url: cur_url.map(|u| redact_url_for_trace(&u)),
                            },
                        ));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        let cur_url = sess.backend().current_url().await.ok();
                        let origin = cur_url
                            .as_deref()
                            .and_then(|u| NormalizedOrigin::parse(u).ok())
                            .map(|o| o.as_str().to_string())
                            .unwrap_or_default();
                        let (code, reason) = hard_stop_kind_from_resumed_text(&err, origin);
                        return Ok(bot_browser::GuardDecision::HardStop(
                            bot_browser::HardStopReceipt {
                                code,
                                reason,
                                step_index,
                                step_name: step_name.to_string(),
                                guidance: err,
                                current_url: cur_url.map(|u| redact_url_for_trace(&u)),
                            },
                        ));
                    }
                }
            }
        }
        Ok(bot_browser::GuardDecision::Allow)
    }

    async fn after_step(
        &self,
        step_index: usize,
        step: &bot_browser::BrowserRunStep,
        is_navigation: bool,
        is_mutating: bool,
        receipt: &bot_browser::ActionReceipt,
    ) -> Result<bot_browser::GuardDecision, BotBrowserError> {
        let sess = self.current_sess();
        let step_name = step.action.action_name();
        let guard_mode = if is_navigation {
            ProtectedPageGuardMode::Navigation
        } else if is_mutating {
            ProtectedPageGuardMode::EnforceAll
        } else {
            ProtectedPageGuardMode::ObserveOnly
        };
        if !self.wait_for_takeover && guard_mode != ProtectedPageGuardMode::ObserveOnly {
            if let Some(hs) = check_protected_page_non_blocking_hard_stop(
                &sess, self.ctx, guard_mode, step_index, step_name,
            )
            .await
            {
                return Ok(bot_browser::GuardDecision::HardStop(hs));
            }
        }
        match post_action_host_enforce_and_record(
            "browser_run",
            step_name,
            is_navigation,
            if self.wait_for_takeover {
                guard_mode
            } else {
                ProtectedPageGuardMode::ObserveOnly
            },
            None,
            &sess,
            self.ctx,
            receipt.url.as_deref(),
            None,
        )
        .await
        {
            Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                let origin = receipt
                    .url
                    .as_deref()
                    .and_then(|u| NormalizedOrigin::parse(u).ok())
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default();
                let (code, reason) = hard_stop_kind_from_resumed_text(&resumed_snapshot, origin);
                Ok(bot_browser::GuardDecision::HardStop(
                    bot_browser::HardStopReceipt {
                        code,
                        reason,
                        step_index,
                        step_name: step_name.to_string(),
                        guidance: resumed_snapshot,
                        current_url: receipt.url.as_deref().map(redact_url_for_trace),
                    },
                ))
            }
            Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                if let Ok(mut notices) = self.advisory_notices.lock() {
                    if !notices.contains(&note) {
                        notices.push(note);
                    }
                }
                Ok(bot_browser::GuardDecision::Allow)
            }
            Ok(PostActionHostOutcome::Clean) => Ok(bot_browser::GuardDecision::Allow),
            Err(err) => {
                let origin = receipt
                    .url
                    .as_deref()
                    .and_then(|u| NormalizedOrigin::parse(u).ok())
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default();
                let (code, reason) = hard_stop_kind_from_resumed_text(&err, origin);
                Ok(bot_browser::GuardDecision::HardStop(
                    bot_browser::HardStopReceipt {
                        code,
                        reason,
                        step_index,
                        step_name: step_name.to_string(),
                        guidance: err,
                        current_url: receipt.url.as_deref().map(redact_url_for_trace),
                    },
                ))
            }
        }
    }

    async fn on_action_status(
        &self,
        _step_index: usize,
        label: &str,
        x: Option<f64>,
        y: Option<f64>,
    ) {
        self.current_sess().emit_action_status(label, x, y);
    }
}

fn parse_step_locator(step: &Value, allow_text_field: bool) -> SemanticLocator {
    if let Some(obj) = step.get("locator").filter(|v| v.is_object()) {
        let loc = parse_semantic_locator(obj, allow_text_field);
        if !loc.is_empty() {
            return loc;
        }
    }
    parse_semantic_locator(step, allow_text_field)
}

fn parse_browser_run_step(step: &Value, idx: usize) -> Result<bot_browser::BrowserRunStep, String> {
    let raw_kind = step
        .get("action")
        .or_else(|| step.get("type"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if raw_kind != "press_key" {
        if let Ok(parsed) = serde_json::from_value::<bot_browser::BrowserRunStep>(step.clone()) {
            return Ok(parsed);
        }
    }
    let action = match raw_kind.as_str() {
        "navigate" | "goto" => {
            let url = step
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (navigate) requires 'url'", idx + 1))?;
            bot_browser::BrowserRunStepAction::Navigate {
                url: url.to_string(),
            }
        }
        "fill" | "type" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!("step {} (fill) requires a locator", idx + 1));
            }
            let val = step
                .get("value")
                .or_else(|| step.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_secret = step
                .get("is_secret")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            bot_browser::BrowserRunStepAction::Fill {
                locator: loc,
                value: val.to_string(),
                is_secret,
            }
        }
        "click" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!("step {} (click) requires a locator", idx + 1));
            }
            bot_browser::BrowserRunStepAction::Click { locator: loc }
        }
        "hover" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!("step {} (hover) requires a locator", idx + 1));
            }
            bot_browser::BrowserRunStepAction::Hover { locator: loc }
        }
        "drag" => {
            let source = parse_nested_locator(step, "source", "source_ref_id", "source_selector");
            let target = parse_nested_locator(step, "target", "target_ref_id", "target_selector");
            bot_browser::BrowserRunStepAction::Drag {
                source: (!source.is_empty()).then_some(source),
                target: (!target.is_empty()).then_some(target),
                from_x: step.get("from_x").and_then(Value::as_f64),
                from_y: step.get("from_y").and_then(Value::as_f64),
                to_x: step.get("to_x").and_then(Value::as_f64),
                to_y: step.get("to_y").and_then(Value::as_f64),
            }
        }
        "select_option" | "select" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!("step {} (select_option) requires a locator", idx + 1));
            }
            let opt = step
                .get("option")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let label = step
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(opt)
                .map(ToString::to_string);
            let value = step
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(opt)
                .map(ToString::to_string);
            let index = step
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            bot_browser::BrowserRunStepAction::SelectOption {
                locator: loc,
                label,
                value,
                index,
            }
        }
        "press_key" => {
            let raw_key = step
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("step {} (press_key) requires 'key'", idx + 1))?;
            let Some(key) = normalize_raw_key_input(raw_key) else {
                return Err(format!("step {} (press_key) requires 'key'", idx + 1));
            };
            let loc = parse_step_locator(step, false);
            let modifiers = parse_modifiers_list(step)
                .map_err(|e| format!("step {} (press_key): {e}", idx + 1))?;
            let mod_mask = bot_browser::parse_modifier_names(&modifiers)
                .map_err(|e| format!("step {} (press_key): {e}", idx + 1))?;
            if !key.contains("{{") {
                let _ = bot_browser::resolve_key_chord(key, mod_mask)
                    .map_err(|e| format!("step {} (press_key): {e}", idx + 1))?;
            }
            bot_browser::BrowserRunStepAction::PressKey {
                key: key.to_string(),
                locator: (!loc.is_empty()).then_some(loc),
                modifiers,
            }
        }
        "scroll" => {
            let loc = parse_step_locator(step, false);
            bot_browser::BrowserRunStepAction::Scroll {
                delta_x: step.get("delta_x").and_then(Value::as_f64).unwrap_or(0.0),
                delta_y: step.get("delta_y").and_then(Value::as_f64).unwrap_or(400.0),
                locator: (!loc.is_empty()).then_some(loc),
            }
        }
        "paste_rich" => {
            let loc = parse_step_locator(step, false);
            let text = step
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("step {} (paste_rich) requires 'text'", idx + 1))?;
            let html = step
                .get("html")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            bot_browser::BrowserRunStepAction::PasteRich {
                locator: loc,
                text: text.to_string(),
                html,
            }
        }
        "handle_dialog" | "dialog" => {
            let accept = step
                .get("accept")
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("step {} (handle_dialog) requires boolean 'accept'", idx + 1))?;
            let prompt_text = step
                .get("prompt_text")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            bot_browser::BrowserRunStepAction::HandleDialog {
                accept,
                prompt_text,
            }
        }
        "wait_for_selector" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!(
                    "step {} (wait_for_selector) requires a locator",
                    idx + 1
                ));
            }
            bot_browser::BrowserRunStepAction::WaitForSelector {
                locator: loc,
                timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
            }
        }
        "wait_for_url" => {
            let pattern = step
                .get("pattern")
                .or_else(|| step.get("url_contains"))
                .or_else(|| step.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (wait_for_url) requires 'pattern'", idx + 1))?;
            bot_browser::BrowserRunStepAction::WaitForUrl {
                pattern: pattern.to_string(),
                timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
            }
        }
        "wait_for_text" => {
            let text = step
                .get("text")
                .or_else(|| step.get("text_contains"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (wait_for_text) requires 'text'", idx + 1))?;
            bot_browser::BrowserRunStepAction::WaitForText {
                text: text.to_string(),
                timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
            }
        }
        "wait_for_network_idle" => bot_browser::BrowserRunStepAction::WaitForNetworkIdle {
            idle_ms: step.get("idle_ms").and_then(Value::as_u64),
            timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
        },
        "extract_text" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!("step {} (extract_text) requires a locator", idx + 1));
            }
            bot_browser::BrowserRunStepAction::ExtractText { locator: loc }
        }
        "page_fetch" => {
            let url = step
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (page_fetch) requires 'url'", idx + 1))?;
            let headers = step
                .get("headers")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            bot_browser::BrowserRunStepAction::PageFetch {
                url: url.to_string(),
                method: step
                    .get("method")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                headers,
                body: step
                    .get("body")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            }
        }
        "assert_visible" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!(
                    "step {} (assert_visible) requires a locator",
                    idx + 1
                ));
            }
            bot_browser::BrowserRunStepAction::AssertVisible { locator: loc }
        }
        "assert_text" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!("step {} (assert_text) requires a locator", idx + 1));
            }
            let expected = step
                .get("expected")
                .or_else(|| step.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("step {} (assert_text) requires 'expected'", idx + 1))?;
            bot_browser::BrowserRunStepAction::AssertText {
                locator: loc,
                expected: expected.to_string(),
                exact: step.get("exact").and_then(Value::as_bool).unwrap_or(false),
            }
        }
        "snapshot" => {
            let scope_str = step.get("scope").and_then(Value::as_str);
            let root_ref = step.get("root_ref").and_then(Value::as_str);
            let root_selector = step
                .get("selector")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            bot_browser::BrowserRunStepAction::Snapshot {
                options: bot_browser::SnapshotCaptureOptions {
                    scope: bot_browser::SnapshotScope::from_str_loose(scope_str, root_ref),
                    root_selector,
                    include_stable_locators: step
                        .get("include_stable_locators")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    include_compact_tree: true,
                    include_ax_tree: true,
                },
            }
        }
        "screenshot" => bot_browser::BrowserRunStepAction::Screenshot {
            full_page: step
                .get("full_page")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "go_back" | "back" => bot_browser::BrowserRunStepAction::GoBack,
        "go_forward" | "forward" => bot_browser::BrowserRunStepAction::GoForward,
        "reload" | "refresh" => bot_browser::BrowserRunStepAction::Reload,
        "dblclick" | "dbl_click" | "double_click" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!("step {} (dblclick) requires a locator", idx + 1));
            }
            bot_browser::BrowserRunStepAction::DblClick { locator: loc }
        }
        "right_click" | "context_click" => {
            let loc = parse_step_locator(step, true);
            if loc.is_empty() {
                return Err(format!("step {} (right_click) requires a locator", idx + 1));
            }
            bot_browser::BrowserRunStepAction::RightClick { locator: loc }
        }
        "click_coords" => {
            let x = step
                .get("x")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("step {} (click_coords) requires numeric 'x'", idx + 1))?;
            let y = step
                .get("y")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("step {} (click_coords) requires numeric 'y'", idx + 1))?;
            bot_browser::BrowserRunStepAction::ClickCoords {
                x,
                y,
                button: step
                    .get("button")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase()),
                click_count: step
                    .get("click_count")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 3) as u8),
            }
        }
        "upload_files" | "upload" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!("step {} (upload_files) requires a locator", idx + 1));
            }
            let mut paths = Vec::new();
            if let Some(arr) = step
                .get("paths")
                .or_else(|| step.get("files"))
                .and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        paths.push(s.to_string());
                    }
                }
            }
            if let Some(single) = step
                .get("filename")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                paths.push(single.to_string());
            }
            if paths.is_empty() {
                return Err(format!(
                    "step {} (upload_files) requires non-empty 'paths' or 'files'",
                    idx + 1
                ));
            }
            bot_browser::BrowserRunStepAction::UploadFiles {
                locator: loc,
                paths,
            }
        }
        "wait_for_selector_state" => {
            let loc = parse_step_locator(step, false);
            if loc.is_empty() {
                return Err(format!(
                    "step {} (wait_for_selector_state) requires a locator",
                    idx + 1
                ));
            }
            let state = match step
                .get("state")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("hidden") => bot_browser::WaitElementState::Hidden,
                Some("attached") => bot_browser::WaitElementState::Attached,
                Some("detached") => bot_browser::WaitElementState::Detached,
                _ => bot_browser::WaitElementState::Visible,
            };
            bot_browser::BrowserRunStepAction::WaitForSelectorState {
                locator: loc,
                state,
                timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
            }
        }
        "wait_for_function" => {
            let expr = step
                .get("expression")
                .or_else(|| step.get("function"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("step {} (wait_for_function) requires 'expression'", idx + 1)
                })?;
            bot_browser::BrowserRunStepAction::WaitForFunction {
                expression: expr.to_string(),
                timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
                polling_ms: step.get("polling_ms").and_then(Value::as_u64),
            }
        }
        "wait_for_download" => bot_browser::BrowserRunStepAction::WaitForDownload {
            timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
        },
        "wait_for_popup" => bot_browser::BrowserRunStepAction::WaitForPopup {
            timeout_ms: step.get("timeout_ms").and_then(Value::as_u64),
            auto_switch: step
                .get("auto_switch")
                .or_else(|| step.get("switch"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "eval_readonly" | "evaluate" => {
            let expr = step
                .get("expression")
                .or_else(|| step.get("script"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (eval_readonly) requires 'expression'", idx + 1))?;
            bot_browser::BrowserRunStepAction::EvalReadonly {
                expression: expr.to_string(),
            }
        }
        "new_tab" => bot_browser::BrowserRunStepAction::NewTab {
            url: step
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        },
        "switch_tab" => bot_browser::BrowserRunStepAction::SwitchTab {
            label: step
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            target_id: step
                .get("target_id")
                .or_else(|| step.get("tab_id"))
                .or_else(|| step.get("session_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            index: step
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            url: step
                .get("url")
                .or_else(|| step.get("url_contains"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            title: step
                .get("title")
                .or_else(|| step.get("title_contains"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        },
        "close_tab" => bot_browser::BrowserRunStepAction::CloseTab {
            label: step
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            target_id: step
                .get("target_id")
                .or_else(|| step.get("tab_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        },
        "for_each" => {
            let items_var = step
                .get("items_var")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (for_each) requires 'items_var'", idx + 1))?;
            let item_var = step
                .get("item_var")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("item");
            let index_var = step
                .get("index_var")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let max_iterations = step
                .get("max_iterations")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, bot_browser::MAX_FOR_EACH_ITERATIONS));
            let raw_body = step
                .get("steps")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("step {} (for_each) requires 'steps' array", idx + 1))?;
            let mut body_steps = Vec::with_capacity(raw_body.len());
            for (sub_idx, sub) in raw_body.iter().enumerate() {
                body_steps.push(parse_browser_run_step(sub, sub_idx)?);
            }
            bot_browser::BrowserRunStepAction::ForEach {
                items_var: items_var.to_string(),
                item_var: item_var.to_string(),
                index_var,
                max_iterations,
                steps: body_steps,
            }
        }
        "if_var" => {
            let var = step
                .get("var")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("step {} (if_var) requires 'var'", idx + 1))?;
            let equals = step.get("equals").cloned().filter(|v| !v.is_null());
            let contains = step
                .get("contains")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let negate = step.get("negate").and_then(Value::as_bool).unwrap_or(false);
            let mut then_steps = Vec::new();
            if let Some(arr) = step.get("then_steps").and_then(Value::as_array) {
                for (sub_idx, sub) in arr.iter().enumerate() {
                    then_steps.push(parse_browser_run_step(sub, sub_idx)?);
                }
            }
            let mut else_steps = Vec::new();
            if let Some(arr) = step.get("else_steps").and_then(Value::as_array) {
                for (sub_idx, sub) in arr.iter().enumerate() {
                    else_steps.push(parse_browser_run_step(sub, sub_idx)?);
                }
            }
            bot_browser::BrowserRunStepAction::IfVar {
                var: var.to_string(),
                equals,
                contains,
                negate,
                then_steps,
                else_steps,
            }
        }
        other => {
            return Err(format!(
                "step {} has unsupported browser_run action '{other}'",
                idx + 1
            ));
        }
    };

    let if_visible = step
        .get("if_visible")
        .filter(|v| v.is_object())
        .map(|obj| parse_semantic_locator(obj, true))
        .filter(|l| !l.is_empty());
    let on_error = match step
        .get("on_error")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("continue") | Some("skip") => bot_browser::BrowserRunStepErrorPolicy::Continue,
        Some("retry_once") | Some("retry") => bot_browser::BrowserRunStepErrorPolicy::RetryOnce,
        _ => bot_browser::BrowserRunStepErrorPolicy::Abort,
    };

    Ok(bot_browser::BrowserRunStep {
        action,
        label: step
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        if_visible,
        on_error,
        save_as: step
            .get("save_as")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    })
}

fn parse_browser_run_request(
    args: &Value,
    session_id: &str,
) -> Result<bot_browser::BrowserRunRequest, String> {
    let Some(raw_steps) = args.get("steps").and_then(Value::as_array) else {
        return Err("Missing required 'steps' array".to_string());
    };
    if raw_steps.is_empty() {
        return Err("'steps' array must not be empty".to_string());
    }
    if raw_steps.len() > bot_browser::MAX_BROWSER_RUN_STEPS {
        return Err(format!(
            "Too many steps in browser_run (max {})",
            bot_browser::MAX_BROWSER_RUN_STEPS
        ));
    }
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (idx, step) in raw_steps.iter().enumerate() {
        steps.push(parse_browser_run_step(step, idx)?);
    }

    let include_final_snapshot = args
        .get("include_final_snapshot")
        .or_else(|| args.get("include_snapshot"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let final_snapshot = if let Some(fs_obj) = args.get("final_snapshot").filter(|v| v.is_object())
    {
        serde_json::from_value::<bot_browser::SnapshotCaptureOptions>(fs_obj.clone()).ok()
    } else if include_final_snapshot {
        let scope_str = args.get("snapshot_scope").and_then(Value::as_str);
        let root_ref = args.get("root_ref").and_then(Value::as_str);
        Some(bot_browser::SnapshotCaptureOptions {
            scope: bot_browser::SnapshotScope::from_str_loose(scope_str, root_ref),
            root_selector: None,
            include_stable_locators: true,
            include_compact_tree: true,
            include_ax_tree: true,
        })
    } else {
        None
    };

    let record_trace = args
        .get("record_trace")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let max_steps = args
        .get("max_steps")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, bot_browser::MAX_BROWSER_RUN_STEPS));

    Ok(bot_browser::BrowserRunRequest {
        steps,
        final_snapshot,
        record_trace,
        session_id: Some(session_id.to_string()),
        max_steps,
    })
}

async fn tool_browser_run(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let wait_for_takeover = args
        .get("wait_for_takeover")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let (backend, sess_opt, gate_opt, session_id) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_run", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let gate_info = match sess.prepare_step("browser_run", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_run", e.to_string()),
        };
        let sid = sess.session_id().to_string();
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info), sid)
    } else {
        let backend = match resolve_fallback_backend("browser_run", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        let sid = resolve_session_id(&args, ctx);
        (backend, None, None, sid)
    };

    let req = match parse_browser_run_request(&args, &session_id) {
        Ok(r) => r,
        Err(msg) => return HermesToolResult::err("browser_run", msg),
    };

    let (run_res, advisory_notices, final_sess_override) = if let Some((_, ref sess)) = sess_opt {
        let active_sess = Arc::new(crate::sync_lock::RwLock::new(Arc::clone(sess)));
        let tab_host: Option<Arc<dyn bot_browser::BrowserRunTabHost>> =
            ctx.browser_sessions.as_ref().map(|registry| {
                let reqs = requesters_for_context(registry, ctx);
                Arc::new(RegistryBrowserRunTabHost {
                    registry: Arc::clone(registry),
                    orchestrator: ctx
                        .bot_browser
                        .clone()
                        .or_else(|| registry.orchestrator()),
                    chat_id: ctx.chat_id,
                    requesters: reqs,
                    active_sess: Arc::clone(&active_sess),
                    host_facts: ctx.browser_host_facts.clone(),
                }) as Arc<dyn bot_browser::BrowserRunTabHost>
            });
        let guard = HostBrowserRunGuard {
            active_sess: Arc::clone(&active_sess),
            ctx,
            wait_for_takeover,
            advisory_notices: std::sync::Mutex::new(Vec::new()),
        };
        let res = bot_browser::BrowserRunEngine::execute_with_tab_host(
            Arc::clone(&backend),
            tab_host,
            &req,
            &guard,
        )
        .await;
        let notices = guard
            .advisory_notices
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let final_sess = active_sess.read().clone();
        (res, notices, Some(final_sess))
    } else {
        // Fallback path still rejects sensitive locators & SSRF URLs before executing.
        for step in &req.steps {
            match &step.action {
                bot_browser::BrowserRunStepAction::Fill {
                    locator, is_secret, ..
                } if *is_secret || is_sensitive_locator(locator, locator.css_selector.as_deref()) => {
                    return HermesToolResult::err(
                        "browser_run",
                        "Refusing to fill sensitive password/OTP/token field in browser_run; use vault_request_card / vault_fill.",
                    );
                }
                bot_browser::BrowserRunStepAction::SelectOption { locator, .. }
                | bot_browser::BrowserRunStepAction::PasteRich { locator, .. }
                    if is_sensitive_locator(locator, locator.css_selector.as_deref()) =>
                {
                    return HermesToolResult::err(
                        "browser_run",
                        "Refusing to manipulate sensitive credential field in browser_run.",
                    );
                }
                bot_browser::BrowserRunStepAction::Navigate { url }
                | bot_browser::BrowserRunStepAction::PageFetch { url, .. }
                    if !url.contains("{{") =>
                {
                    if let Err(err) = validate_browser_navigation_url(url, ctx).await {
                        return HermesToolResult::err("browser_run", err);
                    }
                }
                _ => {}
            }
        }
        let res = bot_browser::BrowserRunEngine::execute(
            backend.as_ref(),
            &req,
            &bot_browser::NoopBrowserRunGuard,
        )
        .await;
        (res, Vec::new(), None)
    };

    let effective_sess = final_sess_override
        .as_ref()
        .or_else(|| sess_opt.as_ref().map(|(_, s)| s));

    let mut result = match run_res {
        Ok(r) => r,
        Err(e) => {
            if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
                sess.emit_step_failed(gate_info.step_index, "browser_run", 0, e.to_string());
            }
            return HermesToolResult::err("browser_run", e.to_string());
        }
    };

    // HardStopQuarantine: if ANY step hit takeover/user-control/permission/dialog hard stop,
    // all partial logs & receipts are already discarded — return ONE canonical HardStop receipt.
    if let Some(ref hs) = result.hard_stop {
        if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_run",
                result.duration_ms,
                None,
                hs.current_url.clone(),
            );
        }
        return format_hard_stop_tool_result(
            "browser_run",
            hs,
            result.total_steps,
            result.duration_ms,
            gate_opt.as_ref(),
        );
    }

    if let Some(ref mut snap) = result.final_snapshot {
        redact_snapshot_for_observation(snap);
    }

    // Automatically append successful run's trace into BrowserAutomationSession for 0-token distillation.
    if let (Some(sess), Some(recorded)) = (effective_sess, &result.recorded_trace) {
        if result.ok && !recorded.actions.is_empty() {
            sess.append_trace(recorded);
        }
    }

    let final_url = result
        .final_snapshot
        .as_ref()
        .map(|s| s.url.clone())
        .filter(|u| !u.is_empty())
        .or_else(|| {
            result
                .receipts
                .iter()
                .rev()
                .find_map(|r| r.url.clone())
                .map(|u| redact_url_for_trace(&u))
        });
    let final_title = result
        .final_snapshot
        .as_ref()
        .map(|s| s.title.clone())
        .filter(|t| !t.is_empty());

    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "Executed browser_run: {}/{} step(s) completed ({}ms)",
        result.completed_steps, result.total_steps, result.duration_ms
    ));
    if let Some(ref err) = result.error {
        out.push_str(&format!(" — error: {err}"));
    }
    out.push('\n');
    for receipt in &result.receipts {
        let icon = if receipt.ok { "✅" } else { "❌" };
        let det = receipt.detail.as_deref().unwrap_or("ok");
        let popup_note = if receipt.popups.is_empty() {
            String::new()
        } else {
            format!(" [opened popups: {}]", receipt.popups.join(", "))
        };
        out.push_str(&format!(
            "  {}. {icon} {} ({}ms): {det}{popup_note}\n",
            receipt.step_index + 1,
            receipt.action,
            receipt.duration_ms
        ));
    }
    if !result.variables.is_empty() {
        let keys: Vec<&str> = result.variables.keys().map(String::as_str).collect();
        out.push_str(&format!("Saved variables: {}\n", keys.join(", ")));
    }
    if let Some(ref snap) = result.final_snapshot {
        out.push('\n');
        out.push_str(&format_snapshot_compact_for_llm(snap, 80, 2400, false));
    }
    for note in &advisory_notices {
        out.push_str(&format!("\n{note}\n"));
    }
    if let Some(ref line) = result.round_status_line {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
            out.push('\n');
        }
    }

    let mut focus_ui_action: Option<HermesUiAction> = None;
    if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
        if let Some(ref active_tid) = result.active_tab_id {
            if active_tid != &session_id {
                if let Some(ref registry) = ctx.browser_sessions {
                    focus_ui_action = Some(focus_tab_in_host_and_emit(
                        registry,
                        sess,
                        final_url.clone(),
                        final_title.clone(),
                        ctx,
                    ));
                }
            }
        }
        if result.ok {
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_run",
                result.duration_ms,
                None,
                final_url.clone(),
            );
        } else {
            sess.emit_step_failed(
                gate_info.step_index,
                "browser_run",
                result.duration_ms,
                result
                    .error
                    .clone()
                    .unwrap_or_else(|| "browser_run failed".to_string()),
            );
        }
        emit_session_live_frame_with_title(
            sess,
            final_url.as_deref(),
            final_title.as_deref(),
            "浏览器运行中",
            false,
            None,
            None,
        )
        .await;
    }

    let structured = serde_json::to_value(&result).unwrap_or_else(|_| {
        json!({
            "ok": result.ok,
            "completed_steps": result.completed_steps,
            "total_steps": result.total_steps,
            "duration_ms": result.duration_ms,
        })
    });
    let mut res = if result.ok {
        HermesToolResult::ok("browser_run", out.trim_end().to_string(), Some(structured))
    } else {
        HermesToolResult {
            tool_call_id: String::new(),
            tool_name: "browser_run".to_string(),
            success: false,
            output: out.trim_end().to_string(),
            structured: Some(structured),
            artifacts: Vec::new(),
            ui_actions: Vec::new(),
            inline_buttons: Vec::new(),
            duration_ms: result.duration_ms,
            error: result.error.clone(),
            suspend_turn: None,
            trusted_host_facts: None,
            output_is_untrusted: false,
        }
    };
    if let Some(action) = focus_ui_action {
        res = res.with_ui_action(action);
    }
    if let Some(ref gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

fn format_registry_round_status_line(
    registry: &super::browser_session::BrowserSessionRegistry,
    owner_chat_id: Option<i64>,
) -> Option<String> {
    let spaces = registry.list_task_spaces(owner_chat_id);
    if spaces.is_empty() {
        return None;
    }
    let mut tracker = bot_browser::RoundStatusTracker::new();
    for sp in spaces {
        let state = match sp.status.trim().to_ascii_lowercase().as_str() {
            "user_control" | "needs_takeover" | "awaiting_takeover" | "user_takeover" => {
                bot_browser::RoundSpaceState::UserControl
            }
            "finished" | "completed" => bot_browser::RoundSpaceState::Finished,
            "closed" => bot_browser::RoundSpaceState::Closed,
            "running" | "ready" => bot_browser::RoundSpaceState::Ready,
            _ => bot_browser::RoundSpaceState::Unknown,
        };
        tracker.touch_space(sp.ledger_space_id, sp.name.clone());
        let pages = if matches!(
            state,
            bot_browser::RoundSpaceState::Ready | bot_browser::RoundSpaceState::Finished
        ) {
            Some(
                sp.tabs
                    .into_iter()
                    .map(|t| bot_browser::RoundStatusPage {
                        label: t.label,
                        title: t.target_id.clone(),
                        target_id: t.target_id,
                        opened_by: t.opened_by,
                        created_in_task: t.opened_by == bot_browser::PageOrigin::Agent,
                    })
                    .collect(),
            )
        } else {
            None
        };
        tracker.record_space_status(
            sp.ledger_space_id,
            bot_browser::RoundSpaceStatus {
                state,
                pages,
                created_by_user: false,
            },
        );
    }
    tracker.format_line(&[])
}

async fn tool_browser_code(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let raw_code = args
        .get("code")
        .or_else(|| args.get("script"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_code.is_empty() {
        return HermesToolResult::err(
            "browser_code",
            "Missing required non-empty 'code' (or 'script') JavaScript snippet",
        );
    }
    if raw_code.len() > bot_browser::MAX_CODE_RUNNER_SCRIPT_BYTES {
        return HermesToolResult::err(
            "browser_code",
            format!(
                "browser_code script size ({} bytes) exceeds maximum {} bytes",
                raw_code.len(),
                bot_browser::MAX_CODE_RUNNER_SCRIPT_BYTES
            ),
        );
    }
    let wait_for_takeover = args
        .get("wait_for_takeover")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(|ms| ms.clamp(500, bot_browser::MAX_CODE_RUNNER_TIMEOUT_MS));
    let space_id = args
        .get("space_id")
        .and_then(Value::as_u64)
        .filter(|&id| id > 0);
    let space_name = args
        .get("space_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let tab_label = args
        .get("tab_label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let record_trace = args
        .get("record_trace")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let max_rpc_calls = args
        .get("max_rpc_calls")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, bot_browser::MAX_CODE_RUNNER_RPC_CALLS));

    let (backend, sess_opt, gate_opt, session_id) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_code", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let gate_info = match sess.prepare_step("browser_code", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_code", e.to_string()),
        };
        let sid = sess.session_id().to_string();
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info), sid)
    } else {
        let backend = match resolve_fallback_backend("browser_code", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        let sid = resolve_session_id(&args, ctx);
        (backend, None, None, sid)
    };

    let req = bot_browser::BrowserCodeRequest {
        code: raw_code.to_string(),
        timeout_ms,
        space_id,
        space_name: space_name.clone(),
        tab_label,
        session_id: Some(session_id.clone()),
        record_trace,
        max_rpc_calls,
    };

    let sandbox_opt = ctx
        .browser_sandbox
        .clone()
        .or_else(|| backend.bound_sandbox())
        .or_else(|| {
            sess_opt.as_ref().and_then(|(_, sess)| {
                resolve_orchestrator_for_session(ctx, sess)
                    .and_then(|orch| orch.session_sandbox(sess.session_id()))
            })
        });

    let runner = bot_browser::BrowserCodeRunner::new();
    let (code_res, advisory_notices, final_sess_override) =
        if let (Some((_, sess)), Some(registry)) = (&sess_opt, &ctx.browser_sessions) {
            let active_sess = Arc::new(crate::sync_lock::RwLock::new(Arc::clone(sess)));
            let reqs = requesters_for_context(registry, ctx);
            let code_host = RegistryBrowserCodeHost::new(
                Arc::clone(registry),
                ctx.bot_browser.clone().or_else(|| registry.orchestrator()),
                ctx.chat_id,
                reqs,
                Arc::clone(&active_sess),
                session_id.clone(),
                space_id.unwrap_or(1),
                space_name.unwrap_or_else(|| session_id.clone()),
                sandbox_opt,
                ctx.browser_host_facts.clone(),
            );
            let guard = HostBrowserRunGuard {
                active_sess: Arc::clone(&active_sess),
                ctx,
                wait_for_takeover,
                advisory_notices: std::sync::Mutex::new(Vec::new()),
            };
            let res = runner.execute_with_host(&code_host, &req, &guard).await;
            let notices = guard
                .advisory_notices
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default();
            let final_sess = active_sess.read().clone();
            (res, notices, Some(final_sess))
        } else {
            let mut code_host = bot_browser::SingleBackendCodeHost::new(Arc::clone(&backend));
            if let Some(sb) = sandbox_opt {
                code_host = code_host.with_sandbox(sb);
            }
            if let Some(ref facts) = ctx.browser_host_facts {
                code_host = code_host.with_host_facts(Arc::clone(facts));
            }
            let res = runner
                .execute_with_host(&code_host, &req, &bot_browser::NoopBrowserRunGuard)
                .await;
            (res, Vec::new(), None)
        };

    let effective_sess = final_sess_override
        .as_ref()
        .or_else(|| sess_opt.as_ref().map(|(_, s)| s));

    let mut result = match code_res {
        Ok(r) => r,
        Err(e) => {
            if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
                sess.emit_step_failed(gate_info.step_index, "browser_code", 0, e.to_string());
            }
            return HermesToolResult::err("browser_code", e.to_string());
        }
    };

    // HardStopQuarantine: discard all partial stdout/receipts and return ONE canonical receipt.
    if let Some(ref hs) = result.hard_stop {
        if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_code",
                result.duration_ms,
                None,
                hs.current_url.clone(),
            );
        }
        return format_hard_stop_tool_result(
            "browser_code",
            hs,
            result.rpc_calls,
            result.duration_ms,
            gate_opt.as_ref(),
        );
    }

    if let Some(ref mut snap) = result.final_snapshot {
        redact_snapshot_for_observation(snap);
    }
    let redactor = SecretRedactor::new();
    result.output = redactor.redact_text(&result.output).0;
    for line in &mut result.output_lines {
        *line = redactor.redact_text(line).0;
    }

    if let (Some(sess), Some(recorded)) = (effective_sess, &result.recorded_trace) {
        if result.ok && !recorded.actions.is_empty() {
            sess.append_trace(recorded);
        }
    }

    let final_url = result
        .final_snapshot
        .as_ref()
        .map(|s| s.url.clone())
        .filter(|u| !u.is_empty())
        .or_else(|| {
            result
                .receipts
                .iter()
                .rev()
                .find_map(|r| r.url.clone())
                .map(|u| redact_url_for_trace(&u))
        });
    let final_title = result
        .final_snapshot
        .as_ref()
        .map(|s| s.title.clone())
        .filter(|t| !t.is_empty());

    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "Executed browser_code: {} RPC call(s) in {}ms",
        result.rpc_calls, result.duration_ms
    ));
    if let Some(ref err) = result.error {
        out.push_str(&format!(" — error: {err}"));
    }
    out.push('\n');
    let trimmed_output = result.output.trim();
    if !trimmed_output.is_empty() {
        out.push_str(trimmed_output);
        out.push('\n');
    }
    if let Some(ref ret) = result.return_value {
        if !ret.is_null() {
            let ret_raw = serde_json::to_string(ret).unwrap_or_else(|_| ret.to_string());
            let ret_str = redactor.redact_text(&ret_raw).0;
            out.push_str(&format!("Return value: {ret_str}\n"));
        }
    }
    if let Some(ref snap) = result.final_snapshot {
        out.push('\n');
        out.push_str(&format_snapshot_compact_for_llm(snap, 80, 2400, false));
    }
    for note in &advisory_notices {
        out.push_str(&format!("\n{note}\n"));
    }
    if let Some(ref line) = result.round_status_line {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed_output.contains(trimmed) {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
            out.push('\n');
        }
    }

    let mut focus_ui_action: Option<HermesUiAction> = None;
    if let (Some(sess), Some(gate_info)) = (effective_sess, &gate_opt) {
        if sess.session_id() != session_id {
            if let Some(ref registry) = ctx.browser_sessions {
                focus_ui_action = Some(focus_tab_in_host_and_emit(
                    registry,
                    sess,
                    final_url.clone(),
                    final_title.clone(),
                    ctx,
                ));
            }
        }
        if result.ok {
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_code",
                result.duration_ms,
                None,
                final_url.clone(),
            );
        } else {
            sess.emit_step_failed(
                gate_info.step_index,
                "browser_code",
                result.duration_ms,
                result
                    .error
                    .clone()
                    .unwrap_or_else(|| "browser_code failed".to_string()),
            );
        }
        emit_session_live_frame_with_title(
            sess,
            final_url.as_deref(),
            final_title.as_deref(),
            "浏览器运行中",
            false,
            None,
            None,
        )
        .await;
    }

    let structured = serde_json::to_value(&result).unwrap_or_else(|_| {
        json!({
            "ok": result.ok,
            "rpc_calls": result.rpc_calls,
            "duration_ms": result.duration_ms,
        })
    });
    let mut res = if result.ok {
        HermesToolResult::ok("browser_code", out.trim_end().to_string(), Some(structured))
    } else {
        HermesToolResult {
            tool_call_id: String::new(),
            tool_name: "browser_code".to_string(),
            success: false,
            output: out.trim_end().to_string(),
            structured: Some(structured),
            artifacts: Vec::new(),
            ui_actions: Vec::new(),
            inline_buttons: Vec::new(),
            duration_ms: result.duration_ms,
            error: result.error.clone(),
            suspend_turn: None,
            trusted_host_facts: None,
            output_is_untrusted: false,
        }
    };
    if let Some(action) = focus_ui_action {
        res = res.with_ui_action(action);
    }
    if let Some(ref gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

async fn tool_browser_evaluate(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let raw_expr = args
        .get("expression")
        .or_else(|| args.get("script"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if raw_expr.is_empty() {
        return HermesToolResult::err(
            "browser_evaluate",
            "Missing required 'expression' (or 'script')",
        );
    }
    if let Err(err) = bot_browser::validate_readonly_eval_expression(raw_expr) {
        return HermesToolResult::err("browser_evaluate", err.to_string());
    }
    let ref_id = args
        .get("ref_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (backend, sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_evaluate", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let gate_info = match sess.prepare_step("browser_evaluate", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_evaluate", e.to_string()),
        };
        sess.emit_action_status("Evaluating read-only query...", None, None);
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info))
    } else {
        let backend = match resolve_fallback_backend("browser_evaluate", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        (backend, None, None)
    };

    let effective_expr = if let Some(rid) = ref_id {
        let normalized_rid = bot_browser::normalize_public_ref_id(rid);
        let full_opts = bot_browser::SnapshotCaptureOptions::full_page();
        let snap = match tokio::time::timeout(
            std::time::Duration::from_secs(4),
            backend.snapshot_dom_with_options(&full_opts),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                return HermesToolResult::err(
                    "browser_evaluate",
                    format!("Failed resolving ref_id '{rid}': {e}"),
                );
            }
            Err(_) => {
                return HermesToolResult::err(
                    "browser_evaluate",
                    format!("Timed out resolving ref_id '{rid}'"),
                );
            }
        };
        let matched = snap.interactive_elements.iter().find(|el| {
            el.ref_id == rid
                || bot_browser::normalize_public_ref_id(&el.ref_id) == normalized_rid
        });
        let Some(node) = matched else {
            return HermesToolResult::err(
                "browser_evaluate",
                format!("ref_id '{rid}' not found in current snapshot; take a fresh browser_snapshot"),
            );
        };
        let mut node_loc = SemanticLocator::by_css(node.selector.clone());
        node_loc.name_attr = node.name.clone();
        node_loc.aria_label = node.aria_label.clone();
        node_loc.test_id = node.test_id.clone();
        if node.is_password
            || node
                .input_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("password"))
            || is_sensitive_locator(&node_loc, Some(&node.selector))
        {
            return HermesToolResult::err(
                "browser_evaluate",
                "Refusing to evaluate against sensitive/password element",
            );
        }
        if node.selector.trim().is_empty() {
            return HermesToolResult::err(
                "browser_evaluate",
                format!("ref_id '{rid}' has no resolvable CSS selector for isolated read-only proxy"),
            );
        }
        let sel_json = serde_json::to_string(&node.selector).unwrap_or_else(|_| "\"\"".to_string());
        // Deep composed-tree lookup piercing open Shadow DOM roots (depth <= 10) and same-origin
        // iframes, avoiding blocked keywords so `validate_readonly_eval_expression` always passes.
        let deep_lookup = format!(
            "const __deepQuery = (root, sel, depth) => {{\
               if (!root || depth > 10) return null;\
               try {{ const direct = root.querySelector(sel); if (direct) return direct; }} catch (_) {{}}\
               let nodes = [];\
               try {{ nodes = root.querySelectorAll('*'); }} catch (_) {{}}\
               for (let i = 0; i < nodes.length; i++) {{\
                 const n = nodes[i];\
                 if (n && n.shadowRoot) {{\
                   const hit = __deepQuery(n.shadowRoot, sel, depth + 1);\
                   if (hit) return hit;\
                 }}\
                 if (n && (n.tagName === 'IFRAME' || n.tagName === 'FRAME')) {{\
                   try {{\
                     if (n.contentDocument) {{\
                       const hit = __deepQuery(n.contentDocument, sel, depth + 1);\
                       if (hit) return hit;\
                     }}\
                   }} catch (_) {{}}\
                 }}\
               }}\
               return null;\
             }};\
             const el = __deepQuery(document, {sel_json}, 0);\
             if (!el) {{ throw new Error('Element not found'); }}"
        );
        if raw_expr.starts_with("return ") || raw_expr.contains("; return ") {
            format!("{deep_lookup} {raw_expr}")
        } else {
            format!("{deep_lookup} return (\n{raw_expr}\n);")
        }
    } else {
        raw_expr.to_string()
    };

    let start = Instant::now();
    let eval_res = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        backend.evaluate_readonly_isolated(&effective_expr),
    )
    .await;
    let elapsed_ms = start.elapsed().as_millis() as u64;

    let eval_out = match eval_res {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_evaluate",
                    elapsed_ms,
                    e.to_string(),
                );
            }
            return HermesToolResult::err("browser_evaluate", e.to_string());
        }
        Err(_) => {
            let msg = "browser_evaluate timed out after 6s".to_string();
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_evaluate",
                    elapsed_ms,
                    msg.clone(),
                );
            }
            return HermesToolResult::err("browser_evaluate", msg);
        }
    };

    let mut rendered = if !eval_out.text.is_empty() {
        eval_out.text.clone()
    } else {
        match &eval_out.value {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        }
    };
    if rendered.chars().count() > 8000 {
        let trunc: String = rendered.chars().take(8000).collect();
        rendered = format!("{trunc}\n... (truncated at 8000 chars)");
    }
    let redactor = SecretRedactor::new();
    rendered = redact_single_text(&redactor, &rendered);
    let scan = scan_content_for_injection(&rendered);
    if scan.flagged {
        rendered = format!(
            "[Security warning: potential prompt injection detected in evaluated page data]\n{}",
            scan.sanitized_text
        );
    }

    if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
        let page_url = backend.current_url().await.ok();
        sess.emit_step_completed(
            gate_info.step_index,
            "browser_evaluate",
            elapsed_ms,
            None,
            page_url,
        );
    }

    let res = HermesToolResult::ok(
        "browser_evaluate",
        rendered,
        Some(json!({
            "ok": true,
            "isolated_readonly": true,
            "duration_ms": elapsed_ms,
            "truncated": eval_out.truncated,
            "redacted_count": eval_out.redacted_count,
            "value": eval_out.value,
        })),
    );
    if let Some(ref gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

async fn tool_browser_dialog(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let explicit_action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let inspect_only = matches!(explicit_action.as_deref(), Some("status" | "inspect"));
    let accept_opt = args.get("accept").and_then(Value::as_bool).or_else(|| {
        match explicit_action.as_deref() {
            Some("accept" | "ok" | "confirm") => Some(true),
            Some("dismiss" | "cancel" | "reject") => Some(false),
            _ => None,
        }
    });
    if !inspect_only && accept_opt.is_none() {
        return HermesToolResult::err(
            "browser_dialog",
            "Missing required boolean 'accept' parameter (or action='accept'|'dismiss'|'status')",
        );
    }
    let accept = accept_opt.unwrap_or(false);
    let prompt_text = args
        .get("prompt_text")
        .or_else(|| args.get("text"))
        .and_then(Value::as_str);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let (backend, sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_dialog", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let gate_info = match sess.prepare_step("browser_dialog", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_dialog", e.to_string()),
        };
        if !inspect_only {
            let label = if accept {
                "Accepting page dialog..."
            } else {
                "Dismissing page dialog..."
            };
            sess.emit_action_status(label, None, None);
        }
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info))
    } else {
        let backend = match resolve_fallback_backend("browser_dialog", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        (backend, None, None)
    };

    if inspect_only {
        let active = backend.active_js_dialog();
        let summary = match &active {
            Some(dlg) => format!("Active JavaScript dialog: {}", dlg.summary()),
            None => "No active JavaScript dialog.".to_string(),
        };
        if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
            sess.emit_step_completed(gate_info.step_index, "browser_dialog", 0, None, None);
        }
        let res = HermesToolResult::ok(
            "browser_dialog",
            summary,
            Some(json!({ "ok": true, "has_dialog": active.is_some(), "dialog": active })),
        );
        return if let Some(ref gate_info) = gate_opt {
            attach_resumed_context(res, gate_info)
        } else {
            res
        };
    }

    let baseline = capture_pre_action_baseline(backend.as_ref()).await;
    let start = Instant::now();
    let res = backend.handle_js_dialog(accept, prompt_text).await;
    let elapsed_ms = start.elapsed().as_millis() as u64;

    match res {
        Ok(outcome) => {
            let base_val = serde_json::to_value(&outcome).unwrap_or_else(|_| {
                json!({ "ok": true, "operation": "handle_js_dialog", "accept": accept })
            });
            let action_word = if accept { "Accepted" } else { "Dismissed" };
            let fb = observe_after_browser_action(
                &backend,
                &format!("{action_word} JavaScript dialog ({elapsed_ms}ms)"),
                &baseline,
                PostActionConfig {
                    initial_wait_ms: 60,
                    settle_budget_ms: 280,
                    pending_request_cap_ms: 600,
                    include_snapshot,
                    auto_snapshot_on_change: true,
                    max_elements: 80,
                    max_text_chars: 1800,
                    typed_text: None,
                        submit_key: None,
                },
                base_val,
            )
            .await;
            let page_url = match fb.url.clone() {
                Some(u) if !u.is_empty() => Some(u),
                _ => backend.current_url().await.ok(),
            };
            let mut final_output = fb.output;
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_dialog",
                    elapsed_ms,
                    None,
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                match post_action_host_enforce_and_record(
                    "browser_dialog",
                    "dialog",
                    false,
                    ProtectedPageGuardMode::ObserveOnly,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_dialog", err),
                }
                return attach_resumed_context(
                    HermesToolResult::ok("browser_dialog", final_output, Some(fb.structured)),
                    gate_info,
                );
            }
            HermesToolResult::ok("browser_dialog", final_output, Some(fb.structured))
        }
        Err(e) => {
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_dialog",
                    elapsed_ms,
                    e.to_string(),
                );
            }
            HermesToolResult::err("browser_dialog", e.to_string())
        }
    }
}

fn parse_nested_locator(args: &Value, obj_key: &str, ref_key: &str, sel_key: &str) -> SemanticLocator {
    if let Some(sub) = args.get(obj_key).filter(|v| v.is_object()) {
        let loc = parse_semantic_locator(sub, true);
        if !loc.is_empty() {
            return loc;
        }
    }
    let mut loc = SemanticLocator::default();
    if let Some(rid) = args
        .get(ref_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        loc.ref_id = Some(rid.to_string());
    }
    if let Some(sel) = args
        .get(sel_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        loc.css_selector = Some(sel.to_string());
    }
    loc
}

async fn tool_browser_drag(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let source_loc = parse_nested_locator(&args, "source", "source_ref_id", "source_selector");
    let target_loc = parse_nested_locator(&args, "target", "target_ref_id", "target_selector");
    let from_x = args.get("from_x").and_then(Value::as_f64);
    let from_y = args.get("from_y").and_then(Value::as_f64);
    let to_x = args.get("to_x").and_then(Value::as_f64);
    let to_y = args.get("to_y").and_then(Value::as_f64);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let use_locators = !source_loc.is_empty() && !target_loc.is_empty();
    let use_coords = from_x.is_some() && from_y.is_some() && to_x.is_some() && to_y.is_some();
    if !use_locators && !use_coords {
        return HermesToolResult::err(
            "browser_drag",
            "Provide both 'source' and 'target' locators (or source_ref_id/target_ref_id) OR ('from_x','from_y','to_x','to_y') coordinates",
        );
    }

    let (backend, sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_drag", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let opt_loc = use_locators.then(|| source_loc.clone());
        let gate_info = match sess.prepare_step("browser_drag", opt_loc.clone(), None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_drag", e.to_string()),
        };
        match pre_action_block_payment_or_captcha("browser_drag", &sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(gate_info.step_index, "browser_drag", 0, opt_loc, None);
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_drag",
                        resumed_snapshot,
                        Some(json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true })),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(gate_info.step_index, "browser_drag", 0, &err);
                return HermesToolResult::err("browser_drag", err);
            }
        }
        sess.emit_action_status("Dragging element...", from_x, from_y);
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info))
    } else {
        let backend = match resolve_fallback_backend("browser_drag", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        (backend, None, None)
    };

    let baseline = capture_pre_action_baseline(backend.as_ref()).await;
    let start = Instant::now();
    let res = if use_locators {
        backend.drag_locator(&source_loc, &target_loc).await
    } else {
        backend
            .drag_coords(
                from_x.unwrap_or(0.0),
                from_y.unwrap_or(0.0),
                to_x.unwrap_or(0.0),
                to_y.unwrap_or(0.0),
            )
            .await
    };
    let elapsed_ms = start.elapsed().as_millis() as u64;

    match res {
        Ok(outcome) => {
            if let Some((_, ref sess)) = sess_opt {
                sess.emit_action_status("Dropped element", outcome.x.or(to_x), outcome.y.or(to_y));
            }
            let summary = if use_locators {
                format!(
                    "Dragged {} -> {} ({elapsed_ms}ms)",
                    source_loc.display_label(),
                    target_loc.display_label()
                )
            } else {
                format!(
                    "Dragged ({:.0},{:.0}) -> ({:.0},{:.0}) ({elapsed_ms}ms)",
                    from_x.unwrap_or(0.0),
                    from_y.unwrap_or(0.0),
                    to_x.unwrap_or(0.0),
                    to_y.unwrap_or(0.0)
                )
            };
            let base_val = serde_json::to_value(&outcome)
                .unwrap_or_else(|_| json!({ "ok": true, "operation": "drag" }));
            let fb = observe_after_browser_action(
                &backend,
                &summary,
                &baseline,
                PostActionConfig {
                    initial_wait_ms: 80,
                    settle_budget_ms: 350,
                    pending_request_cap_ms: 800,
                    include_snapshot,
                    auto_snapshot_on_change: true,
                    max_elements: 80,
                    max_text_chars: 1800,
                    typed_text: None,
                        submit_key: None,
                },
                base_val,
            )
            .await;
            let page_url = match fb.url.clone() {
                Some(u) if !u.is_empty() => Some(u),
                _ => backend.current_url().await.ok(),
            };
            let mut final_output = fb.output;
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_drag",
                    elapsed_ms,
                    use_locators.then_some(target_loc),
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                match post_action_host_enforce_and_record(
                    "browser_drag",
                    "drag",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_drag", err),
                }
                return attach_resumed_context(
                    HermesToolResult::ok("browser_drag", final_output, Some(fb.structured)),
                    gate_info,
                );
            }
            HermesToolResult::ok("browser_drag", final_output, Some(fb.structured))
        }
        Err(e) => {
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_drag",
                    elapsed_ms,
                    e.to_string(),
                );
            }
            HermesToolResult::err("browser_drag", e.to_string())
        }
    }
}

async fn tool_browser_paste_rich(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(text) = args.get("text").and_then(Value::as_str) else {
        return HermesToolResult::err("browser_paste_rich", "Missing required 'text' parameter");
    };
    let html = args
        .get("html")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let selector = args
        .get("selector")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let locator = parse_semantic_locator(&args, false);
    let include_snapshot = args
        .get("include_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if is_sensitive_locator(&locator, selector) {
        return HermesToolResult::err(
            "browser_paste_rich",
            "Refusing to paste into password/OTP/token field via browser_paste_rich; use vault_request_card / vault_fill.",
        );
    }

    let (backend, sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("browser_paste_rich", &args, ctx, None).await
        {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = Arc::clone(acquired.session());
        let opt_loc = (!locator.is_empty()).then(|| locator.clone());
        let gate_info = match sess
            .prepare_step("browser_paste_rich", opt_loc.clone(), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_paste_rich", e.to_string()),
        };
        match pre_action_block_payment_or_captcha("browser_paste_rich", &sess, ctx).await {
            Ok(Some(resumed_snapshot)) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_paste_rich",
                    0,
                    opt_loc,
                    None,
                );
                return attach_resumed_context(
                    HermesToolResult::ok(
                        "browser_paste_rich",
                        resumed_snapshot,
                        Some(json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true })),
                    ),
                    &gate_info,
                );
            }
            Ok(None) => {}
            Err(err) => {
                sess.emit_step_failed(gate_info.step_index, "browser_paste_rich", 0, &err);
                return HermesToolResult::err("browser_paste_rich", err);
            }
        }
        sess.emit_action_status("Pasting rich text...", None, None);
        let backend = sess.backend();
        (backend, Some((acquired, sess)), Some(gate_info))
    } else {
        let backend = match resolve_fallback_backend("browser_paste_rich", &args, ctx).await {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        (backend, None, None)
    };

    let baseline = capture_pre_action_baseline(backend.as_ref()).await;
    let start = Instant::now();
    let res = backend.paste_rich_text(&locator, text, html).await;
    let elapsed_ms = start.elapsed().as_millis() as u64;

    match res {
        Ok(outcome) => {
            if let Some((_, ref sess)) = sess_opt {
                sess.emit_action_status("Pasted rich text", outcome.x, outcome.y);
            }
            let target_desc = if locator.is_empty() {
                "focused editor".to_string()
            } else {
                locator.display_label()
            };
            let mode = if html.is_some() {
                "rich HTML+text"
            } else {
                "synthetic text"
            };
            let base_val = serde_json::to_value(&outcome)
                .unwrap_or_else(|_| json!({ "ok": true, "operation": "paste_rich_text" }));
            let fb = observe_after_browser_action(
                &backend,
                &format!(
                    "Pasted {} char(s) ({mode}, zero OS clipboard) into {target_desc} ({elapsed_ms}ms)",
                    text.chars().count()
                ),
                &baseline,
                PostActionConfig {
                    initial_wait_ms: 60,
                    settle_budget_ms: 280,
                    pending_request_cap_ms: 600,
                    include_snapshot,
                    auto_snapshot_on_change: true,
                    max_elements: 80,
                    max_text_chars: 1800,
                    typed_text: None,
                        submit_key: None,
                },
                base_val,
            )
            .await;
            let page_url = match fb.url.clone() {
                Some(u) if !u.is_empty() => Some(u),
                _ => backend.current_url().await.ok(),
            };
            let mut final_output = fb.output;
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                if !locator.is_empty() {
                    sess.record_fill(
                        page_url.clone(),
                        locator.clone(),
                        text,
                        false,
                        None,
                        None,
                        elapsed_ms,
                    );
                }
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_paste_rich",
                    elapsed_ms,
                    (!locator.is_empty()).then_some(locator),
                    page_url.clone(),
                );
                emit_session_live_frame_with_title(
                    sess,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                    "浏览器运行中",
                    false,
                    None,
                    None,
                )
                .await;
                match post_action_host_enforce_and_record(
                    "browser_paste_rich",
                    "paste_rich",
                    false,
                    ProtectedPageGuardMode::EnforceAll,
                    None,
                    sess,
                    ctx,
                    page_url.as_deref(),
                    fb.title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        final_output = resumed_snapshot;
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        final_output = format!("{final_output}\n\n{note}");
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_paste_rich", err),
                }
                return attach_resumed_context(
                    HermesToolResult::ok("browser_paste_rich", final_output, Some(fb.structured)),
                    gate_info,
                );
            }
            HermesToolResult::ok("browser_paste_rich", final_output, Some(fb.structured))
        }
        Err(e) => {
            if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_paste_rich",
                    elapsed_ms,
                    e.to_string(),
                );
            }
            HermesToolResult::err("browser_paste_rich", e.to_string())
        }
    }
}

async fn tool_browser_tabs(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(action) = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err(
            "browser_tabs",
            "Missing required 'action' (list, create, switch, close, adopt, release, create_space, list_spaces, hand_off, take_over, finish)",
        );
    };
    let Some(ref registry) = ctx.browser_sessions else {
        return HermesToolResult::err(
            "browser_tabs",
            "No BrowserSessionRegistry attached to HermesToolContext",
        );
    };
    let space_id_opt = args
        .get("space_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let profile_id_opt = args
        .get("profile_id")
        .or_else(|| args.get("profileId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_tab_id = args
        .get("tab_id")
        .or_else(|| args.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let requesters: Vec<String> = ctx
        .user_id
        .map(|uid| vec![uid.to_string()])
        .or_else(|| registry.default_extension_member_id().map(|m| vec![m]))
        .unwrap_or_default();

    // Auto-adopt any newly opened live CEF popup/child tabs spawned from accessible tabs in this chat.
    let _ = registry.sync_live_cef_popups_for_chat(ctx.chat_id);

    match action.as_str() {
        "list" => {
            let tabs = registry.list_merged_tabs_for_chat(&requesters, ctx.chat_id);
            let mut entries = Vec::with_capacity(tabs.len());
            let mut lines = Vec::new();
            for tab in tabs {
                let mut url = tab.url.clone();
                let mut title = tab.title.clone();
                if !tab.is_chrome_extension {
                    if let Some(sess) = registry.get_session(&tab.tab_id) {
                        let backend = sess.backend();
                        if url.is_none() {
                            url = tokio::time::timeout(
                                std::time::Duration::from_millis(600),
                                backend.current_url(),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .map(|u| redact_url_for_trace(&u));
                        }
                        if title.is_none() {
                            title = tokio::time::timeout(
                                std::time::Duration::from_millis(600),
                                backend.page_title(),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok);
                        }
                    }
                }
                let origin = registry.tab_origin(&tab.tab_id);
                let opener_tab_id = registry.tab_opener(&tab.tab_id);
                let membership = registry.find_tab_ledger_membership(&tab.tab_id);
                let (space_id, ledger_label, effective_origin) = match membership {
                    Some((sid, lbl, orig)) => (Some(sid), Some(lbl), orig),
                    None => (None, None, origin),
                };
                let protected = registry.is_tab_protected_from_close(&tab.tab_id);
                let marker = if tab.active { "*" } else { " " };
                let lbl_part = ledger_label
                    .as_deref()
                    .map(|l| format!("[{l}] "))
                    .unwrap_or_default();
                let orig_tag = match effective_origin {
                    PageOrigin::Agent => "agent",
                    PageOrigin::Unknown => "user/protected",
                };
                let backend_tag = format!("{:?}", tab.backend_kind);
                let prof_part = tab
                    .profile_id
                    .as_deref()
                    .map(|p| format!(" [profile={p}]"))
                    .unwrap_or_default();
                let opener_part = opener_tab_id
                    .as_deref()
                    .map(|o| format!(" [popup from {o}]"))
                    .unwrap_or_default();
                lines.push(format!(
                    "{marker} {lbl_part}{} ({orig_tag}, {backend_tag}{prof_part}{opener_part}) {} — {}",
                    tab.tab_id,
                    title.as_deref().unwrap_or("(untitled)"),
                    url.as_deref().unwrap_or("about:blank"),
                ));
                entries.push(json!({
                    "tab_id": tab.tab_id,
                    "backend": tab.backend_kind,
                    "profile_id": tab.profile_id,
                    "isolated": tab.profile_id.is_some(),
                    "ledger_label": ledger_label,
                    "space_id": space_id,
                    "opener_tab_id": opener_tab_id,
                    "origin": orig_tag,
                    "protected_from_close": protected,
                    "active": tab.active,
                    "is_chrome_extension": tab.is_chrome_extension,
                    "url": url,
                    "title": title,
                }));
            }
            let output = if lines.is_empty() {
                "No browser tabs currently open for this session.".to_string()
            } else {
                format!("Browser tabs ({}):\n{}", lines.len(), lines.join("\n"))
            };
            HermesToolResult::ok(
                "browser_tabs",
                output,
                Some(json!({ "ok": true, "action": "list", "tabs": entries })),
            )
        }
        "create" => {
            let new_tab_id = raw_tab_id
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("atab_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]));
            let effective_profile_id = profile_id_opt
                .map(ToString::to_string)
                .or_else(|| space_id_opt.and_then(|sid| registry.task_space_profile_id(sid)));
            if let Some(ref pid) = effective_profile_id {
                if let Err(err) =
                    super::browser_profile_tools::bind_bot_session_profile(ctx, &new_tab_id, pid)
                {
                    return HermesToolResult::err("browser_tabs", err);
                }
            }
            let initial_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let origin_hint = if let Some(u) = initial_url {
                match validate_browser_navigation_url(u, ctx).await {
                    Ok(orig) => Some(orig),
                    Err(err) => return HermesToolResult::err("browser_tabs", err),
                }
            } else {
                None
            };
            let prev_active_sid = registry.active_session_id();
            let existed_before = registry.get_session(&new_tab_id).is_some();
            let cdp_url = resolve_browser_cdp_endpoint(&args, ctx);
            let sess = match registry
                .resolve_session_for_chat(
                    Some(&new_tab_id),
                    &new_tab_id,
                    ctx.chat_id,
                    ctx.bot_browser.as_ref(),
                    cdp_url.as_deref(),
                    origin_hint.as_ref(),
                )
                .await
            {
                Ok(s) => s,
                Err(e) => {
                    if !existed_before && effective_profile_id.is_some() {
                        registry.clear_tab_profile(&new_tab_id);
                        if let Some(orch) = ctx
                            .bot_browser
                            .as_ref()
                            .cloned()
                            .or_else(|| registry.orchestrator())
                        {
                            let _ = orch.unbind_session_profile(&new_tab_id);
                        }
                    }
                    return HermesToolResult::err("browser_tabs", e.to_string());
                }
            };
            let resolved_backend_kind = sess.backend().backend_kind();
            if let Some(ref pid) = effective_profile_id {
                if resolved_backend_kind == BrowserBackendKind::WkWebView {
                    if !existed_before {
                        let _ = sess.backend().close().await;
                        let _ = registry.unregister_backend(&new_tab_id);
                        if let Some(orch) = ctx
                            .bot_browser
                            .as_ref()
                            .cloned()
                            .or_else(|| registry.orchestrator())
                        {
                            let _ = orch.close_session(&new_tab_id).await;
                            let _ = orch.unbind_session_profile(&new_tab_id);
                        }
                        registry.set_active_session_id(prev_active_sid);
                    }
                    return HermesToolResult::err(
                        "browser_tabs",
                        format!(
                            "Refused to open fingerprint profile '{pid}' on non-isolated WKWebView backend. Install/enable the built-in CEF 156 browser engine (or local Chromium) for isolated fingerprint tabs."
                        ),
                    );
                }
            }
            registry.mark_tab_origin(&new_tab_id, PageOrigin::Agent);
            if ctx.chat_id.is_some() {
                registry.set_tab_visibility(new_tab_id.clone(), ctx.chat_id, true);
            }
            if ctx.session_id.starts_with("local_chat_")
                || ctx.session_id.starts_with("local_group_")
            {
                let owner_tid = super::browser_session::extract_embedded_thread_id(&ctx.session_id);
                registry.set_tab_owner_thread(&new_tab_id, owner_tid.as_deref());
            }

            let include_snapshot = args
                .get("include_snapshot")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut post_nav_snapshot: Option<BrowserSnapshot> = None;
            let mut post_nav_advisory: Option<String> = None;
            if let Some(u) = initial_url {
                if let Err(err) =
                    enforce_origin_policy_and_approval("browser_tabs", u, ctx, &sess).await
                {
                    if !existed_before {
                        let _ = sess.backend().close().await;
                        let _ = registry.unregister_backend(&new_tab_id);
                        if let Some(orch) = ctx
                            .bot_browser
                            .as_ref()
                            .cloned()
                            .or_else(|| registry.orchestrator())
                        {
                            let _ = orch.close_session(&new_tab_id).await;
                            let _ = orch.unbind_session_profile(&new_tab_id);
                        }
                        registry.set_active_session_id(prev_active_sid);
                    }
                    return HermesToolResult::err("browser_tabs", err);
                }
                registry.set_active_session_id(Some(new_tab_id.clone()));
                let mut nav_res = sess.backend().navigate(u).await;
                if let Err(ref err) = nav_res {
                    match try_approve_backend_origin_error("browser_tabs", err, ctx, &sess).await {
                        Ok(true) => {
                            nav_res = sess.backend().navigate(u).await;
                        }
                        Ok(false) => {}
                        Err(denied_msg) => return HermesToolResult::err("browser_tabs", denied_msg),
                    }
                }
                if let Err(e) = nav_res {
                    return HermesToolResult::err("browser_tabs", e.to_string());
                }
                match post_action_host_enforce_and_record(
                    "browser_tabs",
                    "create_tab",
                    true,
                    ProtectedPageGuardMode::Navigation,
                    None,
                    &sess,
                    ctx,
                    Some(u),
                    None,
                )
                .await
                {
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        post_nav_advisory = Some(note);
                    }
                    Ok(PostActionHostOutcome::TakeoverResumed(note)) => {
                        post_nav_advisory = Some(note);
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => return HermesToolResult::err("browser_tabs", err),
                }
                if include_snapshot {
                    let vp = bot_browser::SnapshotCaptureOptions::viewport();
                    if let Ok(Ok(mut snap)) = tokio::time::timeout(
                        std::time::Duration::from_secs(4),
                        sess.backend().snapshot_dom_with_options(&vp),
                    )
                    .await
                    {
                        redact_snapshot_for_observation(&mut snap);
                        post_nav_snapshot = Some(snap);
                    }
                }
                emit_session_live_frame_with_title(
                    &sess,
                    post_nav_snapshot.as_ref().map(|s| s.url.as_str()).or(Some(u)),
                    post_nav_snapshot.as_ref().map(|s| s.title.as_str()),
                    "运行中 · 已新建标签页",
                    false,
                    None,
                    None,
                )
                .await;
            } else {
                registry.set_active_session_id(Some(new_tab_id.clone()));
            }
            let ui_action = focus_tab_in_host_and_emit(
                registry,
                &sess,
                post_nav_snapshot
                    .as_ref()
                    .map(|s| s.url.clone())
                    .or_else(|| initial_url.map(ToString::to_string)),
                post_nav_snapshot.as_ref().map(|s| s.title.clone()),
                ctx,
            );
            let ledger_page = if let Some(sid) = space_id_opt {
                registry.add_tab_to_space(sid, &new_tab_id, PageOrigin::Agent).ok()
            } else {
                None
            };
            let mut summary = format!(
                "Created agent-owned tab '{}'{}{} (backend={:?})",
                new_tab_id,
                ledger_page
                    .as_ref()
                    .map(|p| format!(" (ledger label {})", p.label))
                    .unwrap_or_default(),
                effective_profile_id
                    .as_deref()
                    .map(|p| format!(" [isolated fingerprint profile={p}]"))
                    .unwrap_or_default(),
                resolved_backend_kind,
            );
            if let Some(ref snap) = post_nav_snapshot {
                summary.push('\n');
                summary.push_str(&format_snapshot_compact_for_llm(snap, 80, 1800, false));
            }
            if let Some(ref note) = post_nav_advisory {
                summary.push_str(&format!("\n\n{note}"));
            }
            HermesToolResult::ok(
                "browser_tabs",
                summary,
                Some(json!({
                    "ok": true,
                    "action": "create",
                    "tab_id": new_tab_id,
                    "backend": resolved_backend_kind,
                    "isolated": effective_profile_id.is_some(),
                    "origin": "agent",
                    "profile_id": effective_profile_id,
                    "ledger_label": ledger_page.as_ref().map(|p| p.label.clone()),
                    "space_id": space_id_opt,
                    "url": post_nav_snapshot.as_ref().map(|s| s.url.clone()),
                    "title": post_nav_snapshot.as_ref().map(|s| s.title.clone()),
                })),
            )
            .with_ui_action(ui_action)
        }
        "switch" => {
            if let Some(raw_id) = raw_tab_id {
                let direct = registry.resolve_tab_or_label(space_id_opt, raw_id);
                if !direct.starts_with("chrome:")
                    && registry.get_session(&direct).is_some()
                    && !registry.can_chat_access_tab(&direct, ctx.chat_id)
                {
                    return HermesToolResult::err(
                        "browser_tabs",
                        format!("Browser tab '{direct}' is isolated from this bot."),
                    );
                }
            }
            let query = bot_browser::BrowserRunTabQuery {
                label: args
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                target_id: raw_tab_id.map(ToString::to_string),
                index: args
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
                url: args
                    .get("url")
                    .or_else(|| args.get("url_contains"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                title: args
                    .get("title")
                    .or_else(|| args.get("title_contains"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            };
            let resolved = match resolve_accessible_tab_id_flexible(
                registry,
                &requesters,
                ctx.chat_id,
                space_id_opt,
                &query,
            )
            .await
            {
                Ok(id) => id,
                Err(err) => {
                    // Preserve explicit chrome: tab resolution if not yet listed in merged cache.
                    if let Some(raw_id) = raw_tab_id {
                        if raw_id.starts_with("chrome:") {
                            raw_id.to_string()
                        } else {
                            return HermesToolResult::err("browser_tabs", err);
                        }
                    } else {
                        return HermesToolResult::err("browser_tabs", err);
                    }
                }
            };
            let include_snapshot = args
                .get("include_snapshot")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !resolved.starts_with("chrome:") && !registry.can_chat_access_tab(&resolved, ctx.chat_id) {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!("Browser tab '{resolved}' is isolated from this bot."),
                );
            }
            let sess = if let Some(existing) = registry.get_session(&resolved) {
                existing
            } else if resolved.starts_with("chrome:") {
                match registry.resolve_chrome_extension_session(
                    &requesters,
                    &resolved,
                    ctx.browser_host_facts.clone(),
                ) {
                    Ok(s) => s,
                    Err(e) => return HermesToolResult::err("browser_tabs", e.to_string()),
                }
            } else {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!("Browser tab '{resolved}' not found"),
                );
            };
            let mut snap_opt: Option<BrowserSnapshot> = None;
            if include_snapshot {
                let vp = bot_browser::SnapshotCaptureOptions::viewport();
                if let Ok(Ok(mut snap)) = tokio::time::timeout(
                    std::time::Duration::from_secs(4),
                    sess.backend().snapshot_dom_with_options(&vp),
                )
                .await
                {
                    redact_snapshot_for_observation(&mut snap);
                    snap_opt = Some(snap);
                }
            }
            let live_url = snap_opt
                .as_ref()
                .map(|s| s.url.clone())
                .filter(|u| !u.is_empty())
                .or_else(|| None);
            let live_title = snap_opt
                .as_ref()
                .map(|s| s.title.clone())
                .filter(|t| !t.is_empty());
            let ui_action = focus_tab_in_host_and_emit(
                registry,
                &sess,
                live_url.clone(),
                live_title.clone(),
                ctx,
            );
            emit_session_live_frame_with_title(
                &sess,
                live_url.as_deref(),
                live_title.as_deref(),
                "已切换标签页",
                false,
                None,
                None,
            )
            .await;

            let mut output = format!("Switched active browser tab to '{resolved}'");
            if let Some(ref snap) = snap_opt {
                output.push('\n');
                output.push_str(&format_snapshot_compact_for_llm(snap, 80, 1800, false));
            }
            HermesToolResult::ok(
                "browser_tabs",
                output,
                Some(json!({
                    "ok": true,
                    "action": "switch",
                    "tab_id": resolved,
                    "url": live_url,
                    "title": live_title,
                })),
            )
            .with_ui_action(ui_action)
        }
        "close" => {
            let Some(raw_id) = raw_tab_id else {
                return HermesToolResult::err("browser_tabs", "Missing 'tab_id' for action='close'");
            };
            let resolved = registry.resolve_tab_or_label(space_id_opt, raw_id);
            if registry.is_tab_protected_from_close(&resolved) {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!(
                        "Refusing to close user-opened or protected tab '{resolved}' (PageOrigin::Unknown / Chrome tab). Use action='release' to stop tracking without closing it."
                    ),
                );
            }
            if !registry.can_chat_access_tab(&resolved, ctx.chat_id) {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!("Browser tab '{resolved}' is isolated from this bot."),
                );
            }
            if let Some(sess) = registry.get_session(&resolved) {
                let _ = sess.backend().close().await;
            }
            registry.record_tab_closed_in_ledgers(&resolved);
            let _ = registry.unregister_backend(&resolved);
            if let Some(orch) = ctx
                .bot_browser
                .as_ref()
                .cloned()
                .or_else(|| registry.orchestrator())
            {
                let _ = orch.close_session(&resolved).await;
                let _ = orch.unbind_session_profile(&resolved);
            }
            HermesToolResult::ok(
                "browser_tabs",
                format!("Closed agent-owned browser tab '{resolved}'"),
                Some(json!({ "ok": true, "action": "close", "tab_id": resolved })),
            )
        }
        "adopt" => {
            let Some(raw_id) = raw_tab_id else {
                return HermesToolResult::err("browser_tabs", "Missing 'tab_id' for action='adopt'");
            };
            let Some(sid) = space_id_opt else {
                return HermesToolResult::err("browser_tabs", "Missing 'space_id' for action='adopt'");
            };
            let resolved = registry.resolve_tab_or_label(Some(sid), raw_id);
            if !resolved.starts_with("chrome:") && !registry.can_chat_access_tab(&resolved, ctx.chat_id) {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!("Browser tab '{resolved}' is isolated from this bot."),
                );
            }
            if registry.get_session(&resolved).is_none() {
                return HermesToolResult::err(
                    "browser_tabs",
                    format!("Browser tab '{resolved}' not found"),
                );
            }
            let origin = registry.tab_origin(&resolved);
            match registry.add_tab_to_space(sid, &resolved, origin) {
                Ok(page) => HermesToolResult::ok(
                    "browser_tabs",
                    format!(
                        "Adopted tab '{}' into TaskSpace '{}' as {} (origin={:?})",
                        page.target_id, sid, page.label, page.opened_by
                    ),
                    Some(json!({
                        "ok": true,
                        "action": "adopt",
                        "space_id": sid,
                        "tab_id": page.target_id,
                        "ledger_label": page.label,
                        "opened_by": page.opened_by,
                    })),
                ),
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        "release" => {
            let Some(raw_id) = raw_tab_id else {
                return HermesToolResult::err("browser_tabs", "Missing 'tab_id' for action='release'");
            };
            match registry.release_tab_from_space(space_id_opt, raw_id) {
                Ok((sid, released)) => HermesToolResult::ok(
                    "browser_tabs",
                    format!(
                        "Released tab '{}' ({}) from TaskSpace '{}' without closing it",
                        released.target_id, released.label, sid
                    ),
                    Some(json!({
                        "ok": true,
                        "action": "release",
                        "space_id": sid,
                        "tab_id": released.target_id,
                        "ledger_label": released.label,
                    })),
                ),
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        "create_space" => {
            let space_name = args
                .get("space_name")
                .or_else(|| args.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Fabushi Agent Space");
            let initial_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            // Fail-closed pre-validation BEFORE opening any tab or allocating any TaskSpace.
            let validated_profile_mgr = if let Some(pid) = profile_id_opt {
                let (runtime, _) = match super::browser_profile_tools::resolve_profiles_runtime(ctx)
                {
                    Ok(pair) => pair,
                    Err(err) => {
                        return HermesToolResult::err(
                            "browser_tabs",
                            format!("Cannot bind fingerprint profile '{pid}': {err}"),
                        );
                    }
                };
                let mgr = match runtime.manager() {
                    Ok(m) => m,
                    Err(err) => {
                        return HermesToolResult::err(
                            "browser_tabs",
                            format!("Cannot open fingerprint profile store for '{pid}': {err}"),
                        );
                    }
                };
                match mgr.get_profile(pid) {
                    Ok(p) if !p.spec.bot_accessible => {
                        return HermesToolResult::err(
                            "browser_tabs",
                            format!(
                                "Fingerprint profile '{pid}' has bot_accessible=false and cannot be bound by bots"
                            ),
                        );
                    }
                    Ok(_) => Some((mgr, pid.to_string())),
                    Err(err) => {
                        return HermesToolResult::err(
                            "browser_tabs",
                            format!("Fingerprint profile '{pid}' not found: {err}"),
                        );
                    }
                }
            } else {
                None
            };

            if let Some((_, ref pid)) = validated_profile_mgr {
                let orch_opt = ctx
                    .bot_browser
                    .as_ref()
                    .cloned()
                    .or_else(|| registry.orchestrator());
                if orch_opt.is_none() && registry.has_native_backend_factory() {
                    return HermesToolResult::err(
                        "browser_tabs",
                        format!(
                            "Cannot create isolated fingerprint TaskSpace for profile '{pid}' because the native WKWebView backend is active and no CEF/Chromium browser orchestrator is attached (refused non-isolated WKWebView fallback)."
                        ),
                    );
                }
                if let Some(existing_tid) = raw_tab_id {
                    if let Some(existing_sess) = registry.get_session(existing_tid) {
                        if existing_sess.backend().backend_kind() == BrowserBackendKind::WkWebView {
                            return HermesToolResult::err(
                                "browser_tabs",
                                format!(
                                    "Cannot attach existing WKWebView tab '{existing_tid}' to isolated fingerprint TaskSpace for profile '{pid}'."
                                ),
                            );
                        }
                    }
                    if let Some(existing_pid) =
                        registry.effective_tab_profile_id(existing_tid, orch_opt.as_ref())
                    {
                        if existing_pid != *pid {
                            return HermesToolResult::err(
                                "browser_tabs",
                                format!(
                                    "Cannot attach tab '{existing_tid}' (bound to profile '{existing_pid}') to fingerprint TaskSpace for profile '{pid}'."
                                ),
                            );
                        }
                    }
                }
            }

            let mut initial_tab = raw_tab_id.map(ToString::to_string);
            let mut initial_backend_kind: Option<BrowserBackendKind> = None;
            if let Some(u) = initial_url {
                let origin_hint = match validate_browser_navigation_url(u, ctx).await {
                    Ok(orig) => orig,
                    Err(err) => return HermesToolResult::err("browser_tabs", err),
                };
                let tab_id = initial_tab.clone().unwrap_or_else(|| {
                    format!("atab_{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
                });
                let prev_active_sid = registry.active_session_id();
                let existed_before = registry.get_session(&tab_id).is_some();
                if let Some((_, ref pid)) = validated_profile_mgr {
                    if let Err(err) =
                        super::browser_profile_tools::bind_bot_session_profile(ctx, &tab_id, pid)
                    {
                        return HermesToolResult::err("browser_tabs", err);
                    }
                }
                let cdp_url = resolve_browser_cdp_endpoint(&args, ctx);
                let sess = match registry
                    .resolve_session_for_chat(
                        Some(&tab_id),
                        &tab_id,
                        ctx.chat_id,
                        ctx.bot_browser.as_ref(),
                        cdp_url.as_deref(),
                        Some(&origin_hint),
                    )
                    .await
                {
                    Ok(s) => s,
                    Err(e) => {
                        if !existed_before && validated_profile_mgr.is_some() {
                            registry.clear_tab_profile(&tab_id);
                            if let Some(orch) = ctx
                                .bot_browser
                                .as_ref()
                                .cloned()
                                .or_else(|| registry.orchestrator())
                            {
                                let _ = orch.unbind_session_profile(&tab_id);
                            }
                        }
                        return HermesToolResult::err("browser_tabs", e.to_string());
                    }
                };
                let resolved_backend_kind = sess.backend().backend_kind();
                if let Some((_, ref pid)) = validated_profile_mgr {
                    if resolved_backend_kind == BrowserBackendKind::WkWebView {
                        if !existed_before {
                            let _ = sess.backend().close().await;
                            let _ = registry.unregister_backend(&tab_id);
                            if let Some(orch) = ctx
                                .bot_browser
                                .as_ref()
                                .cloned()
                                .or_else(|| registry.orchestrator())
                            {
                                let _ = orch.close_session(&tab_id).await;
                                let _ = orch.unbind_session_profile(&tab_id);
                            }
                            registry.set_active_session_id(prev_active_sid);
                        }
                        return HermesToolResult::err(
                            "browser_tabs",
                            format!(
                                "Refused to create fingerprint TaskSpace for profile '{pid}' on non-isolated WKWebView backend. Install/enable the built-in CEF 156 browser engine (or local Chromium) for isolated fingerprint tabs."
                            ),
                        );
                    }
                }
                initial_backend_kind = Some(resolved_backend_kind);
                registry.mark_tab_origin(&tab_id, PageOrigin::Agent);
                if ctx.chat_id.is_some() {
                    registry.set_tab_visibility(tab_id.clone(), ctx.chat_id, true);
                }
                if ctx.session_id.starts_with("local_chat_")
                    || ctx.session_id.starts_with("local_group_")
                {
                    let owner_tid =
                        super::browser_session::extract_embedded_thread_id(&ctx.session_id);
                    registry.set_tab_owner_thread(&tab_id, owner_tid.as_deref());
                }
                if let Err(err) =
                    enforce_origin_policy_and_approval("browser_tabs", u, ctx, &sess).await
                {
                    if !existed_before {
                        let _ = sess.backend().close().await;
                        let _ = registry.unregister_backend(&tab_id);
                        if let Some(orch) = ctx
                            .bot_browser
                            .as_ref()
                            .cloned()
                            .or_else(|| registry.orchestrator())
                        {
                            let _ = orch.close_session(&tab_id).await;
                            let _ = orch.unbind_session_profile(&tab_id);
                        }
                        registry.set_active_session_id(prev_active_sid);
                    }
                    return HermesToolResult::err("browser_tabs", err);
                }
                if let Err(e) = sess.backend().navigate(u).await {
                    return HermesToolResult::err("browser_tabs", e.to_string());
                }
                if let Err(err) = post_action_host_enforce_and_record(
                    "browser_tabs",
                    "create_space",
                    true,
                    ProtectedPageGuardMode::Navigation,
                    None,
                    &sess,
                    ctx,
                    Some(u),
                    None,
                )
                .await
                {
                    return HermesToolResult::err("browser_tabs", err);
                }
                initial_tab = Some(tab_id);
            }
            match registry.create_task_space(
                space_id_opt,
                space_name,
                initial_tab.as_deref(),
                ctx.chat_id,
            ) {
                Ok(mut rec) => {
                    if let Some((mgr, pid)) = validated_profile_mgr {
                        let _ = mgr.bind_space(&pid, &rec.space_id);
                        if let Some(updated) =
                            registry.set_task_space_profile(&rec.space_id, Some(&pid))
                        {
                            rec = updated;
                        }
                    }
                    HermesToolResult::ok(
                        "browser_tabs",
                        format!(
                            "Created TaskSpace '{}' (id={}{}{})",
                            rec.name,
                            rec.space_id,
                            rec.profile_id
                                .as_deref()
                                .map(|p| format!(", profile_id={p}"))
                                .unwrap_or_default(),
                            initial_backend_kind
                                .map(|b| format!(", backend={b:?}"))
                                .unwrap_or_default(),
                        ),
                        Some(json!({
                            "ok": true,
                            "action": "create_space",
                            "space": rec,
                            "backend": initial_backend_kind,
                            "isolated": rec.profile_id.is_some(),
                        })),
                    )
                }
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        "list_spaces" => {
            let spaces = registry.list_task_spaces(ctx.chat_id);
            let round_status_line = format_registry_round_status_line(&registry, ctx.chat_id);
            let mut output = if spaces.is_empty() {
                "No active TaskSpaces.".to_string()
            } else {
                let lines: Vec<String> = spaces
                    .iter()
                    .map(|sp| {
                        format!(
                            "- {} ({}) status={} tabs={} user_control_pending={}",
                            sp.name,
                            sp.space_id,
                            sp.status,
                            sp.tabs.len(),
                            sp.user_control_pending
                        )
                    })
                    .collect();
                format!("TaskSpaces ({}):\n{}", spaces.len(), lines.join("\n"))
            };
            if let Some(ref line) = round_status_line {
                output.push('\n');
                output.push_str(line);
            }
            HermesToolResult::ok(
                "browser_tabs",
                output,
                Some(json!({
                    "ok": true,
                    "action": "list_spaces",
                    "spaces": spaces,
                    "round_status_line": round_status_line,
                })),
            )
        }
        "popups" => {
            let sid = raw_tab_id
                .map(|t| registry.resolve_tab_or_label(space_id_opt, t))
                .or_else(|| registry.active_session_id_for_chat(ctx.chat_id))
                .unwrap_or_else(|| resolve_session_id(&args, ctx));
            let mut popups = registry
                .get_session(&sid)
                .map(|s| s.backend().take_recent_popups())
                .unwrap_or_default();
            let mut seen_targets: std::collections::HashSet<String> =
                popups.iter().map(|p| p.target_id.clone()).collect();
            let host_opt = registry
                .get_session(&sid)
                .and_then(|s| s.backend().cef_surface_target().map(|(h, _)| h));
            // Remap raw CEF target_ids to registered session IDs where available.
            for p in &mut popups {
                if let (Some(h), Some(cid)) = (&host_opt, parse_cef_tab_id_loose(&p.target_id)) {
                    if let Some(mapped) = registry.find_session_id_by_cef_tab(h, cid) {
                        p.target_id = mapped.clone();
                        seen_targets.insert(mapped);
                    }
                }
            }
            // Also include all currently open child/popup tabs spawned from `sid` (non-destructive).
            for child_sid in registry.child_sessions_for_opener(&sid, ctx.chat_id) {
                if seen_targets.insert(child_sid.clone()) {
                    let (url, title) = if let Some(cs) = registry.get_session(&child_sid) {
                        wait_briefly_for_popup_metadata(&cs, String::new(), String::new()).await
                    } else {
                        (String::new(), String::new())
                    };
                    popups.push(bot_browser::types::PopupEvent {
                        target_id: child_sid,
                        url,
                        title,
                        opener_target_id: Some(sid.clone()),
                        opener_frame_id: None,
                        opened_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                }
            }
            let summary = if popups.is_empty() {
                format!("No open or recent popups recorded for tab '{sid}'.")
            } else {
                let lines: Vec<String> = popups
                    .iter()
                    .map(|p| {
                        format!(
                            "- tab_id={} url={} title={:?}",
                            p.target_id,
                            redact_url_for_trace(&p.url),
                            p.title
                        )
                    })
                    .collect();
                format!(
                    "Popups for '{}' ({}):\n{}\n👉 Call `browser_tabs(action=\"switch\", tab_id=\"<tab_id>\")` to switch to any popup.",
                    sid,
                    popups.len(),
                    lines.join("\n")
                )
            };
            HermesToolResult::ok(
                "browser_tabs",
                summary,
                Some(json!({ "ok": true, "action": "popups", "session_id": sid, "popups": popups })),
            )
        }
        "hand_off" => {
            let Some(sid) = space_id_opt else {
                return HermesToolResult::err("browser_tabs", "Missing 'space_id' for action='hand_off'");
            };
            let reason = args.get("reason").and_then(Value::as_str);
            match registry.hand_off_task_space(sid, reason) {
                Ok(rec) => {
                    let round_status_line =
                        format_registry_round_status_line(&registry, ctx.chat_id);
                    let mut out = format!(
                        "Handed off TaskSpace '{}' ({}) to user control; any tabs opened by the user will be protected.",
                        rec.name, rec.space_id
                    );
                    if let Some(ref line) = round_status_line {
                        out.push('\n');
                        out.push_str(line);
                    }
                    HermesToolResult::ok(
                        "browser_tabs",
                        out,
                        Some(json!({
                            "ok": true,
                            "action": "hand_off",
                            "space": rec,
                            "round_status_line": round_status_line,
                        })),
                    )
                }
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        "take_over" => {
            let Some(sid) = space_id_opt else {
                return HermesToolResult::err("browser_tabs", "Missing 'space_id' for action='take_over'");
            };
            match registry.take_over_task_space(sid) {
                Ok(rec) => {
                    let round_status_line =
                        format_registry_round_status_line(&registry, ctx.chat_id);
                    let mut out = format!(
                        "Resumed agent control on TaskSpace '{}' ({})",
                        rec.name, rec.space_id
                    );
                    if let Some(ref line) = round_status_line {
                        out.push('\n');
                        out.push_str(line);
                    }
                    HermesToolResult::ok(
                        "browser_tabs",
                        out,
                        Some(json!({
                            "ok": true,
                            "action": "take_over",
                            "space": rec,
                            "round_status_line": round_status_line,
                        })),
                    )
                }
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        "finish" => {
            let Some(sid) = space_id_opt else {
                return HermesToolResult::err("browser_tabs", "Missing 'space_id' for action='finish'");
            };
            let keep_policy = args
                .get("keep")
                .and_then(|v| {
                    v.as_str()
                        .map(ToString::to_string)
                        .or_else(|| v.as_bool().map(|b| if b { "all" } else { "none" }.to_string()))
                })
                .unwrap_or_else(|| "results".to_string());
            let keep_tab_ids: Vec<String> = args
                .get("keep_tab_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            match registry.plan_and_persist_task_space_finish(sid, &keep_policy, &keep_tab_ids) {
                Ok(summary) => {
                    for tid in &summary.plan.close_targets {
                        if let Some(sess) = registry.get_session(tid) {
                            let _ = sess.backend().close().await;
                        }
                        let _ = registry.unregister_backend(tid);
                        if let Some(orch) = registry.orchestrator() {
                            let _ = orch.close_session(tid).await;
                        }
                    }
                    let round_status_line =
                        format_registry_round_status_line(&registry, ctx.chat_id);
                    let mut out = format!(
                        "Finished TaskSpace '{}' ({}): closed {} agent tab(s), retained {} result tab(s), preserved {} user tab(s).",
                        summary.name,
                        summary.space_id,
                        summary.plan.close_targets.len(),
                        summary.plan.retain_targets.len(),
                        summary.plan.preserved_user_targets.len(),
                    );
                    if let Some(ref line) = round_status_line {
                        out.push('\n');
                        out.push_str(line);
                    }
                    HermesToolResult::ok(
                        "browser_tabs",
                        out,
                        Some(json!({
                            "ok": true,
                            "action": "finish",
                            "summary": summary,
                            "round_status_line": round_status_line,
                        })),
                    )
                }
                Err(e) => HermesToolResult::err("browser_tabs", e.to_string()),
            }
        }
        other => HermesToolResult::err(
            "browser_tabs",
            format!(
                "Unknown browser_tabs action '{other}'; use list, create, switch, close, adopt, release, create_space, list_spaces, hand_off, take_over, finish, or popups"
            ),
        ),
    }
}

async fn tool_browser_extract_text(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let selector = args
        .get("selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let locator = parse_semantic_locator(&args, true);
    if locator.is_empty() {
        return HermesToolResult::err(
            "browser_extract_text",
            "Provide a ref_id, semantic locator (test_id, aria_label, role, text_anchor/text, name_attr), or selector",
        );
    }
    if is_sensitive_locator(&locator, selector) {
        return HermesToolResult::err(
            "browser_extract_text",
            "Refusing to extract text from a sensitive/password element.",
        );
    }
    let output_key = args
        .get("output_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("extracted_text")
        .to_string();

    if ctx.browser_sessions.is_some() {
        let acquired =
            match resolve_and_lock_session("browser_extract_text", &args, ctx, None).await {
                Ok(a) => a,
                Err(err_res) => return err_res,
            };
        let sess = acquired.session();
        let gate_info = match sess
            .prepare_step("browser_extract_text", Some(locator.clone()), None)
            .await
        {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("browser_extract_text", e.to_string()),
        };
        let start = Instant::now();
        let res = sess.backend().extract_text_locator(&locator).await;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(raw_text) => {
                let (mut safe_text, _) = SecretRedactor::new().redact_text(&raw_text);
                if looks_like_secret_value(&safe_text) {
                    safe_text = "[REDACTED]".to_string();
                }
                let page_url = sess.backend().current_url().await.ok();
                sess.record_extract_text(
                    page_url.clone(),
                    locator.clone(),
                    output_key.clone(),
                    elapsed_ms,
                );
                sess.emit_step_completed(
                    gate_info.step_index,
                    "browser_extract_text",
                    elapsed_ms,
                    Some(locator),
                    page_url,
                );
                let tool_res = HermesToolResult::ok(
                    "browser_extract_text",
                    safe_text.clone(),
                    Some(json!({ "output_key": output_key, "text": safe_text })),
                );
                attach_resumed_context(tool_res, &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_extract_text",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("browser_extract_text", e.to_string())
            }
        };
    }

    let backend = match resolve_fallback_backend("browser_extract_text", &args, ctx).await {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };
    match backend.extract_text_locator(&locator).await {
        Ok(raw_text) => {
            let (mut safe_text, _) = SecretRedactor::new().redact_text(&raw_text);
            if looks_like_secret_value(&safe_text) {
                safe_text = "[REDACTED]".to_string();
            }
            HermesToolResult::ok(
                "browser_extract_text",
                safe_text.clone(),
                Some(json!({ "output_key": output_key, "text": safe_text })),
            )
        }
        Err(e) => HermesToolResult::err("browser_extract_text", e.to_string()),
    }
}

async fn tool_browser_request_takeover(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(reason) = args
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("browser_request_takeover", "Missing required 'reason'");
    };
    let wait_for_finish = args
        .get("wait_for_finish")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let record_checkpoint = args
        .get("record_checkpoint")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let explicit_sensitive = args
        .get("sensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let acquired =
        match resolve_and_lock_session("browser_request_takeover", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
    let sess = acquired.session();
    let gate_info = match sess
        .prepare_step("browser_request_takeover", None, None)
        .await
    {
        Ok(g) => g,
        Err(e) => return HermesToolResult::err("browser_request_takeover", e.to_string()),
    };
    let sid = sess.session_id().to_string();

    let ui_action = HermesUiAction {
        action_type: "browser_takeover_requested".to_string(),
        payload: json!({"session_id": sid, "reason": reason, "wait_for_finish": wait_for_finish, }),
    };
    ctx.emit_ui(&ui_action);

    emit_session_live_frame(
        sess,
        None,
        "等待中 · 须采取行动",
        true,
        Some(reason.to_string()),
        None,
    )
    .await;

    struct TakeoverPinGuard {
        orch: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
        sid: String,
    }
    impl Drop for TakeoverPinGuard {
        fn drop(&mut self) {
            self.orch.unpin_session(&self.sid);
        }
    }
    let _takeover_pin_guard = resolve_orchestrator_for_session(ctx, sess).map(|orch| {
        orch.pin_session(&sid);
        TakeoverPinGuard {
            orch,
            sid: sid.clone(),
        }
    });

    let start = Instant::now();
    let structured_takeover = {
        let cur_url = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            sess.backend().current_url(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
        let cur_origin_opt = NormalizedOrigin::parse(&cur_url)
            .ok()
            .map(|o| o.as_str().to_string());
        let cur_origin = cur_origin_opt
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let detected_reason = if should_enforce_origin_policy(ctx) {
            let vault_available =
                resolve_vault_available_for_origin(ctx, sess, cur_origin_opt.as_deref());
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                sess.backend().inspect_page_protection_signals(),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|signals| signals.detect_takeover_reason(vault_available))
        } else {
            None
        };
        let tr = detected_reason.unwrap_or_else(|| {
            if explicit_sensitive {
                TakeoverReason::SensitiveAction {
                    origin: cur_origin,
                    description: reason.to_string(),
                }
            } else {
                TakeoverReason::UserAssist {
                    origin: cur_origin,
                    description: reason.to_string(),
                }
            }
        });
        if let Some(ref facts) = ctx.browser_host_facts {
            facts.record_takeover(tr.clone());
        }
        if let Some(ref ptx) = ctx.browser_parent_event_tx {
            let _ = ptx
                .send(HermesEvent::BrowserTakeoverRequired {
                    subagent_session_id: ctx.browser_subagent_session_id.clone(),
                    browser_session_id: sid.clone(),
                    reason: tr.clone(),
                })
                .await;
        }
        Some(tr)
    };
    match sess
        .request_structured_takeover_and_wait(
            reason,
            structured_takeover,
            wait_for_finish,
            record_checkpoint,
        )
        .await
    {
        Ok(outcome) => {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_request_takeover",
                elapsed_ms,
                None,
                outcome.current_url.clone(),
            );
            // On takeover resume, run unified host verification in ObserveOnly mode: still wipes
            // `uploads/` and re-verifies origin policy on cross-origin transitions + syncs
            // HostFacts, without re-suspending in a takeover loop if the page still shows an auth
            // error screen.
            let mut post_takeover_snapshot: Option<String> = None;
            let mut post_takeover_notice: Option<String> = None;
            if outcome.resumed {
                match post_action_host_enforce_and_record(
                    "browser_request_takeover",
                    "takeover_resume",
                    false,
                    ProtectedPageGuardMode::ObserveOnly,
                    None,
                    sess,
                    ctx,
                    outcome.current_url.as_deref(),
                    outcome.page_title.as_deref(),
                )
                .await
                {
                    Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                        post_takeover_snapshot = Some(resumed_snapshot);
                    }
                    Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                        post_takeover_notice = Some(note);
                    }
                    Ok(PostActionHostOutcome::Clean) => {}
                    Err(err) => {
                        return HermesToolResult::err("browser_request_takeover", err);
                    }
                }
            }
            let mut msg = if let Some(refreshed) = post_takeover_snapshot {
                refreshed
            } else if outcome.resumed {
                let base = format!(
                    "User completed browser takeover for session '{}' (URL: {}, title: {}). Live DOM refreshed. Continue executing the remaining task now.",
                    outcome.session_id,
                    outcome.current_url.as_deref().unwrap_or("unknown"),
                    outcome.page_title.as_deref().unwrap_or(""),
                );
                let live_snap = match outcome.snapshot.clone() {
                    Some(mut snap) => {
                        redact_snapshot_for_observation(&mut snap);
                        Some(snap)
                    }
                    None => tokio::time::timeout(
                        std::time::Duration::from_secs(4),
                        sess.backend().snapshot_dom(),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|mut snap| {
                        redact_snapshot_for_observation(&mut snap);
                        snap
                    }),
                };
                if let Some(snap) = live_snap {
                    format!(
                        "{base}\n{}",
                        format_snapshot_compact_for_llm(&snap, 80, 2000, false)
                    )
                } else {
                    base
                }
            } else {
                format!(
                    "Browser takeover requested for session '{}': {}",
                    outcome.session_id, outcome.reason
                )
            };
            if let Some(note) = post_takeover_notice {
                msg = format!("{msg}\n\n{note}");
            }
            let mut res = HermesToolResult::ok(
                "browser_request_takeover",
                msg,
                serde_json::to_value(&outcome).ok(),
            )
            .with_ui_action(ui_action);
            if !outcome.resumed {
                res = res.with_inline_buttons(vec![
                    HermesInlineButton {
                        label: "Take Over".into(),
                        callback_data: format!("browser_takeover:{sid}"),
                    },
                    HermesInlineButton {
                        label: "Resume AI".into(),
                        callback_data: format!("browser_resume:{sid}"),
                    },
                    HermesInlineButton {
                        label: "Cancel AI".into(),
                        callback_data: format!("browser_cancel:{sid}"),
                    },
                ]);
            }
            attach_resumed_context(res, &gate_info)
        }
        Err(e) => {
            sess.emit_step_failed(
                gate_info.step_index,
                "browser_request_takeover",
                start.elapsed().as_millis() as u64,
                e.to_string(),
            );
            HermesToolResult::err("browser_request_takeover", e.to_string())
        }
    }
}

async fn tool_browser_upload_file(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let mut filenames: Vec<String> = Vec::new();
    if let Some(arr) = args
        .get("files")
        .or_else(|| args.get("file_paths"))
        .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(s) = item.as_str() {
                filenames.push(s.to_string());
            }
        }
    }
    if let Some(single) = args.get("filename").and_then(Value::as_str) {
        filenames.push(single.to_string());
    }
    if let Some(single_path) = args
        .get("file_path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
    {
        filenames.push(single_path.to_string());
    }
    if filenames.is_empty() {
        return HermesToolResult::err(
            "browser_upload_file",
            "Missing required 'filename' or non-empty 'files' array",
        );
    }

    let is_isolated_subagent = ctx.browser_subagent_session_id.is_some();
    if is_isolated_subagent {
        for raw in &filenames {
            if let Err(err) = validate_single_segment_filename(raw) {
                return HermesToolResult::err(
                    "browser_upload_file",
                    format!(
                        "Rejected upload filename '{raw}': only single-segment sandbox filenames are allowed ({err:?})"
                    ),
                );
            }
        }
    }

    let use_drop = args.get("drop").and_then(Value::as_bool).unwrap_or(false);
    let use_file_chooser = args
        .get("use_file_chooser")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let chooser_timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(5_000)
        .clamp(100, 30_000);
    let locator = parse_semantic_locator(&args, false);
    if locator.is_empty() && !use_file_chooser {
        return HermesToolResult::err(
            "browser_upload_file",
            "Provide a ref_id, semantic locator, or selector identifying the <input type=\"file\"> or dropzone element (or set use_file_chooser=true)",
        );
    }

    let acquired = match resolve_and_lock_session("browser_upload_file", &args, ctx, None).await {
        Ok(a) => a,
        Err(err_res) => return err_res,
    };
    let sess = acquired.session();
    let sandbox = match ensure_session_sandbox_bound(sess, ctx, is_isolated_subagent) {
        Ok(sb) => sb,
        Err(msg) => return HermesToolResult::err("browser_upload_file", msg),
    };

    // Pre-upload authoritative origin check: if the page navigated cross-origin via click/JS
    // since files were staged, wipe `uploads/` immediately before resolving upload paths.
    if let Ok(cur_url) = sess.backend().current_url().await {
        if let Ok(cur_origin) = NormalizedOrigin::parse(&cur_url) {
            if let Ok(cleanup) = sandbox.on_origin_changed(cur_origin.as_str()) {
                if cleanup.removed_files > 0 {
                    if let Some(ref facts) = ctx.browser_host_facts {
                        facts.record_uploads_cleaned(cleanup.removed_files);
                    }
                }
                if cleanup.origin_changed && is_isolated_subagent {
                    return HermesToolResult::err(
                        "browser_upload_file",
                        format!(
                            "Uploads cleared automatically due to cross-origin transition to '{}'; re-stage explicitly if intended.",
                            cur_origin.as_str()
                        ),
                    );
                }
            }
        }
    }

    let mut clean_names = Vec::with_capacity(filenames.len());
    for raw in &filenames {
        let trimmed = raw.trim();
        if is_isolated_subagent {
            match validate_single_segment_filename(trimmed) {
                Ok(clean) => clean_names.push(clean),
                Err(err) => {
                    return HermesToolResult::err(
                        "browser_upload_file",
                        format!(
                            "Rejected upload filename '{raw}': only single-segment sandbox filenames are allowed ({err:?})"
                        ),
                    );
                }
            }
            continue;
        }
        // Main Bot: if already staged in sandbox uploads/, reuse directly; otherwise validate
        // against workspace SecurityEngine and stage safely into the isolated uploads/ directory.
        if let Ok(single) = validate_single_segment_filename(trimmed) {
            if sandbox.resolve_upload_file(&single).is_ok() {
                clean_names.push(single);
                continue;
            }
        }
        let candidate = Path::new(trimmed);
        let full_path = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            let direct = ctx.workspace_root.join(candidate);
            if direct.exists() {
                direct
            } else {
                let ws_dl = ctx.workspace_root.join("downloads").join(candidate);
                if ws_dl.exists() {
                    ws_dl
                } else if let Some(user_dl) = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|h| std::path::PathBuf::from(h).join("Downloads").join(candidate))
                    .filter(|p| p.exists())
                {
                    user_dl
                } else {
                    ws_dl
                }
            }
        };
        let canon = match fs::canonicalize(&full_path) {
            Ok(p) => p,
            Err(e) => {
                return HermesToolResult::err(
                    "browser_upload_file",
                    format!("Upload source file '{trimmed}' not found: {e}"),
                );
            }
        };
        if let Ok(sec) = ctx.security.read() {
            if let Err(err) = sec.validate_path(&canon) {
                return HermesToolResult::err(
                    "browser_upload_file",
                    format!("Upload source file '{trimmed}' blocked by workspace security policy: {err}"),
                );
            }
        }
        let staged = match sandbox.stage_upload_from_path(&canon, None) {
            Ok(p) => p,
            Err(e) => {
                return HermesToolResult::err(
                    "browser_upload_file",
                    format!("Failed staging workspace file '{trimmed}' for upload: {e}"),
                );
            }
        };
        let Some(staged_name) = staged.file_name().and_then(|n| n.to_str()) else {
            return HermesToolResult::err(
                "browser_upload_file",
                format!("Staged upload file '{trimmed}' has invalid UTF-8 filename"),
            );
        };
        clean_names.push(staged_name.to_string());
    }

    let verified_paths = match sandbox.resolve_upload_batch(&clean_names) {
        Ok(paths) => paths,
        Err(e) => {
            return HermesToolResult::err(
                "browser_upload_file",
                format!("Sandboxed upload verification failed: {e}"),
            );
        }
    };

    let opt_loc = (!locator.is_empty()).then(|| locator.clone());
    let gate_info = match sess
        .prepare_step("browser_upload_file", opt_loc.clone(), None)
        .await
    {
        Ok(g) => g,
        Err(e) => return HermesToolResult::err("browser_upload_file", e.to_string()),
    };

    match pre_action_block_payment_or_captcha("browser_upload_file", sess, ctx).await {
        Ok(Some(resumed_snapshot)) => {
            sess.emit_step_completed(gate_info.step_index, "browser_upload_file", 0, opt_loc, None);
            return attach_resumed_context(
                HermesToolResult::ok(
                    "browser_upload_file",
                    resumed_snapshot,
                    Some(
                        json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true }),
                    ),
                ),
                &gate_info,
            );
        }
        Ok(None) => {}
        Err(err) => {
            sess.emit_step_failed(gate_info.step_index, "browser_upload_file", 0, &err);
            return HermesToolResult::err("browser_upload_file", err);
        }
    }

    let backend = sess.backend();
    let start = Instant::now();
    let (upload_mode, upload_res) = if use_drop {
        (
            "drop_files",
            backend.drop_sandboxed_files(&locator, &verified_paths).await,
        )
    } else if use_file_chooser {
        // Arm `Page.setInterceptFileChooserDialog(enabled: true)` BEFORE clicking the trigger
        // button so the native OS file picker never pops up unintercepted!
        let _ = backend.intercept_unexpected_file_chooser(true).await;
        if !locator.is_empty() {
            if let Err(e) = backend.click_locator(&locator).await {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_upload_file",
                    start.elapsed().as_millis() as u64,
                    e.to_string(),
                );
                return HermesToolResult::err("browser_upload_file", e.to_string());
            }
        }
        let chooser_res = match backend.wait_for_file_chooser(chooser_timeout_ms).await {
            Ok(fc) => match fc.backend_node_id {
                Some(node_id) => backend.set_file_chooser_files(node_id, &verified_paths).await,
                None => Err(BotBrowserError::Cdp(
                    "Intercepted FileChooser did not expose a backend_node_id".to_string(),
                )),
            },
            Err(e) => Err(e),
        };
        ("file_chooser", chooser_res)
    } else {
        (
            "upload_files",
            backend
                .upload_sandboxed_files(&locator, &verified_paths)
                .await,
        )
    };
    let elapsed_ms = start.elapsed().as_millis() as u64;
    match upload_res {
        Ok(outcome) => {
            let page_url = backend.current_url().await.ok();
            sess.emit_step_completed(
                gate_info.step_index,
                "browser_upload_file",
                elapsed_ms,
                opt_loc,
                page_url.clone(),
            );
            let mut summary = format!(
                "Uploaded {} sandboxed file(s) via {upload_mode} [{}] ({elapsed_ms}ms)",
                clean_names.len(),
                clean_names.join(", ")
            );
            match post_action_host_enforce_and_record(
                "browser_upload_file",
                "upload_file",
                false,
                ProtectedPageGuardMode::EnforceAll,
                None,
                sess,
                ctx,
                page_url.as_deref(),
                None,
            )
            .await
            {
                Ok(PostActionHostOutcome::TakeoverResumed(resumed_snapshot)) => {
                    summary = format!("{summary}\n{resumed_snapshot}");
                }
                Ok(PostActionHostOutcome::AdvisoryNotice(note)) => {
                    summary = format!("{summary}\n\n{note}");
                }
                Ok(PostActionHostOutcome::Clean) => {}
                Err(err) => {
                    return HermesToolResult::err("browser_upload_file", err);
                }
            }
            let structured = json!({"ok": outcome.ok, "operation": upload_mode, "files": clean_names, "duration_ms": elapsed_ms, });
            attach_resumed_context(
                HermesToolResult::ok("browser_upload_file", summary, Some(structured)),
                &gate_info,
            )
        }
        Err(e) => {
            sess.emit_step_failed(
                gate_info.step_index,
                "browser_upload_file",
                elapsed_ms,
                e.to_string(),
            );
            HermesToolResult::err("browser_upload_file", e.to_string())
        }
    }
}

const MAX_BROWSER_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

#[cfg(test)]
fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn infer_extension_from_content_type(content_type: Option<&str>) -> Option<&'static str> {
    let mime = content_type?
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "text/plain" => Some("txt"),
        "text/markdown" | "text/x-markdown" => Some("md"),
        "text/html" | "application/xhtml+xml" => Some("html"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/json" | "application/ld+json" => Some("json"),
        "text/csv" => Some("csv"),
        "application/pdf" => Some("pdf"),
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/svg+xml" => Some("svg"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "application/zip" | "application/x-zip-compressed" => Some("zip"),
        "application/gzip" | "application/x-gzip" => Some("gz"),
        _ => None,
    }
}

fn derive_download_filename_from_url(raw_url: &str, content_type: Option<&str>) -> String {
    let from_path = reqwest::Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut segs| segs.rfind(|s| !s.trim().is_empty()))
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let decoded = if from_path.contains('%') {
        fabushi_harness::web_search::decode_html_entities(&percent_decode_lossy(&from_path))
    } else {
        from_path
    };
    let candidate = if decoded.trim().is_empty() {
        match infer_extension_from_content_type(content_type) {
            Some(ext) => format!("download.{ext}"),
            None => "download.bin".to_string(),
        }
    } else {
        let trimmed = decoded.trim();
        if !trimmed.contains('.') {
            if let Some(ext) = infer_extension_from_content_type(content_type) {
                format!("{trimmed}.{ext}")
            } else {
                trimmed.to_string()
            }
        } else {
            trimmed.to_string()
        }
    };
    let sanitized = sanitize_download_name(&candidate);
    validate_single_segment_filename(&sanitized).unwrap_or_else(|_| "download.bin".to_string())
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn split_filename_stem_ext(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    }
}

fn prepare_confined_workspace_downloads_dir(
    workspace_root: &Path,
) -> Result<(String, std::path::PathBuf), String> {
    fs::create_dir_all(workspace_root)
        .map_err(|e| format!("Failed to prepare workspace root: {e}"))?;
    let canon_ws = fs::canonicalize(workspace_root)
        .map_err(|e| format!("Failed to canonicalize workspace root: {e}"))?;
    let downloads_dir = canon_ws.join("downloads");
    if let Ok(meta) = fs::symlink_metadata(&downloads_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Workspace downloads/ path is not a regular directory".to_string());
        }
    } else {
        fs::create_dir_all(&downloads_dir)
            .map_err(|e| format!("Failed to create workspace downloads/ directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&downloads_dir, fs::Permissions::from_mode(0o700));
        }
    }
    let ws_str = canon_ws
        .to_str()
        .ok_or_else(|| "Workspace root contains non-UTF-8 path".to_string())?;
    let dl_dir_str = downloads_dir
        .to_str()
        .ok_or_else(|| "Workspace downloads/ path contains non-UTF-8 characters".to_string())?;
    let verified_dl_dir = verify_within_root(dl_dir_str, ws_str, false)
        .ok_or_else(|| "Workspace downloads/ directory escapes workspace root".to_string())?;
    let verified_dl_path = std::path::PathBuf::from(&verified_dl_dir);
    Ok((verified_dl_dir, verified_dl_path))
}

#[cfg(test)]
fn write_confined_workspace_download(
    workspace_root: &Path,
    sanitized_name: &str,
    bytes: &[u8],
) -> Result<(String, std::path::PathBuf, String, String), String> {
    use std::io::Write as _;

    let clean_name = validate_single_segment_filename(sanitized_name)
        .map_err(|e| format!("Invalid download filename '{sanitized_name}': {e:?}"))?;
    let (verified_dl_dir, verified_dl_path) =
        prepare_confined_workspace_downloads_dir(workspace_root)?;

    let (stem, ext) = split_filename_stem_ext(&clean_name);
    for attempt in 0u32..=999 {
        let candidate = if attempt == 0 {
            clean_name.clone()
        } else if let Some(ext) = ext {
            format!("{stem}_{attempt}.{ext}")
        } else {
            format!("{stem}_{attempt}")
        };
        let target = verified_dl_path.join(&candidate);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
                    let _ = fs::remove_file(&target);
                    return Err(format!("Failed writing downloaded file: {err}"));
                }
                drop(file);
                let target_str = target
                    .to_str()
                    .ok_or_else(|| "Downloaded file path is non-UTF-8".to_string())?;
                let verified_file = verify_within_root(target_str, &verified_dl_dir, true)
                    .ok_or_else(|| {
                        let _ = fs::remove_file(&target);
                        "Downloaded file escaped workspace downloads/ directory".to_string()
                    })?;
                let sha256 = sha256_hex_bytes(bytes);
                let rel = format!("downloads/{candidate}");
                return Ok((candidate, std::path::PathBuf::from(verified_file), rel, sha256));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("Failed allocating download file: {err}")),
        }
    }
    Err(format!(
        "Unable to allocate unique download filename for '{clean_name}' after 1000 attempts"
    ))
}

fn commit_streamed_workspace_download(
    workspace_root: &Path,
    sanitized_name: &str,
    temp_source_path: &Path,
) -> Result<(String, std::path::PathBuf, String), String> {
    let clean_name = validate_single_segment_filename(sanitized_name)
        .map_err(|e| format!("Invalid download filename '{sanitized_name}': {e:?}"))?;
    let (verified_dl_dir, verified_dl_path) =
        prepare_confined_workspace_downloads_dir(workspace_root)?;

    let (stem, ext) = split_filename_stem_ext(&clean_name);
    for attempt in 0u32..=999 {
        let candidate = if attempt == 0 {
            clean_name.clone()
        } else if let Some(ext) = ext {
            format!("{stem}_{attempt}.{ext}")
        } else {
            format!("{stem}_{attempt}")
        };
        let target = verified_dl_path.join(&candidate);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut dest_file) => {
                let mut reader = fs::File::open(temp_source_path)
                    .map_err(|e| format!("Failed opening streamed temp download: {e}"))?;
                if let Err(err) = std::io::copy(&mut reader, &mut dest_file)
                    .and_then(|_| dest_file.sync_all())
                {
                    let _ = fs::remove_file(&target);
                    return Err(format!("Failed committing downloaded file: {err}"));
                }
                drop(dest_file);
                let target_str = target
                    .to_str()
                    .ok_or_else(|| "Downloaded file path is non-UTF-8".to_string())?;
                let verified_file = verify_within_root(target_str, &verified_dl_dir, true)
                    .ok_or_else(|| {
                        let _ = fs::remove_file(&target);
                        "Downloaded file escaped workspace downloads/ directory".to_string()
                    })?;
                let rel = format!("downloads/{candidate}");
                return Ok((candidate, std::path::PathBuf::from(verified_file), rel));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("Failed allocating download file: {err}")),
        }
    }
    Err(format!(
        "Unable to allocate unique download filename for '{clean_name}' after 1000 attempts"
    ))
}

struct TempDownloadFileGuard {
    path: std::path::PathBuf,
}

impl TempDownloadFileGuard {
    fn create() -> Result<(Self, fs::File), String> {
        let dir = std::env::temp_dir();
        for _ in 0..16 {
            let name = format!("fabushi_dl_{}.part", uuid::Uuid::new_v4().simple());
            let path = dir.join(name);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((Self { path }, file)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(format!("Failed creating temporary download file: {err}")),
            }
        }
        Err("Unable to allocate temporary download file".to_string())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDownloadFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn parse_content_disposition_filename(header_val: &str) -> Option<String> {
    // Parse RFC 5987 `filename*=UTF-8''...` first, then `filename="..."` / `filename=...`.
    for part in header_val.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename*=") {
            let raw = &trimmed[trimmed.len() - rest.len()..];
            let unquoted = raw.trim().trim_matches('"');
            let value_part = unquoted
                .split_once("''")
                .map(|(_, v)| v)
                .unwrap_or(unquoted);
            let decoded = percent_decode_lossy(value_part).trim().to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    for part in header_val.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename=") {
            let raw = &trimmed[trimmed.len() - rest.len()..];
            let unquoted = raw.trim().trim_matches('"').trim_matches('\'').trim();
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn looks_like_auth_redirect_or_html_wall(
    raw_url: &str,
    final_url: &str,
    status: reqwest::StatusCode,
    content_type: Option<&str>,
    requested_filename: Option<&str>,
) -> bool {
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return true;
    }
    let final_lower = final_url.to_ascii_lowercase();
    let is_auth_url = final_lower.contains("accounts.google.com")
        || final_lower.contains("/servicelogin")
        || final_lower.contains("/login")
        || final_lower.contains("/signin")
        || final_lower.contains("/oauth");
    if is_auth_url && !raw_url.to_ascii_lowercase().contains("accounts.google.com") {
        return true;
    }
    let is_html = content_type.is_some_and(|ct| {
        let m = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        m == "text/html" || m == "application/xhtml+xml"
    });
    if is_html {
        let hint_source = requested_filename.unwrap_or(raw_url).to_ascii_lowercase();
        let expects_binary = [
            ".mp4", ".mov", ".webm", ".mkv", ".zip", ".tar", ".gz", ".pdf", ".png", ".jpg",
            ".jpeg", ".webp", ".mp3", ".wav", "/download", "download=",
        ]
        .iter()
        .any(|needle| hint_source.contains(needle));
        if expects_binary {
            return true;
        }
    }
    false
}

fn finalize_browser_download_record(
    rec: bot_browser::SandboxDownloadRecord,
    elapsed_ms: u64,
    mode_label: &str,
    ctx: &HermesToolContext,
    sess_opt: Option<&Arc<BrowserAutomationSession>>,
    gate_opt: Option<&StepGateInfo>,
) -> HermesToolResult {
    if is_dangerous_download(&rec.file_name, "") {
        return HermesToolResult::err(
            "browser_download",
            format!(
                "Blocked dangerous executable/installer browser download '{}'",
                rec.file_name
            ),
        );
    }
    if let Some(ref facts) = ctx.browser_host_facts {
        facts.record_download(rec.clone());
    }
    if let (Some(sess), Some(gate_info)) = (sess_opt, gate_opt) {
        sess.emit_step_completed(
            gate_info.step_index,
            "browser_download",
            elapsed_ms,
            None,
            rec.source_origin.clone(),
        );
    }
    let path_str = rec.sandbox_path.display().to_string();
    let summary = format!(
        "Browser download completed ({mode_label}): '{}' ({} bytes, sha256={}) saved at {} ({elapsed_ms}ms)",
        rec.file_name, rec.size_bytes, rec.sha256, path_str
    );
    let res = HermesToolResult::ok(
        "browser_download",
        summary,
        Some(json!({
            "downloaded": true,
            "browser_triggered": true,
            "mode": mode_label,
            "filename": rec.file_name,
            "path": path_str,
            "size_bytes": rec.size_bytes,
            "sha256": rec.sha256,
            "source_origin": rec.source_origin,
            "duration_ms": elapsed_ms,
        })),
    );
    if let Some(gate_info) = gate_opt {
        attach_resumed_context(res, gate_info)
    } else {
        res
    }
}

async fn run_browser_context_download_trigger(
    backend: &Arc<dyn BrowserSessionBackend>,
    url: &str,
    requested_filename: Option<&str>,
    timeout_ms: u64,
    mode_label: &str,
    ctx: &HermesToolContext,
    sess_opt: Option<&Arc<BrowserAutomationSession>>,
    gate_opt: Option<&StepGateInfo>,
) -> HermesToolResult {
    let start = Instant::now();
    if let Err(e) = backend.trigger_browser_download(url, requested_filename).await {
        let elapsed_ms = start.elapsed().as_millis() as u64;
        if let (Some(sess), Some(gate_info)) = (sess_opt, gate_opt) {
            sess.emit_step_failed(gate_info.step_index, "browser_download", elapsed_ms, e.to_string());
        }
        return HermesToolResult::err("browser_download", e.to_string());
    }
    match backend.wait_for_download(timeout_ms).await {
        Ok(rec) => finalize_browser_download_record(
            rec,
            start.elapsed().as_millis() as u64,
            mode_label,
            ctx,
            sess_opt,
            gate_opt,
        ),
        Err(e) => {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            if let (Some(sess), Some(gate_info)) = (sess_opt, gate_opt) {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "browser_download",
                    elapsed_ms,
                    e.to_string(),
                );
            }
            HermesToolResult::err("browser_download", e.to_string())
        }
    }
}

async fn tool_browser_download(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let wait_for_browser_download = args
        .get("wait_for_browser_download")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let click_locator = parse_step_locator(&args, false);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(60_000)
        .clamp(100, 180_000);
    let requested_filename = args
        .get("filename")
        .or_else(|| args.get("save_as"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(ref req_name) = requested_filename {
        let sanitized = sanitize_download_name(req_name);
        if is_dangerous_download(&sanitized, "") {
            return HermesToolResult::err(
                "browser_download",
                format!("Blocked dangerous executable/installer download filename '{req_name}'"),
            );
        }
    }

    // Mode A: Atomic click-and-download (locator supplied) OR wait for an active browser download.
    if wait_for_browser_download || !click_locator.is_empty() {
        let (backend, sess_opt, gate_opt) = if ctx.browser_sessions.is_some() {
            let acquired = match resolve_and_lock_session("browser_download", &args, ctx, None).await
            {
                Ok(a) => a,
                Err(err_res) => return err_res,
            };
            let sess = Arc::clone(acquired.session());
            let opt_loc = (!click_locator.is_empty()).then(|| click_locator.clone());
            let gate_info = match sess.prepare_step("browser_download", opt_loc, None).await {
                Ok(g) => g,
                Err(e) => return HermesToolResult::err("browser_download", e.to_string()),
            };
            let backend = sess.backend();
            (backend, Some((acquired, sess)), Some(gate_info))
        } else {
            let backend = match resolve_fallback_backend("browser_download", &args, ctx).await {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            (backend, None, None)
        };

        let start = Instant::now();
        if !click_locator.is_empty() {
            if let Some((_, ref sess)) = sess_opt {
                match pre_action_block_payment_or_captcha("browser_download", sess, ctx).await {
                    Ok(Some(resumed_snapshot)) => {
                        if let Some(ref gate_info) = gate_opt {
                            sess.emit_step_completed(
                                gate_info.step_index,
                                "browser_download",
                                0,
                                Some(click_locator),
                                None,
                            );
                            return attach_resumed_context(
                                HermesToolResult::ok(
                                    "browser_download",
                                    resumed_snapshot,
                                    Some(json!({ "ok": true, "takeover_resumed": true, "action_skipped_for_takeover": true })),
                                ),
                                gate_info,
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if let Some(ref gate_info) = gate_opt {
                            sess.emit_step_failed(gate_info.step_index, "browser_download", 0, &err);
                        }
                        return HermesToolResult::err("browser_download", err);
                    }
                }
            }
            let click_res = backend.click_locator(&click_locator).await;
            if let Err(ref err) = click_res {
                let approved = if let Some((_, ref sess)) = sess_opt {
                    match try_approve_backend_origin_error("browser_download", err, ctx, sess).await
                    {
                        Ok(v) => v,
                        Err(denied_msg) => {
                            if let Some(ref gate_info) = gate_opt {
                                sess.emit_step_failed(
                                    gate_info.step_index,
                                    "browser_download",
                                    start.elapsed().as_millis() as u64,
                                    &denied_msg,
                                );
                            }
                            return HermesToolResult::err("browser_download", denied_msg);
                        }
                    }
                } else {
                    false
                };
                if !approved {
                    let err_msg = err.to_string();
                    if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "browser_download",
                            start.elapsed().as_millis() as u64,
                            &err_msg,
                        );
                    }
                    return HermesToolResult::err("browser_download", err_msg);
                }
            }
        }

        let mode_label = if !click_locator.is_empty() {
            "click_and_download"
        } else {
            "wait_for_browser_download"
        };
        return match backend.wait_for_download(timeout_ms).await {
            Ok(rec) => finalize_browser_download_record(
                rec,
                start.elapsed().as_millis() as u64,
                mode_label,
                ctx,
                sess_opt.as_ref().map(|(_, s)| s),
                gate_opt.as_ref(),
            ),
            Err(e) => {
                if let (Some((_, sess)), Some(gate_info)) = (&sess_opt, &gate_opt) {
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "browser_download",
                        start.elapsed().as_millis() as u64,
                        e.to_string(),
                    );
                }
                HermesToolResult::err("browser_download", e.to_string())
            }
        };
    }

    let explicit_url = args
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut acquired_session: Option<AcquiredBrowserSession> = None;
    let mut source_tab_url: Option<String> = None;
    if ctx.browser_sessions.is_some() {
        if let Ok(a) = resolve_and_lock_session("browser_download", &args, ctx, None).await {
            source_tab_url = a
                .session()
                .backend()
                .current_url()
                .await
                .ok()
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
            acquired_session = Some(a);
        }
    }

    let raw_url = if let Some(u) = explicit_url {
        u
    } else if let Some(ref active) = source_tab_url {
        active.clone()
    } else {
        return HermesToolResult::err(
            "browser_download",
            "Missing required 'url' (or pass a download button 'ref_id'/locator or 'wait_for_browser_download: true')",
        );
    };

    // Mode B: `blob:` / `data:` URLs — strictly validated via `browser_policy::download_url_allowed`
    // and executed inside the live browser context (never via unauthenticated direct HTTP).
    let lower_scheme = raw_url.trim().to_ascii_lowercase();
    if lower_scheme.starts_with("blob:") || lower_scheme.starts_with("data:") {
        if !download_url_allowed(&raw_url) {
            return HermesToolResult::err(
                "browser_download",
                format!(
                    "Blocked unsafe blob:/data: download URL '{}'",
                    redact_url_for_trace(&raw_url)
                ),
            );
        }
        let (backend, sess_opt, gate_opt) = if let Some(ref acq) = acquired_session {
            let sess = Arc::clone(acq.session());
            let gate_info = match sess.prepare_step("browser_download", None, None).await {
                Ok(g) => g,
                Err(e) => return HermesToolResult::err("browser_download", e.to_string()),
            };
            let backend = sess.backend();
            (backend, Some(sess), Some(gate_info))
        } else {
            let backend = match resolve_fallback_backend("browser_download", &args, ctx).await {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            (backend, None, None)
        };
        return run_browser_context_download_trigger(
            &backend,
            &raw_url,
            requested_filename.as_deref(),
            timeout_ms,
            "browser_blob_download",
            ctx,
            sess_opt.as_ref(),
            gate_opt.as_ref(),
        )
        .await;
    }

    // Mode C: Direct `http(s):` streaming download (180s timeout, 256 MiB cap, pre-body per-hop
    // companion-origin + SSRF validation) with automatic authenticated browser fallback on
    // 401/403/auth-redirect/HTML-wall responses.
    let initial_origin = match validate_browser_navigation_url(&raw_url, ctx).await {
        Ok(o) => o,
        Err(err) => return HermesToolResult::err("browser_download", err),
    };

    if ctx.browser_sessions.is_some() && acquired_session.is_none() {
        match resolve_and_lock_session("browser_download", &args, ctx, Some(&initial_origin)).await
        {
            Ok(a) => {
                source_tab_url = a
                    .session()
                    .backend()
                    .current_url()
                    .await
                    .ok()
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
                acquired_session = Some(a);
            }
            Err(err_res) => return err_res,
        }
    }

    if let Some(ref acquired) = acquired_session {
        if let Err(err) = enforce_download_origin_policy_and_approval(
            "browser_download",
            &raw_url,
            source_tab_url.as_deref(),
            ctx,
            acquired.session(),
        )
        .await
        {
            return HermesToolResult::err("browser_download", err);
        }
    }

    let (temp_guard, mut temp_file) = match TempDownloadFileGuard::create() {
        Ok(v) => v,
        Err(err) => return HermesToolResult::err("browser_download", err),
    };

    let http_client = match fabushi_harness::SafeHttpClient::download_pooled() {
        Ok(c) => c,
        Err(e) => {
            return HermesToolResult::err(
                "browser_download",
                format!("Failed initializing download HTTP client: {e}"),
            );
        }
    };

    let sess_for_hops = acquired_session.as_ref().map(|a| Arc::clone(a.session()));
    let source_for_hops = source_tab_url.clone().or_else(|| Some(raw_url.clone()));
    let dl_res = match http_client
        .download_to_file_with_redirects(
            &raw_url,
            None,
            MAX_SAFE_HTTP_REDIRECTS,
            MAX_BROWSER_DOWNLOAD_BYTES,
            &mut temp_file,
            |hop_url, hop_idx| {
                let sess_opt = sess_for_hops.clone();
                let src_opt = source_for_hops.clone();
                async move {
                    if hop_idx > 0 {
                        let hop_str = hop_url.as_str();
                        validate_browser_navigation_url(hop_str, ctx)
                            .await
                            .map_err(fabushi_harness::HttpPolicyError::RequestFailed)?;
                        if let Some(ref sess) = sess_opt {
                            enforce_download_origin_policy_and_approval(
                                "browser_download",
                                hop_str,
                                src_opt.as_deref(),
                                ctx,
                                sess,
                            )
                            .await
                            .map_err(fabushi_harness::HttpPolicyError::RequestFailed)?;
                        }
                    }
                    Ok(())
                }
            },
        )
        .await
    {
        Ok(res) => res,
        Err(err) => {
            return HermesToolResult::err("browser_download", format!("HTTP download failed: {err}"));
        }
    };
    drop(temp_file);

    let final_url = dl_res.final_url.to_string();
    let content_type = dl_res
        .headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let disposition_filename = dl_res
        .headers
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_disposition_filename);

    // If unauthenticated direct HTTP hit 401/403, login redirect, or HTML auth wall while a
    // browser session is attached, seamlessly fall back to browser-context download using live
    // session cookies (never exposing cookies to the LLM).
    if looks_like_auth_redirect_or_html_wall(
        &raw_url,
        &final_url,
        dl_res.status,
        content_type.as_deref(),
        requested_filename.as_deref(),
    ) {
        if let Some(ref acq) = acquired_session {
            let sess = Arc::clone(acq.session());
            if let Ok(gate_info) = sess.prepare_step("browser_download", None, None).await {
                let backend = sess.backend();
                drop(temp_guard);
                return run_browser_context_download_trigger(
                    &backend,
                    &raw_url,
                    requested_filename.as_deref(),
                    timeout_ms,
                    "browser_authenticated_fallback",
                    ctx,
                    Some(&sess),
                    Some(&gate_info),
                )
                .await;
            }
        }
    }

    if !dl_res.status.is_success() {
        return HermesToolResult::err(
            "browser_download",
            format!("Download URL returned HTTP {}", dl_res.status),
        );
    }

    let final_origin = match validate_browser_navigation_url(&final_url, ctx).await {
        Ok(o) => o,
        Err(err) => return HermesToolResult::err("browser_download", err),
    };

    // Finalize sanitized filename (preferring explicit filename -> Content-Disposition -> URL/MIME)
    // and enforce executable/MIME safety BEFORE committing the temp file.
    let final_name = match requested_filename.or(disposition_filename) {
        Some(ref explicit) => {
            let sanitized = sanitize_download_name(explicit);
            validate_single_segment_filename(&sanitized)
                .unwrap_or_else(|_| derive_download_filename_from_url(&final_url, content_type.as_deref()))
        }
        None => derive_download_filename_from_url(&final_url, content_type.as_deref()),
    };
    let mime_str = content_type.as_deref().unwrap_or("");
    if is_dangerous_download(&final_name, mime_str) {
        return HermesToolResult::err(
            "browser_download",
            format!(
                "Blocked dangerous executable/installer download '{final_name}' (content-type: '{mime_str}')"
            ),
        );
    }

    // Commit from temp file into isolated SessionSandbox `downloads/` when bound, otherwise into
    // confined `<workspace_root>/downloads/` (zero full-file RAM buffering!).
    let sandbox_opt = ctx.browser_sandbox.clone().or_else(|| {
        acquired_session.as_ref().and_then(|acq| {
            resolve_orchestrator_for_session(ctx, acq.session())
                .and_then(|orch| orch.session_sandbox(acq.session().session_id()))
        })
    });

    if let Some(sandbox) = sandbox_opt {
        let rec = match sandbox.record_download(
            &final_name,
            temp_guard.path(),
            content_type.as_deref(),
            Some(final_origin.as_str()),
        ) {
            Ok(r) => r,
            Err(err) => {
                return HermesToolResult::err(
                    "browser_download",
                    format!("Sandboxed download failed: {err}"),
                );
            }
        };
        if let Some(ref facts) = ctx.browser_host_facts {
            facts.record_download(rec.clone());
        }
        let path_str = rec.sandbox_path.display().to_string();
        let summary = format!(
            "Downloaded '{}' ({} bytes, sha256={}) from {} to isolated sandbox path: {}",
            rec.file_name,
            rec.size_bytes,
            rec.sha256,
            redact_url_for_trace(&final_url),
            path_str
        );
        return HermesToolResult::ok(
            "browser_download",
            summary,
            Some(json!({
                "downloaded": true,
                "sandbox_isolated": true,
                "filename": rec.file_name,
                "path": path_str,
                "size_bytes": rec.size_bytes,
                "sha256": rec.sha256,
                "content_type": content_type,
                "url": redact_url_for_trace(&raw_url),
                "final_url": redact_url_for_trace(&final_url),
                "source_origin": final_origin.as_str(),
            })),
        );
    }

    let (saved_name, saved_path, rel_path) =
        match commit_streamed_workspace_download(&ctx.workspace_root, &final_name, temp_guard.path())
        {
            Ok(v) => v,
            Err(err) => return HermesToolResult::err("browser_download", err),
        };
    if let Some(ref facts) = ctx.browser_host_facts {
        facts.record_download(bot_browser::SandboxDownloadRecord {
            file_name: saved_name.clone(),
            sandbox_path: saved_path.clone(),
            size_bytes: dl_res.size_bytes,
            sha256: dl_res.sha256.clone(),
            source_origin: Some(final_origin.as_str().to_string()),
            downloaded_at_ms: chrono::Utc::now().timestamp_millis(),
        });
    }
    let path_str = saved_path.display().to_string();
    let summary = format!(
        "Downloaded '{}' ({} bytes, sha256={}) from {} to workspace path: {} (relative: {}). You can inspect it with `read_file` or pass `file_path=\"{}\"` directly to file-capable tools.",
        saved_name,
        dl_res.size_bytes,
        dl_res.sha256,
        redact_url_for_trace(&final_url),
        path_str,
        rel_path,
        path_str
    );
    HermesToolResult::ok(
        "browser_download",
        summary,
        Some(json!({
            "downloaded": true,
            "sandbox_isolated": false,
            "filename": saved_name,
            "path": path_str,
            "relative_path": rel_path,
            "size_bytes": dl_res.size_bytes,
            "sha256": dl_res.sha256,
            "content_type": content_type,
            "url": redact_url_for_trace(&raw_url),
            "final_url": redact_url_for_trace(&final_url),
            "source_origin": final_origin.as_str(),
        })),
    )
}

async fn tool_read_reference_file(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let raw_name = args
        .get("filename")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw) = raw_name else {
        return HermesToolResult::err(
            "read_reference_file",
            "Missing required 'filename' parameter (single-segment filename inside references/)",
        );
    };
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(64 * 1024)
        .clamp(1, 256 * 1024) as usize;

    // 1. Validate against isolated SecurityEngine TirPolicy (blocks uploads/ and external roots).
    if let Ok(sec) = ctx.security.read() {
        if let Err(err) = sec.validate_path(Path::new(raw)) {
            return HermesToolResult::err("read_reference_file", err);
        }
    }

    // 2. Enforce strict single-segment filename and OS-level O_NOFOLLOW containment inside references/.
    let clean_name = match validate_single_segment_filename(raw) {
        Ok(name) => name,
        Err(err) => {
            return HermesToolResult::err(
                "read_reference_file",
                format!("Rejected reference filename '{raw}': {err:?}"),
            );
        }
    };
    let Some(ref sandbox) = ctx.browser_sandbox else {
        return HermesToolResult::err(
            "read_reference_file",
            "No browser subagent references/ sandbox attached to this context",
        );
    };
    let verified_path = match sandbox.resolve_reference_file(&clean_name) {
        Ok(p) => p,
        Err(e) => {
            return HermesToolResult::err(
                "read_reference_file",
                format!("Reference file '{clean_name}' rejected by sandbox containment: {e}"),
            );
        }
    };
    if let Ok(sec) = ctx.security.read() {
        if let Err(err) = sec.validate_path(&verified_path) {
            return HermesToolResult::err("read_reference_file", err);
        }
    }

    match fs::read(&verified_path) {
        Ok(bytes) => {
            let truncated = bytes.len() > max_bytes;
            let slice = if truncated {
                &bytes[..max_bytes]
            } else {
                &bytes
            };
            let text = String::from_utf8_lossy(slice).into_owned();
            HermesToolResult::ok(
                "read_reference_file",
                text,
                Some(
                    json!({"filename": clean_name, "bytes_read": slice.len(), "total_bytes": bytes.len(), "truncated": truncated, }),
                ),
            )
        }
        Err(e) => HermesToolResult::err(
            "read_reference_file",
            format!("Failed reading reference file '{clean_name}': {e}"),
        ),
    }
}

async fn tool_browser_subagent(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let req: BrowserSubagentRequest = match serde_json::from_value(args) {
        Ok(r) => r,
        Err(e) => {
            return HermesToolResult::err(
                "browser_subagent",
                format!("Invalid browser_subagent arguments: {e}"),
            );
        }
    };
    if req.task.trim().is_empty() {
        return HermesToolResult::err("browser_subagent", "Missing required non-empty 'task'");
    }
    let Some(ref manager) = ctx.browser_subagent_manager else {
        return HermesToolResult::err(
            "browser_subagent",
            "BrowserSubagentManager is not attached to HermesToolContext",
        );
    };
    let Some(transport) = manager.transport() else {
        return HermesToolResult::err(
            "browser_subagent",
            "No BrowserSubagentTransport configured on BrowserSubagentManager",
        );
    };

    let requested_sub_sid = req.subagent_session_id.clone();
    let call_ctx = BrowserSubagentCallContext {
        parent_session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id,
        bot_id: ctx.bot_id.map(|id| id.to_string()),
        user_id: ctx.user_id.map(|id| id.to_string()),
        workspace_root: ctx.workspace_root.clone(),
        active_model: ctx.active_model.clone(),
        caller_depth: ctx.caller_depth,
        cancellation: Arc::clone(&ctx.cancellation),
        parent_event_tx: ctx.browser_parent_event_tx.clone(),
        parent_security: Some(Arc::clone(&ctx.security)),
    };

    match transport.run_task(req, call_ctx).await {
        Ok(resp) => {
            let facts_block = resp
                .host_facts
                .render_system_block(ctx.current_tool_call_id.as_deref());
            let summary_body = format!(
                "subagent_session_id: {}\nstatus: {:?}\niterations_used: {}\nsummary:\n{}",
                resp.subagent_session_id, resp.status, resp.iterations_used, resp.untrusted_summary
            );
            let structured = serde_json::to_value(&resp).ok();
            let mut res = if resp.status == BrowserSubagentStatus::Failed {
                let mut err_res = HermesToolResult::err("browser_subagent", summary_body);
                err_res.structured = structured;
                err_res
            } else {
                HermesToolResult::ok("browser_subagent", summary_body, structured)
            };
            res.artifacts = resp.artifacts;
            res.with_untrusted_output(true)
                .with_trusted_host_facts(facts_block)
        }
        Err(e) => {
            let mut err_res =
                HermesToolResult::err("browser_subagent", e).with_untrusted_output(true);
            if let Some(ref sid) = requested_sub_sid {
                if let Some(managed) = manager.get_session(sid) {
                    let facts_block = managed
                        .host_facts
                        .snapshot()
                        .render_system_block(ctx.current_tool_call_id.as_deref());
                    err_res = err_res.with_trusted_host_facts(facts_block);
                }
            }
            err_res
        }
    }
}

async fn tool_browser_subagent_close(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(sid) = args
        .get("subagent_session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err(
            "browser_subagent_close",
            "Missing required 'subagent_session_id'",
        );
    };
    let Some(ref manager) = ctx.browser_subagent_manager else {
        return HermesToolResult::err(
            "browser_subagent_close",
            "BrowserSubagentManager is not attached to HermesToolContext",
        );
    };
    let close_res = if let Some(transport) = manager.transport() {
        transport.close_session(sid).await
    } else {
        manager.close_session(sid, ctx.browser_sessions.as_deref())
    };
    match close_res {
        Ok(()) => HermesToolResult::ok(
            "browser_subagent_close",
            format!("Closed browser subagent session '{sid}' and cleaned up its sandbox."),
            Some(json!({ "ok": true, "subagent_session_id": sid })),
        ),
        Err(e) => HermesToolResult::err("browser_subagent_close", e),
    }
}

async fn tool_browser_health(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("inspect")
        .to_ascii_lowercase();

    let Some(ref registry) = ctx.browser_sessions else {
        return HermesToolResult::err(
            "browser_health",
            "No BrowserSessionRegistry attached to HermesToolContext",
        );
    };

    let target_sid = explicit_session_id(&args)
        .map(str::to_owned)
        .or_else(|| registry.active_session_id_for_chat(ctx.chat_id))
        .unwrap_or_else(|| ctx.session_id.clone());

    if !registry.can_chat_access_tab(&target_sid, ctx.chat_id) {
        return HermesToolResult::err(
            "browser_health",
            format!(
                "Browser tab '{target_sid}' is isolated from this bot. Drag the tab into this bot first to grant access."
            ),
        );
    }

    let Some(sess) = registry.get_session(&target_sid) else {
        return HermesToolResult::err(
            "browser_health",
            format!(
                "Browser session '{target_sid}' not found; navigate first or inspect active sessions."
            ),
        );
    };

    let action_msg = if action != "inspect" {
        match sess.recover(&action).await {
            Ok(msg) => Some(msg),
            Err(err) => {
                let report = sess.health_report().await;
                return HermesToolResult::err(
                    "browser_health",
                    format!(
                        "Recovery action '{action}' failed: {err} (current state={})",
                        report.state.as_str()
                    ),
                );
            }
        }
    } else {
        None
    };

    let mut report = sess.health_report().await;
    let bound_profile = registry.effective_tab_profile_id(&target_sid, ctx.bot_browser.as_ref());
    if report.profile_id.is_none() {
        report.profile_id = bound_profile.clone();
    }
    if report.isolated.is_none() {
        report.isolated = Some(
            report.profile_id.is_some() && report.backend != BrowserBackendKind::WkWebView,
        );
    }
    let payload = json!({
        "session_id": target_sid,
        "action": action,
        "action_result": action_msg,
        "backend": report.backend,
        "profile_id": report.profile_id,
        "isolated": report.isolated,
        "health": report,
    });
    let profile_tag = report
        .profile_id
        .as_deref()
        .map(|p| format!(" profile_id={p}"))
        .unwrap_or_default();
    let isolated_tag = report
        .isolated
        .map(|iso| format!(" isolated={iso}"))
        .unwrap_or_default();
    let mut output = if let Some(ref msg) = action_msg {
        format!(
            "[browser_health:{action}] {msg}\nstate={} healthy={} backend={:?}{profile_tag}{isolated_tag} url={} frames={}",
            report.state.as_str(),
            report.healthy,
            report.backend,
            report.url,
            report.frame_count
        )
    } else {
        format!(
            "[browser_health:inspect] state={} healthy={} backend={:?}{profile_tag}{isolated_tag} url={} loading={} frames={} summary={}",
            report.state.as_str(),
            report.healthy,
            report.backend,
            report.url,
            report.loading,
            report.frame_count,
            report.summary
        )
    };
    if let Some(ref rec) = report.suggested_recovery {
        output.push_str(&format!("\nsuggested_recovery={rec}"));
    }
    HermesToolResult::ok("browser_health", output, Some(payload))
}

async fn tool_distill_browser_script_app(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(name) = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("distill_browser_script_app", "Missing required 'name'");
    };
    let Some(ref registry) = ctx.browser_sessions else {
        return HermesToolResult::err(
            "distill_browser_script_app",
            "No BrowserSessionRegistry attached to HermesToolContext",
        );
    };

    let target_sid = explicit_session_id(&args).unwrap_or(ctx.session_id.as_str());
    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let category = args
        .get("category")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("automation")
        .to_string();
    let slug = args
        .get("slug")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let target_domains: Vec<String> = args
        .get("target_domains")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let meta = ScriptAppMetadata {
        name: name.to_string(),
        slug,
        description,
        category,
        target_domains,
        ..Default::default()
    };

    match registry.distill_script(target_sid, meta) {
        Ok(app) => {
            if args.get("save_as_skill").and_then(|v| v.as_bool()) == Some(true) {
                let Some(ref bridge) = ctx.state_bridge else {
                    return HermesToolResult::err(
                        "distill_browser_script_app",
                        format!(
                            "Distilled '{}' ({}) but cannot save skill: no HermesStateBridge attached to HermesToolContext.",
                            app.name, app.slug
                        ),
                    );
                };
                let app_val = serde_json::to_value(&app).unwrap_or(Value::Null);
                let save_res = bridge
                    .skill_op(&json!({"action": "save_distilled_browser_script", "app": app_val, }))
                    .await;
                let final_save_res = match save_res {
                    Ok(v) => Ok(v),
                    Err(err) if err.contains("Unknown skill action") => {
                        let req = super::skills::SkillsManager::build_distilled_browser_script_skill_request(&app);
                        bridge
                            .skill_op(&json!({"action": "create", "name": req.name, "description": req.description, "body": req.body, "toolsets": req.toolsets, "tags": req.tags, }))
                            .await
                    }
                    Err(err) => Err(err),
                };
                if let Err(err) = final_save_res {
                    return HermesToolResult::err(
                        "distill_browser_script_app",
                        format!(
                            "Distilled '{}' ({}) but failed to save skill: {err}",
                            app.name, app.slug
                        ),
                    );
                }
            }
            let payload = serde_json::to_value(&app).unwrap_or(Value::Null);
            let ui_action = HermesUiAction {
                action_type: "browser_script_distilled".to_string(),
                payload: json!({"app_id": app.app_id, "slug": app.slug, "name": app.name, "step_count": app.steps.len(), "app": payload, }),
            };
            ctx.emit_ui(&ui_action);
            HermesToolResult::ok(
                "distill_browser_script_app",
                format!(
                    "Distilled '{}' ({}) with {} deterministic step(s) and {} parameter(s).",
                    app.name,
                    app.slug,
                    app.steps.len(),
                    app.parameters.len(),
                ),
                Some(payload),
            )
            .with_ui_action(ui_action)
        }
        Err(e) => HermesToolResult::err("distill_browser_script_app", e.to_string()),
    }
}

async fn resolve_fallback_backend(
    tool_name: &str,
    args: &Value,
    ctx: &HermesToolContext,
) -> Result<Arc<dyn BrowserSessionBackend>, HermesToolResult> {
    let session_id = resolve_session_id(args, ctx);
    if let Some(orch) = ctx.bot_browser.as_ref() {
        return orch
            .ensure_session_backend(&session_id, None)
            .await
            .map(|b| b as Arc<dyn BrowserSessionBackend>)
            .map_err(|e| HermesToolResult::err(tool_name, e.to_string()));
    }
    let Some(endpoint) = resolve_browser_cdp_endpoint(args, ctx) else {
        return Err(HermesToolResult::err(
            tool_name,
            "Built-in browser engine is not attached and no CDP endpoint was provided.",
        ));
    };
    Ok(Arc::new(CdpBrowserBackend::connect_cdp(
        BrowserBackendKind::CefEngine,
        endpoint,
        std::time::Duration::from_secs(15),
    )))
}

fn resolve_orchestrator_for_session(
    ctx: &HermesToolContext,
    sess: &BrowserAutomationSession,
) -> Option<Arc<BotBrowserOrchestrator>> {
    ctx.bot_browser
        .clone()
        .or_else(|| sess.source().orchestrator().cloned())
        .or_else(|| {
            ctx.browser_sessions
                .as_ref()
                .and_then(|reg| reg.orchestrator())
        })
}

async fn tool_vault_list(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("vault_list", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("vault_list", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("vault_list", e.to_string()),
        };
        let start = Instant::now();
        let res =
            match sess.source() {
                SessionBackendSource::Orchestrator { orchestrator, .. } => {
                    orchestrator.tool_vault_list(sess.session_id()).await
                }
                SessionBackendSource::Registered(backend) => {
                    if let Some(orch) = resolve_orchestrator_for_session(ctx, sess) {
                        match backend.current_url().await {
                            Ok(url) => match NormalizedOrigin::parse(&url) {
                                Ok(origin) => orch.vault().list_for_origin(origin.as_str()).map(
                                    |credentials| VaultListResult {
                                        origin: origin.as_str().to_string(),
                                        credentials,
                                    },
                                ),
                                Err(e) => Err(e),
                            },
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(BotBrowserError::Cdp(
                        "Built-in CEF BotBrowserOrchestrator is not attached to HermesToolContext"
                            .to_string(),
                    ))
                    }
                }
            };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match res {
            Ok(list_res) => {
                sess.emit_step_completed(
                    gate_info.step_index,
                    "vault_list",
                    elapsed_ms,
                    None,
                    None,
                );
                attach_resumed_context(serialize_tool_json("vault_list", &list_res), &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "vault_list",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("vault_list", e.to_string())
            }
        };
    }

    let orch = match require_orchestrator("vault_list", ctx) {
        Ok(o) => o,
        Err(err_res) => return err_res,
    };
    let session_id = resolve_session_id(&args, ctx);
    match orch.tool_vault_list(&session_id).await {
        Ok(res) => serialize_tool_json("vault_list", &res),
        Err(e) => HermesToolResult::err("vault_list", e.to_string()),
    }
}

async fn tool_vault_request_card(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let selectors = match parse_login_selectors(&args) {
        Ok(s) => s,
        Err(msg) => return HermesToolResult::err("vault_request_card", msg),
    };
    let task_id = resolve_task_id(&args, ctx);
    let site_title = args
        .get("site_title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Site Login");
    let wait_for_finish = args
        .get("wait_for_finish")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("vault_request_card", &args, ctx, None).await
        {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("vault_request_card", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("vault_request_card", e.to_string()),
        };
        let start = Instant::now();
        match sess.source() {
            SessionBackendSource::Orchestrator { orchestrator, .. } => {
                let res = orchestrator
                    .tool_vault_request_card(
                        sess.session_id(),
                        &task_id,
                        ctx.chat_id,
                        site_title,
                        selectors,
                    )
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match res {
                    Ok(card_res) => {
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "vault_request_card",
                            elapsed_ms,
                            None,
                            None,
                        );
                        attach_resumed_context(
                            serialize_tool_json("vault_request_card", &card_res),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "vault_request_card",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("vault_request_card", e.to_string())
                    }
                };
            }
            SessionBackendSource::Registered(backend) => {
                let current_url = match backend.current_url().await {
                    Ok(u) => u,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "vault_request_card",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("vault_request_card", e.to_string());
                    }
                };
                let origin = match NormalizedOrigin::parse(&current_url) {
                    Ok(o) => o,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "vault_request_card",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("vault_request_card", e.to_string());
                    }
                };
                let sid = sess.session_id().to_string();
                let card_id = format!("card_{}", uuid::Uuid::new_v4().simple());
                let ui_action = HermesUiAction {
                    action_type: "vault_login_card".to_string(),
                    payload: json!({
                        "card_id": card_id,
                        "task_id": task_id,
                        "session_id": sid,
                        "chat_id": ctx.chat_id,
                        "origin": origin.as_str(),
                        "target_url": redact_url_for_trace(&current_url),
                        "site_title": site_title,
                        "is_high_sensitivity": origin.is_high_sensitivity(),
                        "suggested_reuse_policy": ReusePolicy::default_for_origin(&origin),
                        "selectors": {
                            "username_selector": selectors.username_selector,
                            "password_selector": selectors.password_selector,
                            "totp_selector": selectors.totp_selector,
                            "submit_selector": selectors.submit_selector,
                        },
                    }),
                };
                ctx.emit_ui(&ui_action);

                let takeover_res = sess
                    .request_takeover_and_wait(
                        &format!("Enter login credentials for '{site_title}' ({origin})"),
                        wait_for_finish,
                        true,
                    )
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match takeover_res {
                    Ok(outcome) => {
                        let latest_cred = resolve_orchestrator_for_session(ctx, sess)
                            .and_then(|orch| orch.vault().list_for_origin(origin.as_str()).ok())
                            .and_then(|mut list| list.drain(..).next());
                        let (status, credential_id, account_hint) = if let Some(meta) = latest_cred
                        {
                            (
                                if outcome.resumed {
                                    "saved".to_string()
                                } else {
                                    "awaiting_user_takeover".to_string()
                                },
                                Some(meta.credential_id),
                                Some(meta.account_hint),
                            )
                        } else {
                            (
                                if outcome.resumed {
                                    "resumed_from_takeover".to_string()
                                } else {
                                    "awaiting_user_takeover".to_string()
                                },
                                None,
                                None,
                            )
                        };
                        let card_res = VaultRequestCardResult {
                            status,
                            card_id,
                            credential_id,
                            account_hint,
                            origin: origin.as_str().to_string(),
                        };
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "vault_request_card",
                            elapsed_ms,
                            None,
                            outcome.current_url.or_else(|| Some(current_url)),
                        );
                        let mut res = serialize_tool_json("vault_request_card", &card_res)
                            .with_ui_action(ui_action);
                        if !outcome.resumed {
                            res = res.with_inline_buttons(vec![
                                HermesInlineButton {
                                    label: "Take Over".into(),
                                    callback_data: format!("browser_takeover:{sid}"),
                                },
                                HermesInlineButton {
                                    label: "Resume AI".into(),
                                    callback_data: format!("browser_resume:{sid}"),
                                },
                                HermesInlineButton {
                                    label: "Cancel AI".into(),
                                    callback_data: format!("browser_cancel:{sid}"),
                                },
                            ]);
                        }
                        attach_resumed_context(res, &gate_info)
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "vault_request_card",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("vault_request_card", e.to_string())
                    }
                };
            }
        }
    }

    let orch = match require_orchestrator("vault_request_card", ctx) {
        Ok(o) => o,
        Err(err_res) => return err_res,
    };
    let session_id = resolve_session_id(&args, ctx);

    match orch
        .tool_vault_request_card(&session_id, &task_id, ctx.chat_id, site_title, selectors)
        .await
    {
        Ok(res) => serialize_tool_json("vault_request_card", &res),
        Err(e) => HermesToolResult::err("vault_request_card", e.to_string()),
    }
}

async fn tool_vault_fill(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(credential_id) = args
        .get("credential_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("vault_fill", "Missing required 'credential_id'");
    };
    let selectors = match parse_login_selectors(&args) {
        Ok(s) => s,
        Err(msg) => return HermesToolResult::err("vault_fill", msg),
    };
    let task_id = resolve_task_id(&args, ctx);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("vault_fill", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("vault_fill", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("vault_fill", e.to_string()),
        };
        let start = Instant::now();
        let fill_outcome: Result<(VaultFillResult, Option<String>), BotBrowserError> = match sess
            .source()
        {
            SessionBackendSource::Orchestrator { orchestrator, .. } => {
                match orchestrator
                    .tool_vault_fill(
                        sess.session_id(),
                        &task_id,
                        ctx.chat_id,
                        credential_id,
                        selectors.clone(),
                    )
                    .await
                {
                    Ok(res) => {
                        let page_url = sess.backend().current_url().await.ok();
                        Ok((res, page_url))
                    }
                    Err(e) => Err(e),
                }
            }
            SessionBackendSource::Registered(backend) => {
                let Some(orch) = resolve_orchestrator_for_session(ctx, sess) else {
                    let elapsed_ms = start.elapsed().as_millis() as u64;
                    let err_msg =
                        "Built-in CEF BotBrowserOrchestrator is not attached to HermesToolContext";
                    sess.emit_step_failed(gate_info.step_index, "vault_fill", elapsed_ms, err_msg);
                    return HermesToolResult::err("vault_fill", err_msg);
                };

                async {
                        let meta = orch.vault().get_meta(credential_id)?;
                        let current_url = backend.current_url().await?;
                        let page_origin = NormalizedOrigin::parse(&current_url)?;
                        if page_origin.as_str() != meta.origin {
                            return Err(BotBrowserError::OriginMismatch {
                                expected: meta.origin,
                                actual: page_origin.as_str().to_string(),
                            });
                        }

                        if meta.reuse_policy == ReusePolicy::ConfirmEveryTime {
                            let confirm_ui = HermesUiAction {
                                action_type: "vault_reuse_confirm_card".to_string(),
                                payload: json!({"session_id": sess.session_id(), "credential_id": meta.credential_id, "origin": meta.origin, "account_hint": meta.account_hint, }),
                            };
                            ctx.emit_ui(&confirm_ui);
                            sess.request_takeover_and_wait(
                                &format!(
                                    "Confirm credential reuse for '{}' on {}",
                                    meta.account_hint, meta.origin
                                ),
                                true,
                                false,
                            )
                            .await?;
                        }

                        let secret = orch.vault().decrypt_for_origin(
                            credential_id,
                            page_origin.as_str(),
                            None,
                        )?;
                        let totp_code = match secret.totp_secret.as_deref() {
                            Some(raw) => Some(bot_browser::generate_totp_now(raw)?),
                            None => None,
                        };

                        backend
                            .fill_locator(
                                &SemanticLocator::by_css(&selectors.username_selector),
                                secret.username.as_str(),
                                true,
                            )
                            .await?;
                        backend
                            .fill_locator(
                                &SemanticLocator::by_css(&selectors.password_selector),
                                secret.password.as_str(),
                                true,
                            )
                            .await?;

                        let mut used_totp = false;
                        if let (Some(totp_sel), Some(code)) =
                            (selectors.totp_selector.as_deref(), totp_code.as_ref())
                        {
                            backend
                                .fill_locator(&SemanticLocator::by_css(totp_sel), code.as_str(), true)
                                .await?;
                            used_totp = true;
                        }
                        drop(totp_code);
                        drop(secret);

                        if let Some(submit_sel) = selectors.submit_selector.as_deref() {
                            backend
                                .click_locator(&SemanticLocator::by_css(submit_sel))
                                .await?;
                        }

                        Ok((
                            VaultFillResult {
                                status: "filled_and_submitted".to_string(),
                                origin: page_origin.as_str().to_string(),
                                credential_id: credential_id.to_string(),
                                used_totp,
                                card_id: None,
                            },
                            Some(current_url),
                        ))
                    }
                    .await
            }
        };

        let elapsed_ms = start.elapsed().as_millis() as u64;
        return match fill_outcome {
            Ok((res, page_url)) => {
                let totp_sel = res
                    .used_totp
                    .then(|| selectors.totp_selector.as_deref())
                    .flatten();
                sess.record_vault_fill(
                    page_url.clone(),
                    credential_id,
                    &selectors.username_selector,
                    &selectors.password_selector,
                    totp_sel,
                    selectors.submit_selector.as_deref(),
                    elapsed_ms,
                );
                sess.emit_step_completed(
                    gate_info.step_index,
                    "vault_fill",
                    elapsed_ms,
                    None,
                    page_url,
                );
                attach_resumed_context(serialize_tool_json("vault_fill", &res), &gate_info)
            }
            Err(e) => {
                sess.emit_step_failed(
                    gate_info.step_index,
                    "vault_fill",
                    elapsed_ms,
                    e.to_string(),
                );
                HermesToolResult::err("vault_fill", e.to_string())
            }
        };
    }

    let orch = match require_orchestrator("vault_fill", ctx) {
        Ok(o) => o,
        Err(err_res) => return err_res,
    };
    let session_id = resolve_session_id(&args, ctx);

    let start = Instant::now();
    match orch
        .tool_vault_fill(
            &session_id,
            &task_id,
            ctx.chat_id,
            credential_id,
            selectors.clone(),
        )
        .await
    {
        Ok(res) => {
            if let Some(ref reg) = ctx.browser_sessions {
                if let Some(sess) = reg.get_session(&session_id) {
                    let page_url = sess.backend().current_url().await.ok();
                    let totp_sel = res
                        .used_totp
                        .then(|| selectors.totp_selector.as_deref())
                        .flatten();
                    sess.record_vault_fill(
                        page_url,
                        credential_id,
                        &selectors.username_selector,
                        &selectors.password_selector,
                        totp_sel,
                        selectors.submit_selector.as_deref(),
                        start.elapsed().as_millis() as u64,
                    );
                }
            }
            serialize_tool_json("vault_fill", &res)
        }
        Err(e) => HermesToolResult::err("vault_fill", e.to_string()),
    }
}

async fn tool_human_assist_qr(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(qr_selector) = args
        .get("qr_selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("human_assist_qr", "Missing required 'qr_selector'");
    };
    let success_url_contains = args
        .get("success_url_contains")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let auth_cookie_names: Vec<String> = args
        .get("auth_cookie_names")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let task_id = resolve_task_id(&args, ctx);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("human_assist_qr", &args, ctx, None).await {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("human_assist_qr", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("human_assist_qr", e.to_string()),
        };
        let start = Instant::now();
        match sess.source() {
            SessionBackendSource::Orchestrator { orchestrator, .. } => {
                emit_session_live_frame(
                    sess,
                    None,
                    "等待中 · 须采取行动",
                    true,
                    Some("请扫码完成登录".to_string()),
                    None,
                )
                .await;
                struct OrchQrPauseGuard<'a> {
                    sess: &'a BrowserAutomationSession,
                    armed: bool,
                }
                impl Drop for OrchQrPauseGuard<'_> {
                    fn drop(&mut self) {
                        if self.armed {
                            self.sess.control_gate().complete_ai();
                            self.sess.emit_mode_if_changed();
                        }
                    }
                }
                let mut pause_guard = OrchQrPauseGuard { sess, armed: true };
                let _waiter_guard = sess.register_takeover_waiter();
                sess.control_gate().request_takeover("请扫码完成登录");
                sess.emit_mode_if_changed();
                let res = tokio::select! {
                    orch_res = orchestrator.tool_human_assist_qr(
                        sess.session_id(),
                        &task_id,
                        ctx.chat_id,
                        qr_selector,
                        success_url_contains,
                        auth_cookie_names,
                    ) => {
                        pause_guard.armed = false;
                        if orch_res
                            .as_ref()
                            .is_ok_and(|qr| qr.status == "qr_login_succeeded")
                        {
                            sess.user_resume_ai();
                        } else {
                            sess.control_gate().complete_ai();
                            sess.emit_mode_if_changed();
                        }
                        orch_res
                    }
                    gate_res = sess.control_gate().wait_if_paused_or_cancelled_with_cancel(
                        gate_info.step_index,
                        Some(&ctx.cancellation),
                        Some(super::cancel_signal_notify()),
                        Some(std::time::Duration::from_secs(300)),
                    ) => {
                        pause_guard.armed = false;
                        sess.emit_mode_if_changed();
                        let active_qr_card_id = orchestrator
                            .list_cards_for_chat(ctx.chat_id)
                            .into_iter()
                            .rev()
                            .find_map(|c| match c {
                                bot_browser::AssistCardPayload::QrLogin {
                                    card_id,
                                    session_id,
                                    status,
                                    ..
                                } if session_id == sess.session_id()
                                    && status == bot_browser::AssistCardStatus::AwaitingUser =>
                                {
                                    Some(card_id)
                                }
                                _ => None,
                            });
                        match gate_res {
                            Ok(()) => {
                                let current_url = tokio::time::timeout(
                                    std::time::Duration::from_secs(4),
                                    sess.backend().current_url(),
                                )
                                .await
                                .ok()
                                .and_then(|r| r.ok())
                                .map(|u| redact_url_for_trace(&u));
                                if let Some(ref cid) = active_qr_card_id {
                                    orchestrator.update_external_card_status(
                                        cid,
                                        ctx.chat_id,
                                        bot_browser::AssistCardStatus::Completed,
                                        None,
                                        current_url.clone(),
                                    );
                                }
                                Ok(bot_browser::orchestrator::QrAssistResult {
                                    status: "qr_login_succeeded".to_string(),
                                    card_id: active_qr_card_id.unwrap_or_default(),
                                    redirected_url: current_url,
                                    matched_cookie: None,
                                    poll_attempts: 0,
                                })
                            }
                            Err(e) => {
                                if let Some(ref cid) = active_qr_card_id {
                                    let _ = orchestrator.cancel_card(cid).await;
                                }
                                Err(e)
                            }
                        }
                    }
                };
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match res {
                    Ok(qr_res) => {
                        let page_url = sess.backend().current_url().await.ok();
                        sess.record_human_checkpoint(
                            page_url.clone(),
                            format!("Human QR login checkpoint ({qr_selector})"),
                        );
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "human_assist_qr",
                            elapsed_ms,
                            None,
                            page_url.clone(),
                        );
                        emit_session_live_frame(
                            sess,
                            page_url.as_deref(),
                            if qr_res.status == "qr_login_succeeded" {
                                "已完成 · 扫码登录成功"
                            } else {
                                "二维码轮询已结束"
                            },
                            false,
                            None,
                            None,
                        )
                        .await;
                        attach_resumed_context(
                            serialize_tool_json("human_assist_qr", &qr_res),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_qr",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("human_assist_qr", e.to_string())
                    }
                };
            }
            SessionBackendSource::Registered(backend) => {
                let initial_url = match backend.current_url().await {
                    Ok(u) => u,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_qr",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("human_assist_qr", e.to_string());
                    }
                };
                let origin = match NormalizedOrigin::parse(&initial_url) {
                    Ok(o) => o,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_qr",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("human_assist_qr", e.to_string());
                    }
                };
                let captured_png = if let Some(bridge) = backend.cdp_bridge() {
                    match bridge.capture_element_png(qr_selector).await {
                        Ok((bytes, _)) if !bytes.is_empty() => bytes,
                        _ => backend.capture_screenshot().await.unwrap_or_default(),
                    }
                } else {
                    backend.capture_screenshot().await.unwrap_or_default()
                };
                let png_b64 = (!captured_png.is_empty()).then(|| base64_encode(&captured_png));
                let card_id = format!("card_{}", uuid::Uuid::new_v4().simple());
                let sid = sess.session_id().to_string();
                let ui_action = HermesUiAction {
                    action_type: "human_assist_qr_card".to_string(),
                    payload: json!({
                        "card_id": card_id,
                        "task_id": task_id,
                        "session_id": sid,
                        "chat_id": ctx.chat_id,
                        "origin": origin.as_str(),
                        "target_url": redact_url_for_trace(&initial_url),
                        "qr_selector": qr_selector,
                        "success_url_contains": success_url_contains,
                        "auth_cookie_names": auth_cookie_names,
                        "png_base64": png_b64,
                    }),
                };
                ctx.emit_ui(&ui_action);

                let external_orch = resolve_orchestrator_for_session(ctx, sess);
                let (refresh_interval, max_wait) = external_orch
                    .as_ref()
                    .map(|o| (o.config().qr_refresh_interval, o.config().qr_max_wait))
                    .unwrap_or((
                        std::time::Duration::from_millis(200),
                        std::time::Duration::from_secs(180),
                    ));
                if let Some(ref orch) = external_orch {
                    orch.upsert_external_card(bot_browser::AssistCardPayload::QrLogin {
                        card_id: card_id.clone(),
                        task_id: task_id.clone(),
                        session_id: sid.clone(),
                        chat_id: ctx.chat_id,
                        origin: origin.as_str().to_string(),
                        target_url: initial_url.clone(),
                        png_bytes: captured_png.clone(),
                        countdown_secs: max_wait.as_secs().max(1) as u32,
                        refresh_interval_secs: refresh_interval.as_secs().max(1) as u32,
                        poll_attempt: 0,
                        status: bot_browser::AssistCardStatus::AwaitingUser,
                        status_note: None,
                        redirected_url: None,
                        created_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                }
                emit_session_live_frame(
                    sess,
                    Some(&initial_url),
                    "等待中 · 须采取行动",
                    true,
                    Some("请扫码完成登录".to_string()),
                    (!captured_png.is_empty()).then_some(captured_png),
                )
                .await;

                if let Err(e) = sess
                    .request_takeover_and_wait(
                        &format!("Human QR login checkpoint ({qr_selector})"),
                        false,
                        true,
                    )
                    .await
                {
                    if let Some(ref orch) = external_orch {
                        orch.update_external_card_status(
                            &card_id,
                            ctx.chat_id,
                            bot_browser::AssistCardStatus::Cancelled,
                            Some(e.to_string()),
                            None,
                        );
                    }
                    sess.emit_step_failed(
                        gate_info.step_index,
                        "human_assist_qr",
                        start.elapsed().as_millis() as u64,
                        e.to_string(),
                    );
                    return HermesToolResult::err("human_assist_qr", e.to_string());
                }

                let wait_res = sess
                    .wait_for_qr_assist_or_resume(
                        gate_info.step_index,
                        card_id.clone(),
                        &initial_url,
                        success_url_contains,
                        &auth_cookie_names,
                        refresh_interval,
                        max_wait,
                    )
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match wait_res {
                    Ok(qr_res) => {
                        if let Some(ref orch) = external_orch {
                            if qr_res.status == "qr_login_succeeded" {
                                orch.update_external_card_status(
                                    &card_id,
                                    ctx.chat_id,
                                    bot_browser::AssistCardStatus::Completed,
                                    None,
                                    qr_res.redirected_url.clone(),
                                );
                            } else {
                                orch.update_external_card_status(
                                    &card_id,
                                    ctx.chat_id,
                                    bot_browser::AssistCardStatus::Expired,
                                    Some("二维码已过期，请点击「打开预览」刷新二维码或重新发起扫码登录".to_string()),
                                    None,
                                );
                            }
                        }
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "human_assist_qr",
                            elapsed_ms,
                            None,
                            qr_res.redirected_url.clone().or(Some(initial_url)),
                        );
                        attach_resumed_context(
                            serialize_tool_json("human_assist_qr", &qr_res)
                                .with_ui_action(ui_action),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        if let Some(ref orch) = external_orch {
                            orch.update_external_card_status(
                                &card_id,
                                ctx.chat_id,
                                bot_browser::AssistCardStatus::Cancelled,
                                Some(e.to_string()),
                                None,
                            );
                        }
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_qr",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("human_assist_qr", e.to_string())
                    }
                };
            }
        }
    }

    let orch = match require_orchestrator("human_assist_qr", ctx) {
        Ok(o) => o,
        Err(err_res) => return err_res,
    };
    let session_id = resolve_session_id(&args, ctx);

    match orch
        .tool_human_assist_qr(
            &session_id,
            &task_id,
            ctx.chat_id,
            qr_selector,
            success_url_contains,
            auth_cookie_names,
        )
        .await
    {
        Ok(res) => {
            if let Some(ref reg) = ctx.browser_sessions {
                if let Some(sess) = reg.get_session(&session_id) {
                    let page_url = sess.backend().current_url().await.ok();
                    sess.record_human_checkpoint(
                        page_url,
                        format!("Human QR login checkpoint ({qr_selector})"),
                    );
                }
            }
            serialize_tool_json("human_assist_qr", &res)
        }
        Err(e) => HermesToolResult::err("human_assist_qr", e.to_string()),
    }
}

async fn tool_human_assist_click(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(target_selector) = args
        .get("target_selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("human_assist_click", "Missing required 'target_selector'");
    };
    let instruction = args
        .get("instruction")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Please click the requested verification points");
    let max_clicks = args
        .get("max_clicks")
        .and_then(|v| v.as_u64())
        .unwrap_or(3)
        .clamp(1, 16) as u8;
    let task_id = resolve_task_id(&args, ctx);

    if ctx.browser_sessions.is_some() {
        let acquired = match resolve_and_lock_session("human_assist_click", &args, ctx, None).await
        {
            Ok(a) => a,
            Err(err_res) => return err_res,
        };
        let sess = acquired.session();
        let gate_info = match sess.prepare_step("human_assist_click", None, None).await {
            Ok(g) => g,
            Err(e) => return HermesToolResult::err("human_assist_click", e.to_string()),
        };
        let start = Instant::now();
        match sess.source() {
            SessionBackendSource::Orchestrator { orchestrator, .. } => {
                let res = orchestrator
                    .tool_human_assist_click(
                        sess.session_id(),
                        &task_id,
                        ctx.chat_id,
                        target_selector,
                        instruction,
                        max_clicks,
                    )
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match res {
                    Ok(click_res) => {
                        let page_url = sess.backend().current_url().await.ok();
                        sess.record_human_checkpoint(
                            page_url.clone(),
                            format!("Human click assist checkpoint: {instruction}"),
                        );
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "human_assist_click",
                            elapsed_ms,
                            None,
                            page_url,
                        );
                        attach_resumed_context(
                            serialize_tool_json("human_assist_click", &click_res),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_click",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("human_assist_click", e.to_string())
                    }
                };
            }
            SessionBackendSource::Registered(backend) => {
                let current_url = match backend.current_url().await {
                    Ok(u) => u,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_click",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("human_assist_click", e.to_string());
                    }
                };
                let origin = match NormalizedOrigin::parse(&current_url) {
                    Ok(o) => o,
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_click",
                            start.elapsed().as_millis() as u64,
                            e.to_string(),
                        );
                        return HermesToolResult::err("human_assist_click", e.to_string());
                    }
                };
                let png_b64 = backend
                    .capture_screenshot()
                    .await
                    .ok()
                    .map(|bytes| base64_encode(&bytes));
                let card_id = format!("card_{}", uuid::Uuid::new_v4().simple());
                let sid = sess.session_id().to_string();
                let ui_action = HermesUiAction {
                    action_type: "human_assist_click_card".to_string(),
                    payload: json!({
                        "card_id": card_id,
                        "task_id": task_id,
                        "session_id": sid,
                        "chat_id": ctx.chat_id,
                        "origin": origin.as_str(),
                        "target_url": redact_url_for_trace(&current_url),
                        "target_selector": target_selector,
                        "instruction": instruction,
                        "max_clicks": max_clicks,
                        "png_base64": png_b64,
                    }),
                };
                ctx.emit_ui(&ui_action);

                let takeover_res = sess
                    .request_takeover_and_wait(
                        &format!("Human click assist: {instruction} ({target_selector})"),
                        true,
                        true,
                    )
                    .await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                return match takeover_res {
                    Ok(outcome) => {
                        let click_res = ClickAssistResult {
                            status: "completed_via_takeover".to_string(),
                            card_id,
                            count: 0,
                            dispatched_points: Vec::new(),
                        };
                        sess.emit_step_completed(
                            gate_info.step_index,
                            "human_assist_click",
                            elapsed_ms,
                            None,
                            outcome.current_url.or(Some(current_url)),
                        );
                        attach_resumed_context(
                            serialize_tool_json("human_assist_click", &click_res)
                                .with_ui_action(ui_action),
                            &gate_info,
                        )
                    }
                    Err(e) => {
                        sess.emit_step_failed(
                            gate_info.step_index,
                            "human_assist_click",
                            elapsed_ms,
                            e.to_string(),
                        );
                        HermesToolResult::err("human_assist_click", e.to_string())
                    }
                };
            }
        }
    }

    let orch = match require_orchestrator("human_assist_click", ctx) {
        Ok(o) => o,
        Err(err_res) => return err_res,
    };
    let session_id = resolve_session_id(&args, ctx);

    match orch
        .tool_human_assist_click(
            &session_id,
            &task_id,
            ctx.chat_id,
            target_selector,
            instruction,
            max_clicks,
        )
        .await
    {
        Ok(res) => {
            if let Some(ref reg) = ctx.browser_sessions {
                if let Some(sess) = reg.get_session(&session_id) {
                    let page_url = sess.backend().current_url().await.ok();
                    sess.record_human_checkpoint(
                        page_url,
                        format!("Human click assist checkpoint: {instruction}"),
                    );
                }
            }
            serialize_tool_json("human_assist_click", &res)
        }
        Err(e) => HermesToolResult::err("human_assist_click", e.to_string()),
    }
}

// ----------------------------------------------------------------------------
// Audio TTS / STT, Vision, ImageGen, VideoGen
// ----------------------------------------------------------------------------

/// Synthesizes deterministic PCM/RIFF WAVE speech cadence audio in pure Rust.
pub fn synthesize_speech_wav(
    text: &str,
    sample_rate: u32,
) -> Result<(Vec<u8>, u64, Vec<u8>), String> {
    let sr = sample_rate.clamp(8000, 48000);
    let chars: Vec<char> = text.chars().collect();
    let syllable_ms = 75usize;
    let samples_per_syl = (sr as usize * syllable_ms) / 1000;
    let min_syls = 4usize;
    let syl_count = chars.len().clamp(min_syls, 240);
    let mut pcm = Vec::with_capacity(syl_count * samples_per_syl);

    for idx in 0..syl_count {
        let ch = chars.get(idx).copied().unwrap_or(' ');
        let is_pause =
            ch.is_whitespace() || matches!(ch, ',' | '.' | '!' | '?' | ';' | '，' | '。');
        let code = ch as u32;
        let base_freq = 160.0 + ((code % 19) as f64) * 14.0;
        let formant2 = base_freq * 2.25;
        for s in 0..samples_per_syl {
            if is_pause {
                pcm.push(0);
                continue;
            }
            let t = s as f64 / sr as f64;
            let phase = s as f64 / samples_per_syl as f64;
            // Smooth Hann-like syllable amplitude envelope
            let env = (std::f64::consts::PI * phase).sin().powf(0.8);
            let wave = 0.65 * (2.0 * std::f64::consts::PI * base_freq * t).sin()
                + 0.35 * (2.0 * std::f64::consts::PI * formant2 * t).sin();
            let amp = (wave * env * 12000.0).clamp(-32767.0, 32767.0) as i16;
            pcm.push(amp);
        }
    }

    let wav_bytes = encode_wav_i16(&pcm, sr, 1).map_err(|e| e.to_string())?;
    let duration_ms = ((pcm.len() as u64) * 1000) / (sr as u64);
    let (_, packed_waveform) = waveform_from_pcm_i16(&pcm);
    Ok((wav_bytes, duration_ms, packed_waveform))
}

fn media_provider_unavailable(
    tool_name: &str,
    provider: &str,
    code: &str,
    reason: impl Into<String>,
    extra: Option<Value>,
) -> HermesToolResult {
    let msg = reason.into();
    let mut payload = json!({
        "status": "unavailable",
        "code": code,
        "provider": provider,
        "reason": msg,
    });
    if let (Some(dst), Some(Value::Object(src))) = (payload.as_object_mut(), extra) {
        for (k, v) in src {
            dst.entry(k).or_insert(v);
        }
    }
    let mut res = HermesToolResult::err(tool_name, msg);
    res.structured = Some(payload);
    res
}

async fn execute_openai_tts_request(
    http_client: &reqwest::Client,
    endpoint_url: &str,
    api_key: &str,
    voice: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let resp = http_client
        .post(endpoint_url)
        .bearer_auth(api_key)
        .json(&json!({"model": "gpt-4o-mini-tts", "voice": voice, "input": text, "response_format": "wav"}))
        .send()
        .await
        .map_err(|e| format!("TTS request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "TTS provider returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("Failed reading TTS audio body: {e}"))
}

async fn execute_openai_stt_request(
    http_client: &reqwest::Client,
    endpoint_url: &str,
    api_key: &str,
    model: &str,
    language: &str,
    audio_bytes: Vec<u8>,
    file_name: &str,
    mime_type: &str,
) -> Result<String, String> {
    let file_part = reqwest::multipart::Part::bytes(audio_bytes)
        .file_name(file_name.to_string())
        .mime_str(mime_type)
        .map_err(|e| format!("Invalid audio MIME: {e}"))?;
    let effective_model = if model.trim().is_empty() {
        "whisper-1"
    } else {
        model.trim()
    };
    let mut form = reqwest::multipart::Form::new()
        .text("model", effective_model.to_string())
        .part("file", file_part);
    let clean_lang = language.trim();
    if !clean_lang.is_empty() && !clean_lang.eq_ignore_ascii_case("auto") {
        form = form.text("language", clean_lang.to_string());
    }
    let mut req = http_client
        .post(endpoint_url)
        .timeout(std::time::Duration::from_secs(30));
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key);
    }
    let resp = req
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("STT request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "STT provider returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid STT JSON response: {e}"))?;
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Err("STT provider returned an empty transcript".into());
    }
    Ok(text)
}

async fn execute_vision_chat_request(
    http_client: &reqwest::Client,
    endpoint_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    image_url: &str,
    detail: &str,
) -> Result<String, String> {
    let resp = http_client
        .post(endpoint_url)
        .bearer_auth(api_key)
        .json(&json!({
            "model": model,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    { "type": "image_url", "image_url": { "url": image_url, "detail": detail } }
                ]
            }],
            "max_tokens": 1024
        }))
        .send()
        .await
        .map_err(|e| format!("Vision model request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Vision provider returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid vision provider JSON response: {e}"))?;
    let content = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|v| {
            v.as_str().map(ToString::to_string).or_else(|| {
                v.as_array().map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            })
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Vision provider returned empty analysis content".to_string())?;
    Ok(content)
}

async fn execute_openai_image_gen_request(
    http_client: &reqwest::Client,
    endpoint_url: &str,
    api_key: &str,
    prompt: &str,
    size: &str,
) -> Result<String, String> {
    let resp = http_client
        .post(endpoint_url)
        .bearer_auth(api_key)
        .json(&json!({"model": "gpt-image-1", "prompt": prompt, "size": size, "response_format": "b64_json"}))
        .send()
        .await
        .map_err(|e| format!("Image generation request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Image generation provider returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid image generation JSON response: {e}"))?;
    let b64 = body
        .get("data")
        .and_then(|d| d.get(0))
        .and_then(|i| i.get("b64_json"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Image generation provider response missing data[0].b64_json".to_string())?;
    Ok(b64.to_string())
}

async fn tool_text_to_speech(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(text) = args
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("text_to_speech", "Missing required 'text' parameter");
    };
    let provider = args
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    let voice = args
        .get("voice")
        .and_then(|v| v.as_str())
        .unwrap_or("alloy");
    let sample_rate = args
        .get("sample_rate")
        .and_then(|v| v.as_u64())
        .unwrap_or(16_000) as u32;

    if provider == "local" {
        return media_provider_unavailable(
            "text_to_speech",
            "local",
            "PROVIDER_UNSUPPORTED",
            "Synthetic local sine-wave TTS fallback is disabled. Configure OPENAI_API_KEY, ELEVENLABS_API_KEY, or FABUSHI_TTS_ENDPOINT_URL to use a real TTS provider.",
            None,
        );
    }

    let custom_endpoint = fabushi_harness::brand::BrandEnvResolver::resolve("TTS_ENDPOINT_URL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let openai_key = fabushi_harness::brand::BrandEnvResolver::resolve("TTS_API_KEY")
        .map(|v| v.value)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let elevenlabs_key = std::env::var("ELEVENLABS_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (bytes, used_provider, mime, ext) = if let Some(ref endpoint) = custom_endpoint {
        let Some(ref api_key) = openai_key else {
            return media_provider_unavailable(
                "text_to_speech",
                "custom_tts",
                "PROVIDER_NOT_CONFIGURED",
                "FABUSHI_TTS_ENDPOINT_URL is set, but no FABUSHI_TTS_API_KEY or OPENAI_API_KEY is configured.",
                None,
            );
        };
        if let Err(err) = resolve_and_validate_public_http_url(endpoint).await {
            return media_provider_unavailable(
                "text_to_speech",
                "custom_tts",
                "BLOCKED_ENDPOINT",
                format!("Blocked unsafe TTS endpoint URL: {err}"),
                None,
            );
        }
        match execute_openai_tts_request(&ctx.http_client, endpoint, api_key, voice, text).await {
            Ok(bytes) => (
                bytes,
                "custom_tts".to_string(),
                "audio/wav".to_string(),
                "wav",
            ),
            Err(err) => {
                return media_provider_unavailable(
                    "text_to_speech",
                    "custom_tts",
                    "PROVIDER_REQUEST_FAILED",
                    err,
                    None,
                );
            }
        }
    } else if matches!(provider.as_str(), "openai" | "auto") && openai_key.is_some() {
        let api_key = openai_key.as_deref().unwrap_or_default();
        match execute_openai_tts_request(
            &ctx.http_client,
            "https://api.openai.com/v1/audio/speech",
            api_key,
            voice,
            text,
        )
        .await
        {
            Ok(bytes) => (bytes, "openai".to_string(), "audio/wav".to_string(), "wav"),
            Err(err) => {
                return media_provider_unavailable(
                    "text_to_speech",
                    "openai",
                    "PROVIDER_REQUEST_FAILED",
                    err,
                    None,
                );
            }
        }
    } else if matches!(provider.as_str(), "elevenlabs" | "auto") && elevenlabs_key.is_some() {
        let api_key = elevenlabs_key.as_deref().unwrap_or_default();
        let url = format!("https://api.elevenlabs.io/v1/text-to-speech/{voice}");
        let resp = match ctx
            .http_client
            .post(&url)
            .header("xi-api-key", api_key)
            .json(&json!({ "text": text }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return media_provider_unavailable(
                    "text_to_speech",
                    "elevenlabs",
                    "PROVIDER_REQUEST_FAILED",
                    format!("ElevenLabs TTS request failed: {e}"),
                    None,
                );
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return media_provider_unavailable(
                "text_to_speech",
                "elevenlabs",
                "PROVIDER_REQUEST_FAILED",
                format!(
                    "ElevenLabs TTS returned HTTP {}: {}",
                    status.as_u16(),
                    body.chars().take(240).collect::<String>()
                ),
                None,
            );
        }
        match resp.bytes().await {
            Ok(bytes) => (
                bytes.to_vec(),
                "elevenlabs".to_string(),
                "audio/mpeg".to_string(),
                "mp3",
            ),
            Err(e) => {
                return media_provider_unavailable(
                    "text_to_speech",
                    "elevenlabs",
                    "PROVIDER_REQUEST_FAILED",
                    format!("Failed reading ElevenLabs audio body: {e}"),
                    None,
                );
            }
        }
    } else {
        return media_provider_unavailable(
            "text_to_speech",
            &provider,
            "PROVIDER_NOT_CONFIGURED",
            format!(
                "Text-to-speech provider '{provider}' is unavailable: configure OPENAI_API_KEY, ELEVENLABS_API_KEY, or FABUSHI_TTS_ENDPOINT_URL."
            ),
            None,
        );
    };

    let mut saved_path = None;
    if let Some(raw_path) = args.get("output_path").and_then(|v| v.as_str()) {
        let resolved = match ctx.security.read() {
            Ok(sec) => match sec.validate_path(Path::new(raw_path)) {
                Ok(p) => p,
                Err(e) => return HermesToolResult::err("text_to_speech", e),
            },
            Err(_) => {
                return HermesToolResult::err("text_to_speech", "SecurityEngine lock poisoned");
            }
        };
        if let Some(parent) = resolved.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&resolved, &bytes) {
            return HermesToolResult::err(
                "text_to_speech",
                format!("Failed writing TTS audio: {e}"),
            );
        }
        saved_path = Some(resolved.display().to_string());
    }

    let is_riff_wave = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE";
    let b64 = base64_encode(&bytes);

    HermesToolResult::ok(
        "text_to_speech",
        format!(
            "Synthesized {} bytes ({}) via {}",
            bytes.len(),
            if is_riff_wave {
                "RIFF/WAVE"
            } else {
                mime.as_str()
            },
            used_provider,
        ),
        Some(json!({
            "provider": used_provider,
            "voice": voice,
            "mime_type": mime,
            "byte_len": bytes.len(),
            "sample_rate": sample_rate,
            "is_riff_wave": is_riff_wave,
            "output_path": saved_path,
        })),
    )
    .with_artifact(HermesToolArtifact {
        kind: "audio".into(),
        name: format!("tts_output.{ext}"),
        mime_type: mime,
        path: saved_path,
        data_base64: Some(b64),
        metadata: json!({ "sample_rate": sample_rate }),
    })
}

/// Structured result of real speech-to-text transcription across supported backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttTranscriptionResult {
    pub text: String,
    pub provider: String,
}

/// Structured fail-closed error returned when no real STT backend can transcribe audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttTranscriptionError {
    pub provider: String,
    pub code: String,
    pub message: String,
}

fn sanitize_multimodal_stt_output(raw: &str) -> Option<String> {
    let mut trimmed = raw.trim();
    if trimmed.starts_with("```") {
        trimmed = trimmed
            .trim_start_matches("```")
            .trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '\n' || c == '\r')
            .trim_end_matches("```")
            .trim();
    }
    let trimmed = trimmed
        .trim_matches('"')
        .trim_matches('“')
        .trim_matches('”')
        .trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("[SILENCE]")
        || trimmed.eq_ignore_ascii_case("[NO_SPEECH]")
        || trimmed.eq_ignore_ascii_case("[EMPTY]")
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn pick_provider_api_key(p: &super::providers::ProviderConfig, now_ms: i64) -> Option<String> {
    p.credentials
        .entries
        .iter()
        .find(|e| e.is_available(now_ms))
        .or_else(|| {
            p.credentials
                .entries
                .iter()
                .find(|e| e.enabled && !e.api_key.trim().is_empty())
        })
        .map(|e| e.api_key.trim().to_string())
        .filter(|k| !k.is_empty())
}

fn infer_audio_ext_for_stt(file_name: &str, mime_type: &str) -> &'static str {
    if let Some(ext) = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
    {
        match ext.as_str() {
            "wav" => return "wav",
            "ogg" | "oga" | "opus" => return "ogg",
            "mp3" => return "mp3",
            "m4a" | "mp4" => return "m4a",
            "flac" => return "flac",
            "webm" => return "webm",
            _ => {}
        }
    }
    match mime_type.trim().to_ascii_lowercase().as_str() {
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/webm" => "webm",
        _ => "wav",
    }
}

fn find_executable_in_path(name: &str) -> Option<std::path::PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() || trimmed.contains(std::path::MAIN_SEPARATOR) {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(trimmed);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{trimmed}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

async fn try_local_whisper_cli_stt(
    audio_bytes: &[u8],
    file_name: &str,
    mime_type: &str,
    language: &str,
) -> Option<SttTranscriptionResult> {
    const MAX_LOCAL_WHISPER_BYTES: usize = 25 * 1024 * 1024;
    if audio_bytes.is_empty() || audio_bytes.len() > MAX_LOCAL_WHISPER_BYTES {
        return None;
    }

    let explicit_bin = fabushi_harness::brand::BrandEnvResolver::resolve("WHISPER_BIN")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let explicit_model = fabushi_harness::brand::BrandEnvResolver::resolve("WHISPER_MODEL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());

    let (bin_path, flavor) = if let Some(ref b) = explicit_bin {
        let path = find_executable_in_path(b)?;
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let flav = if fname.contains("mlx_whisper") {
            "mlx_whisper"
        } else if fname.contains("whisper-cli") || fname.contains("whisper-cpp") || fname == "main"
        {
            "whisper_cpp"
        } else {
            "openai_whisper_cli"
        };
        (path, flav)
    } else if let Some(path) = find_executable_in_path("whisper-cli")
        .or_else(|| find_executable_in_path("whisper-cpp"))
        .filter(|_| explicit_model.as_deref().is_some_and(|m| Path::new(m).is_file()))
    {
        (path, "whisper_cpp")
    } else if let Some(path) = find_executable_in_path("mlx_whisper") {
        (path, "mlx_whisper")
    } else if let Some(path) = find_executable_in_path("whisper") {
        (path, "openai_whisper_cli")
    } else {
        return None;
    };

    let tmp_dir = std::env::temp_dir().join(format!("fabushi_stt_{}", uuid::Uuid::new_v4().simple()));
    if fs::create_dir_all(&tmp_dir).is_err() {
        return None;
    }
    let ext = infer_audio_ext_for_stt(file_name, mime_type);
    let input_path = tmp_dir.join(format!("input.{ext}"));
    if fs::write(&input_path, audio_bytes).is_err() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return None;
    }

    let clean_lang = language.trim();
    let has_lang = !clean_lang.is_empty() && !clean_lang.eq_ignore_ascii_case("auto");

    let mut cmd = tokio::process::Command::new(&bin_path);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    match flavor {
        "whisper_cpp" => {
            let Some(ref model_path) = explicit_model else {
                let _ = fs::remove_dir_all(&tmp_dir);
                return None;
            };
            cmd.arg("-m")
                .arg(model_path)
                .arg("-f")
                .arg(&input_path)
                .arg("-nt")
                .arg("-np");
            if has_lang {
                cmd.arg("-l").arg(clean_lang);
            } else {
                cmd.arg("-l").arg("auto");
            }
        }
        "mlx_whisper" => {
            cmd.arg(&input_path)
                .arg("--output-format")
                .arg("txt")
                .arg("--output-dir")
                .arg(&tmp_dir);
            if let Some(ref model_path) = explicit_model {
                cmd.arg("--model").arg(model_path);
            }
            if has_lang {
                cmd.arg("--language").arg(clean_lang);
            }
        }
        _ => {
            cmd.arg(&input_path)
                .arg("--output_format")
                .arg("txt")
                .arg("--output_dir")
                .arg(&tmp_dir)
                .arg("--verbose")
                .arg("False");
            if let Some(ref model_name) = explicit_model {
                cmd.arg("--model").arg(model_name);
            }
            if has_lang {
                cmd.arg("--language").arg(clean_lang);
            }
        }
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            return None;
        }
    };
    #[cfg(unix)]
    let child_pid = child.id();

    let output_res = tokio::time::timeout(
        std::time::Duration::from_secs(25),
        child.wait_with_output(),
    )
    .await;

    let transcript = match output_res {
        Ok(Ok(out)) if out.status.success() => {
            let txt_file = tmp_dir.join("input.txt");
            let from_file = fs::read_to_string(&txt_file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            from_file.or_else(|| {
                let stdout_str = String::from_utf8_lossy(&out.stdout);
                let cleaned = stdout_str.trim().to_string();
                (!cleaned.is_empty()).then_some(cleaned)
            })
        }
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = child_pid {
                let _ = tokio::process::Command::new("kill")
                    .arg("-KILL")
                    .arg(format!("-{pid}"))
                    .status()
                    .await;
            }
            None
        }
        _ => None,
    };

    let _ = fs::remove_dir_all(&tmp_dir);
    transcript.map(|text| SttTranscriptionResult {
        text,
        provider: format!("local_cli:{flavor}"),
    })
}

async fn try_multimodal_router_stt(
    router: &super::providers::ProviderRouter,
    audio_bytes: &[u8],
    file_name: &str,
    mime_type: &str,
    language: &str,
    requested_provider: &str,
) -> Result<Option<SttTranscriptionResult>, String> {
    const MAX_MULTIMODAL_AUDIO_BYTES: usize = 16 * 1024 * 1024;
    if audio_bytes.is_empty() || audio_bytes.len() > MAX_MULTIMODAL_AUDIO_BYTES {
        return Ok(None);
    }
    let (active_id, _, _) = router.active_info();
    let mut providers = router.list_providers();
    // Prioritize active provider first, then Gemini/Vertex native audio providers, then audio-capable OpenAI chat providers.
    providers.sort_by_key(|p| {
        let is_active = if p.id == active_id { 0 } else { 1 };
        let mode_rank = match p.api_mode {
            super::providers::ApiMode::GeminiGenerateContent => 0,
            super::providers::ApiMode::GoogleVertex => 1,
            super::providers::ApiMode::ChatCompletions => 2,
            _ => 9,
        };
        (is_active, mode_rank)
    });

    let b64 = base64_encode(audio_bytes);
    let lang_hint = if !language.trim().is_empty() && !language.eq_ignore_ascii_case("auto") {
        format!(" Expected spoken language hint: {}.", language.trim())
    } else {
        String::new()
    };
    let stt_prompt = format!(
        "Transcribe the attached voice message audio verbatim in its original spoken language \
         (preserve Chinese, English, mixed speech, and proper nouns accurately).{lang_hint} \
         Output ONLY the exact transcribed text with no commentary, no markdown, no timestamps, \
         and no surrounding quotation marks. If there is no intelligible speech, output exactly: [SILENCE]"
    );

    let mut last_err: Option<String> = None;
    for cfg in providers {
        if !cfg.enabled || cfg.api_mode == super::providers::ApiMode::LocalHermes {
            continue;
        }
        if !router.provider_availability(&cfg.id).usable {
            continue;
        }
        let allow_gemini = matches!(
            requested_provider,
            "auto" | "gemini" | "vertex" | "multimodal"
        );
        let allow_openai_audio = matches!(
            requested_provider,
            "auto" | "openai" | "multimodal"
        );

        let chosen_model: Option<String> = match cfg.api_mode {
            super::providers::ApiMode::GeminiGenerateContent
            | super::providers::ApiMode::GoogleVertex
                if allow_gemini =>
            {
                let pick_fast_gemini = |m: &str| {
                    let lo = m.to_ascii_lowercase();
                    lo.contains("gemini") && lo.contains("flash")
                };
                if !cfg.default_model.trim().is_empty()
                    && cfg.default_model.to_ascii_lowercase().contains("gemini")
                {
                    Some(cfg.default_model.clone())
                } else if let Some(m) = cfg
                    .fallback_models
                    .iter()
                    .find(|m| pick_fast_gemini(m))
                    .or_else(|| {
                        cfg.fallback_models
                            .iter()
                            .find(|m| m.to_ascii_lowercase().contains("gemini"))
                    })
                {
                    Some(m.clone())
                } else if !cfg.default_model.trim().is_empty() {
                    Some(cfg.default_model.clone())
                } else {
                    Some("gemini-2.5-flash".to_string())
                }
            }
            super::providers::ApiMode::ChatCompletions if allow_openai_audio => {
                let is_audio_chat_model = |m: &str| {
                    let lo = m.to_ascii_lowercase();
                    lo.contains("-audio") || lo.contains("gpt-audio")
                };
                if is_audio_chat_model(&cfg.default_model) {
                    Some(cfg.default_model.clone())
                } else {
                    cfg.fallback_models
                        .iter()
                        .find(|m| is_audio_chat_model(m))
                        .cloned()
                }
            }
            _ => None,
        };

        let Some(model) = chosen_model else {
            continue;
        };

        let mut user_msg = super::providers::ProviderChatMessage::user(stt_prompt.clone());
        user_msg.audio.push(super::providers::ProviderAudioAttachment {
            mime_type: mime_type.to_string(),
            data_base64: b64.clone(),
            filename: Some(file_name.to_string()),
        });
        let mut req = super::providers::ProviderRequest::new(model, vec![user_msg]);
        req.temperature = Some(0.0);
        req.max_tokens = Some(1024);
        req.stream = false;

        match tokio::time::timeout(
            std::time::Duration::from_secs(25),
            router.complete_on_provider(&cfg.id, req, None),
        )
        .await
        {
            Ok(Ok(resp)) => {
                if let Some(clean) = sanitize_multimodal_stt_output(&resp.content) {
                    return Ok(Some(SttTranscriptionResult {
                        text: clean,
                        provider: format!("multimodal_stt:{}", cfg.id),
                    }));
                }
                last_err = Some(format!(
                    "Multimodal STT provider '{}' returned empty/silent transcript",
                    cfg.id
                ));
            }
            Ok(Err(e)) => {
                last_err = Some(format!("Multimodal STT provider '{}' failed: {e}", cfg.id));
            }
            Err(_) => {
                last_err = Some(format!("Multimodal STT provider '{}' timed out", cfg.id));
            }
        }
    }
    if let Some(err) = last_err {
        Err(err)
    } else {
        Ok(None)
    }
}

/// Transcribes raw audio bytes using all available real STT backends in priority order:
/// 1. Explicit `FABUSHI_STT_ENDPOINT_URL`
/// 2. Explicit `FABUSHI_STT_API_KEY` / `OPENAI_API_KEY` (OpenAI Whisper)
/// 3. Explicit `GROQ_API_KEY` (Groq Whisper)
/// 4. Configured `ProviderRouter` Whisper-compatible endpoints (OpenAI / Groq / active ChatCompletions)
/// 5. Configured `ProviderRouter` native multimodal audio models (Gemini / Google Vertex / Antigravity OAuth & API keys, or OpenAI audio chat models)
/// 6. Real local Whisper CLI binary (`FABUSHI_WHISPER_BIN` / `whisper-cli` / `mlx_whisper` / `whisper`) if installed
///
/// Strictly fail-closed: never fabricates or returns placeholder text.
pub async fn transcribe_audio_bytes_with_router(
    http_client: &reqwest::Client,
    provider_router: Option<&super::providers::ProviderRouter>,
    audio_bytes: &[u8],
    file_name: &str,
    mime_type: &str,
    language: &str,
    requested_provider: &str,
) -> Result<SttTranscriptionResult, SttTranscriptionError> {
    if audio_bytes.is_empty() {
        return Err(SttTranscriptionError {
            provider: "stt".into(),
            code: "INVALID_AUDIO".into(),
            message: "Audio payload is empty".into(),
        });
    }
    let provider = requested_provider.trim().to_ascii_lowercase();
    let provider = if provider.is_empty() {
        "auto".to_string()
    } else {
        provider
    };
    if !matches!(
        provider.as_str(),
        "auto" | "openai" | "whisper" | "groq" | "gemini" | "vertex" | "multimodal" | "local"
    ) {
        return Err(SttTranscriptionError {
            provider: provider.clone(),
            code: "PROVIDER_UNSUPPORTED".into(),
            message: format!("Unsupported speech-to-text provider '{provider}'."),
        });
    }

    if provider == "local" {
        if let Some(res) = try_local_whisper_cli_stt(audio_bytes, file_name, mime_type, language).await {
            return Ok(res);
        }
        return Err(SttTranscriptionError {
            provider: "local".into(),
            code: "PROVIDER_UNSUPPORTED".into(),
            message: "Local placeholder STT fallback is disabled and no local Whisper CLI binary was found. Configure OPENAI_API_KEY, GROQ_API_KEY, FABUSHI_STT_ENDPOINT_URL, a Gemini/Vertex provider, or install whisper/mlx_whisper.".into(),
        });
    }

    let env_model = fabushi_harness::brand::BrandEnvResolver::resolve("STT_MODEL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let custom_endpoint = fabushi_harness::brand::BrandEnvResolver::resolve("STT_ENDPOINT_URL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_stt_key = fabushi_harness::brand::BrandEnvResolver::resolve("STT_API_KEY")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_openai_key = std::env::var("OPENAI_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_groq_key = std::env::var("GROQ_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut last_attempt_err: Option<SttTranscriptionError> = None;

    // 1. Explicit custom STT endpoint
    if let Some(ref ep) = custom_endpoint {
        if matches!(provider.as_str(), "auto" | "openai" | "whisper") {
            if let Err(err) = resolve_and_validate_public_http_url(ep).await {
                return Err(SttTranscriptionError {
                    provider: "custom_stt".into(),
                    code: "BLOCKED_ENDPOINT".into(),
                    message: format!("Blocked unsafe STT endpoint URL: {err}"),
                });
            }
            let key = env_stt_key
                .as_deref()
                .or(env_openai_key.as_deref())
                .unwrap_or("");
            let model = env_model.as_deref().unwrap_or("whisper-1");
            match execute_openai_stt_request(
                http_client,
                ep,
                key,
                model,
                language,
                audio_bytes.to_vec(),
                file_name,
                mime_type,
            )
            .await
            {
                Ok(text) => {
                    return Ok(SttTranscriptionResult {
                        text,
                        provider: "custom_stt".into(),
                    });
                }
                Err(err) => {
                    last_attempt_err = Some(SttTranscriptionError {
                        provider: "custom_stt".into(),
                        code: "PROVIDER_REQUEST_FAILED".into(),
                        message: err,
                    });
                }
            }
        }
    }

    // 2. Explicit OPENAI_API_KEY / FABUSHI_STT_API_KEY (without custom endpoint)
    if custom_endpoint.is_none() && matches!(provider.as_str(), "auto" | "openai" | "whisper") {
        if let Some(key) = env_stt_key.as_deref().or(env_openai_key.as_deref()) {
            let model = env_model.as_deref().unwrap_or("whisper-1");
            match execute_openai_stt_request(
                http_client,
                "https://api.openai.com/v1/audio/transcriptions",
                key,
                model,
                language,
                audio_bytes.to_vec(),
                file_name,
                mime_type,
            )
            .await
            {
                Ok(text) => {
                    return Ok(SttTranscriptionResult {
                        text,
                        provider: "openai_whisper".into(),
                    });
                }
                Err(err) => {
                    last_attempt_err = Some(SttTranscriptionError {
                        provider: "openai_whisper".into(),
                        code: "PROVIDER_REQUEST_FAILED".into(),
                        message: err,
                    });
                }
            }
        }
    }

    // 3. Explicit GROQ_API_KEY
    if matches!(provider.as_str(), "auto" | "groq" | "whisper") {
        if let Some(key) = env_groq_key.as_deref() {
            let model = env_model.as_deref().unwrap_or("whisper-large-v3-turbo");
            match execute_openai_stt_request(
                http_client,
                "https://api.groq.com/openai/v1/audio/transcriptions",
                key,
                model,
                language,
                audio_bytes.to_vec(),
                file_name,
                mime_type,
            )
            .await
            {
                Ok(text) => {
                    return Ok(SttTranscriptionResult {
                        text,
                        provider: "groq_whisper".into(),
                    });
                }
                Err(err) => {
                    last_attempt_err = Some(SttTranscriptionError {
                        provider: "groq_whisper".into(),
                        code: "PROVIDER_REQUEST_FAILED".into(),
                        message: err,
                    });
                }
            }
        }
    }

    // 4. Configured ProviderRouter Whisper-compatible providers (OpenAI / Groq / active OpenAI-compat)
    if let Some(router) = provider_router {
        if matches!(provider.as_str(), "auto" | "openai" | "whisper" | "groq") {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let (active_id, _, _) = router.active_info();
            let providers = router.list_providers();
            let mut whisper_candidates: Vec<(String, String, String, &'static str)> = Vec::new();
            let mut seen_endpoints: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            for p in &providers {
                if !p.enabled || p.is_subscription {
                    continue;
                }
                let Some(key) = pick_provider_api_key(p, now_ms) else {
                    continue;
                };
                let base_lower = p.base_url.to_ascii_lowercase();
                if matches!(provider.as_str(), "auto" | "openai" | "whisper")
                    && (p.id.eq_ignore_ascii_case("openai")
                        || base_lower.contains("api.openai.com"))
                {
                    let ep = "https://api.openai.com/v1/audio/transcriptions".to_string();
                    if seen_endpoints.insert(ep.clone()) {
                        whisper_candidates.push((
                            ep,
                            key,
                            env_model.clone().unwrap_or_else(|| "whisper-1".into()),
                            "openai_whisper",
                        ));
                    }
                } else if matches!(provider.as_str(), "auto" | "groq" | "whisper")
                    && (p.id.eq_ignore_ascii_case("groq") || base_lower.contains("api.groq.com"))
                {
                    let ep = "https://api.groq.com/openai/v1/audio/transcriptions".to_string();
                    if seen_endpoints.insert(ep.clone()) {
                        whisper_candidates.push((
                            ep,
                            key,
                            env_model
                                .clone()
                                .unwrap_or_else(|| "whisper-large-v3-turbo".into()),
                            "groq_whisper",
                        ));
                    }
                }
            }

            if matches!(provider.as_str(), "auto" | "openai" | "whisper") {
                if let Some(cfg) = providers.iter().find(|p| {
                    p.enabled
                        && !p.is_subscription
                        && p.id == active_id
                        && matches!(
                            p.api_mode,
                            super::providers::ApiMode::ChatCompletions
                                | super::providers::ApiMode::CodexResponses
                        )
                        && !p.base_url.trim().is_empty()
                }) {
                    if let Some(key) = pick_provider_api_key(cfg, now_ms) {
                        let base = cfg.base_url.trim().trim_end_matches('/');
                        let ep = if base.to_ascii_lowercase().contains("api.openai.com") {
                            "https://api.openai.com/v1/audio/transcriptions".to_string()
                        } else if base.ends_with("/audio/transcriptions") {
                            base.to_string()
                        } else {
                            format!("{base}/audio/transcriptions")
                        };
                        if seen_endpoints.insert(ep.clone()) {
                            whisper_candidates.push((
                                ep,
                                key,
                                env_model.clone().unwrap_or_else(|| "whisper-1".into()),
                                "configured_provider_stt",
                            ));
                        }
                    }
                }
            }

            for (ep, key, model, label) in whisper_candidates {
                if let Err(err) = resolve_and_validate_public_http_url(&ep).await {
                    last_attempt_err = Some(SttTranscriptionError {
                        provider: label.into(),
                        code: "BLOCKED_ENDPOINT".into(),
                        message: format!("Blocked unsafe STT endpoint URL: {err}"),
                    });
                    continue;
                }
                match execute_openai_stt_request(
                    http_client,
                    &ep,
                    &key,
                    &model,
                    language,
                    audio_bytes.to_vec(),
                    file_name,
                    mime_type,
                )
                .await
                {
                    Ok(text) => {
                        return Ok(SttTranscriptionResult {
                            text,
                            provider: label.into(),
                        });
                    }
                    Err(err) => {
                        last_attempt_err = Some(SttTranscriptionError {
                            provider: label.into(),
                            code: "PROVIDER_REQUEST_FAILED".into(),
                            message: err,
                        });
                    }
                }
            }
        }

        // 5. Configured ProviderRouter multimodal audio models (Gemini / Google Vertex / Antigravity OAuth & API keys, OpenAI audio chat)
        if matches!(
            provider.as_str(),
            "auto" | "gemini" | "vertex" | "multimodal" | "openai"
        ) {
            match try_multimodal_router_stt(
                router,
                audio_bytes,
                file_name,
                mime_type,
                language,
                &provider,
            )
            .await
            {
                Ok(Some(res)) => return Ok(res),
                Ok(None) => {}
                Err(err) => {
                    if last_attempt_err.is_none() {
                        last_attempt_err = Some(SttTranscriptionError {
                            provider: "multimodal_stt".into(),
                            code: "PROVIDER_REQUEST_FAILED".into(),
                            message: err,
                        });
                    }
                }
            }
        }
    }

    // 6. Local installed Whisper CLI binary (e.g. whisper-cli / mlx_whisper / whisper)
    if provider == "auto" {
        if let Some(res) = try_local_whisper_cli_stt(audio_bytes, file_name, mime_type, language).await
        {
            return Ok(res);
        }
    }

    if let Some(err) = last_attempt_err {
        return Err(err);
    }

    Err(SttTranscriptionError {
        provider: if provider == "auto" {
            "openai_whisper".into()
        } else {
            provider
        },
        code: "PROVIDER_NOT_CONFIGURED".into(),
        message: "Speech-to-text provider is unavailable: configure OPENAI_API_KEY, GROQ_API_KEY, FABUSHI_STT_ENDPOINT_URL + FABUSHI_STT_API_KEY, or an enabled Gemini/Vertex audio provider.".into(),
    })
}

async fn tool_speech_to_text(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let provider = args
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    let language = args
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");

    let mut file_name = "audio.wav".to_string();
    let mut mime_type = "audio/wav".to_string();
    let audio_bytes = if let Some(b64) = args.get("audio_base64").and_then(|v| v.as_str()) {
        match base64_decode(b64) {
            Ok(b) => b,
            Err(e) => {
                return HermesToolResult::err(
                    "speech_to_text",
                    format!("Invalid audio_base64: {e}"),
                );
            }
        }
    } else if let Some(raw_path) = args.get("audio_path").and_then(|v| v.as_str()) {
        let resolved = match ctx.security.read() {
            Ok(sec) => match sec.validate_path(Path::new(raw_path)) {
                Ok(p) => p,
                Err(e) => return HermesToolResult::err("speech_to_text", e),
            },
            Err(_) => {
                return HermesToolResult::err("speech_to_text", "SecurityEngine lock poisoned");
            }
        };
        if let Some(name) = resolved.file_name().and_then(|n| n.to_str()) {
            if !name.trim().is_empty() {
                file_name = name.to_string();
            }
        }
        if let Some(ext) = resolved.extension().and_then(|e| e.to_str()) {
            mime_type = match ext.to_ascii_lowercase().as_str() {
                "mp3" => "audio/mpeg",
                "m4a" | "mp4" => "audio/mp4",
                "ogg" | "opus" => "audio/ogg",
                "flac" => "audio/flac",
                "webm" => "audio/webm",
                _ => "audio/wav",
            }
            .to_string();
        }
        match fs::read(&resolved) {
            Ok(b) => b,
            Err(e) => {
                return HermesToolResult::err(
                    "speech_to_text",
                    format!("Failed reading audio: {e}"),
                );
            }
        }
    } else {
        return HermesToolResult::err("speech_to_text", "Provide 'audio_path' or 'audio_base64'");
    };

    match transcribe_audio_bytes_with_router(
        &ctx.http_client,
        ctx.provider_router.as_ref(),
        &audio_bytes,
        &file_name,
        &mime_type,
        language,
        &provider,
    )
    .await
    {
        Ok(res) => HermesToolResult::ok(
            "speech_to_text",
            res.text.clone(),
            Some(json!({
                "provider": res.provider,
                "transcript": res.text,
                "language": language,
            })),
        ),
        Err(err) => media_provider_unavailable(
            "speech_to_text",
            &err.provider,
            &err.code,
            err.message,
            Some(json!({ "byte_len": audio_bytes.len(), "language": language })),
        ),
    }
}

async fn tool_vision_analyze(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(prompt) = args
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("vision_analyze", "Missing required 'prompt'");
    };
    let detail = args
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("auto");
    let requested_model = args
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let (image_ref_url, meta_extra) = if let Some(image_url) =
        args.get("image_url").and_then(|v| v.as_str())
    {
        let trimmed = image_url.trim();
        if trimmed.is_empty() {
            return HermesToolResult::err("vision_analyze", "'image_url' cannot be empty");
        }
        if !trimmed.starts_with("data:") {
            if let Err(err) = resolve_and_validate_public_http_url(trimmed).await {
                return HermesToolResult::err(
                    "vision_analyze",
                    format!("Blocked unsafe image_url: {err}"),
                );
            }
        }
        (trimmed.to_string(), json!({ "source": "url" }))
    } else {
        let bytes = if let Some(b64) = args.get("image_base64").and_then(|v| v.as_str()) {
            match base64_decode(b64) {
                Ok(b) => b,
                Err(e) => {
                    return HermesToolResult::err(
                        "vision_analyze",
                        format!("Invalid image_base64: {e}"),
                    );
                }
            }
        } else if let Some(raw_path) = args.get("image_path").and_then(|v| v.as_str()) {
            let resolved = match ctx.security.read() {
                Ok(sec) => match sec.validate_path(Path::new(raw_path)) {
                    Ok(p) => p,
                    Err(e) => return HermesToolResult::err("vision_analyze", e),
                },
                Err(_) => {
                    return HermesToolResult::err("vision_analyze", "SecurityEngine lock poisoned");
                }
            };
            match fs::read(&resolved) {
                Ok(b) => b,
                Err(e) => {
                    return HermesToolResult::err(
                        "vision_analyze",
                        format!("Failed reading image: {e}"),
                    );
                }
            }
        } else {
            return HermesToolResult::err(
                "vision_analyze",
                "Provide 'image_path', 'image_base64', or 'image_url'",
            );
        };

        let (width, height, format, has_alpha) = match ThumbnailGenerator::probe_metadata(&bytes) {
            Ok(meta) => (meta.width, meta.height, meta.format, meta.has_alpha),
            Err(_) => probe_basic_image_header(&bytes),
        };
        let mime = match format.as_str() {
            "png" => "image/png",
            "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "svg" => "image/svg+xml",
            _ => "application/octet-stream",
        };
        let data_url = format!("data:{mime};base64,{}", base64_encode(&bytes));
        (
            data_url,
            json!({"source": "binary", "width": width, "height": height, "format": format, "has_alpha": has_alpha, "byte_len": bytes.len(), "mime_type": mime, }),
        )
    };

    let custom_endpoint = fabushi_harness::brand::BrandEnvResolver::resolve("VISION_ENDPOINT_URL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let api_key = fabushi_harness::brand::BrandEnvResolver::resolve("VISION_API_KEY")
        .map(|v| v.value)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let vision_model = requested_model
        .or_else(|| {
            fabushi_harness::brand::BrandEnvResolver::resolve("VISION_MODEL")
                .map(|v| v.value.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "gpt-4o-mini".to_string());

    let (endpoint, provider_label) = if let Some(ref ep) = custom_endpoint {
        if let Err(err) = resolve_and_validate_public_http_url(ep).await {
            return media_provider_unavailable(
                "vision_analyze",
                "custom_vision",
                "BLOCKED_ENDPOINT",
                format!("Blocked unsafe vision endpoint URL: {err}"),
                Some(meta_extra),
            );
        }
        (ep.as_str(), "custom_vision")
    } else {
        (
            "https://api.openai.com/v1/chat/completions",
            "openai_vision",
        )
    };

    let Some(ref key) = api_key else {
        return media_provider_unavailable(
            "vision_analyze",
            provider_label,
            "VISION_MODEL_NOT_CONFIGURED",
            "Vision analysis unavailable: no multimodal vision model credentials configured (set OPENAI_API_KEY or FABUSHI_VISION_ENDPOINT_URL + FABUSHI_VISION_API_KEY).",
            Some(meta_extra),
        );
    };

    match execute_vision_chat_request(
        &ctx.http_client,
        endpoint,
        key,
        &vision_model,
        prompt,
        &image_ref_url,
        detail,
    )
    .await
    {
        Ok(analysis) => {
            let mut structured = meta_extra;
            if let Some(obj) = structured.as_object_mut() {
                obj.insert("provider".into(), json!(provider_label));
                obj.insert("model".into(), json!(vision_model));
                obj.insert("analysis".into(), json!(analysis));
            }
            HermesToolResult::ok("vision_analyze", analysis, Some(structured))
        }
        Err(err) => media_provider_unavailable(
            "vision_analyze",
            provider_label,
            "VISION_REQUEST_FAILED",
            err,
            Some(meta_extra),
        ),
    }
}

fn probe_basic_image_header(bytes: &[u8]) -> (u32, u32, String, bool) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w, h, "png".into(), true);
    }
    if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (w, h, "gif".into(), true);
    }
    let text_prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    if text_prefix.contains("<svg") {
        return (512, 512, "svg".into(), true);
    }
    (0, 0, "unknown".into(), false)
}

async fn tool_image_generate(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(prompt) = args
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("image_generate", "Missing required 'prompt'");
    };
    let size = args
        .get("size")
        .and_then(|v| v.as_str())
        .unwrap_or("1024x1024");
    let provider = args
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();

    if provider == "local" {
        return media_provider_unavailable(
            "image_generate",
            "local",
            "PROVIDER_UNSUPPORTED",
            "Local placeholder SVG/PNG image fallback is disabled. Configure OPENAI_API_KEY or FABUSHI_IMAGE_GEN_ENDPOINT_URL to use a real image generation provider.",
            None,
        );
    }

    let custom_endpoint =
        fabushi_harness::brand::BrandEnvResolver::resolve("IMAGE_GEN_ENDPOINT_URL")
            .map(|v| v.value.trim().to_string())
            .filter(|s| !s.is_empty());
    let api_key = fabushi_harness::brand::BrandEnvResolver::resolve("IMAGE_GEN_API_KEY")
        .map(|v| v.value)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (endpoint, provider_label) = if let Some(ref ep) = custom_endpoint {
        if let Err(err) = resolve_and_validate_public_http_url(ep).await {
            return media_provider_unavailable(
                "image_generate",
                "custom_image_gen",
                "BLOCKED_ENDPOINT",
                format!("Blocked unsafe image generation endpoint URL: {err}"),
                None,
            );
        }
        (ep.as_str(), "custom_image_gen")
    } else if matches!(provider.as_str(), "openai" | "auto") {
        ("https://api.openai.com/v1/images/generations", "openai")
    } else {
        return media_provider_unavailable(
            "image_generate",
            &provider,
            "PROVIDER_UNSUPPORTED",
            format!("Unsupported image generation provider '{provider}'."),
            None,
        );
    };

    let Some(ref key) = api_key else {
        return media_provider_unavailable(
            "image_generate",
            provider_label,
            "PROVIDER_NOT_CONFIGURED",
            "Image generation provider is unavailable: configure OPENAI_API_KEY or FABUSHI_IMAGE_GEN_ENDPOINT_URL + FABUSHI_IMAGE_GEN_API_KEY.",
            None,
        );
    };

    match execute_openai_image_gen_request(&ctx.http_client, endpoint, key, prompt, size).await {
        Ok(b64) => {
            let bytes = match base64_decode(&b64) {
                Ok(b) => b,
                Err(e) => {
                    return media_provider_unavailable(
                        "image_generate",
                        provider_label,
                        "INVALID_PROVIDER_PAYLOAD",
                        format!("Image generation provider returned invalid base64 payload: {e}"),
                        None,
                    );
                }
            };
            let saved = maybe_write_asset(
                args.get("output_path").and_then(|v| v.as_str()),
                &bytes,
                ctx,
            );
            HermesToolResult::ok(
                "image_generate",
                format!(
                    "Generated image ({} bytes) via {provider_label}",
                    bytes.len()
                ),
                Some(json!({
                    "provider": provider_label,
                    "format": "png",
                    "byte_len": bytes.len(),
                    "output_path": saved,
                })),
            )
            .with_artifact(HermesToolArtifact {
                kind: "image".into(),
                name: "generated.png".into(),
                mime_type: "image/png".into(),
                path: saved,
                data_base64: Some(b64),
                metadata: json!({ "prompt": prompt, "size": size }),
            })
        }
        Err(err) => media_provider_unavailable(
            "image_generate",
            provider_label,
            "PROVIDER_REQUEST_FAILED",
            err,
            None,
        ),
    }
}

async fn tool_video_generate(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(prompt) = args
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("video_generate", "Missing required 'prompt'");
    };
    let duration_secs = args
        .get("duration_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(4);
    let resolution = args
        .get("resolution")
        .and_then(|v| v.as_str())
        .unwrap_or("1280x720");
    let provider = args
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();

    let endpoint = fabushi_harness::brand::BrandEnvResolver::resolve("VIDEO_GEN_ENDPOINT_URL")
        .map(|v| v.value.trim().to_string())
        .filter(|s| !s.is_empty());
    let api_key = fabushi_harness::brand::BrandEnvResolver::resolve("VIDEO_GEN_API_KEY")
        .map(|v| v.value)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (Some(endpoint_url), Some(key)) = (endpoint, api_key) else {
        return media_provider_unavailable(
            "video_generate",
            &provider,
            "PROVIDER_NOT_CONFIGURED",
            "Video generation provider is unavailable: offline storyboard SVG placeholders are disabled. Configure FABUSHI_VIDEO_GEN_ENDPOINT_URL and FABUSHI_VIDEO_GEN_API_KEY (or OPENAI_API_KEY).",
            Some(json!({ "duration_secs": duration_secs, "resolution": resolution })),
        );
    };

    if let Err(err) = resolve_and_validate_public_http_url(&endpoint_url).await {
        return media_provider_unavailable(
            "video_generate",
            &provider,
            "BLOCKED_ENDPOINT",
            format!("Blocked unsafe video generation endpoint URL: {err}"),
            None,
        );
    }

    let resp = match ctx
        .http_client
        .post(&endpoint_url)
        .bearer_auth(&key)
        .json(&json!({
            "prompt": prompt,
            "duration_secs": duration_secs,
            "resolution": resolution,
            "provider": provider,
        }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return media_provider_unavailable(
                "video_generate",
                &provider,
                "PROVIDER_REQUEST_FAILED",
                format!("Video generation request failed: {e}"),
                None,
            );
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return media_provider_unavailable(
            "video_generate",
            &provider,
            "PROVIDER_REQUEST_FAILED",
            format!(
                "Video generation provider returned HTTP {}: {}",
                status.as_u16(),
                body.chars().take(240).collect::<String>()
            ),
            None,
        );
    }
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return media_provider_unavailable(
                "video_generate",
                &provider,
                "INVALID_PROVIDER_PAYLOAD",
                format!("Invalid video generation JSON response: {e}"),
                None,
            );
        }
    };
    let saved = if let Some(b64) = body.get("video_base64").and_then(Value::as_str) {
        base64_decode(b64).ok().and_then(|bytes| {
            maybe_write_asset(
                args.get("output_path").and_then(|v| v.as_str()),
                &bytes,
                ctx,
            )
        })
    } else {
        None
    };

    HermesToolResult::ok(
        "video_generate",
        format!(
            "Dispatched video generation ({duration_secs}s @ {resolution}) via remote provider"
        ),
        Some(json!({
            "provider": provider,
            "duration_secs": duration_secs,
            "resolution": resolution,
            "output_path": saved,
            "response": body,
        })),
    )
}

fn maybe_write_asset(
    raw_path: Option<&str>,
    bytes: &[u8],
    ctx: &HermesToolContext,
) -> Option<String> {
    let raw = raw_path?;
    let sec = ctx.security.read().ok()?;
    let resolved = sec.validate_path(Path::new(raw)).ok()?;
    if let Some(parent) = resolved.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&resolved, bytes).ok()?;
    Some(resolved.display().to_string())
}

pub fn base64_encode(input: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(input)
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let clean: String = input.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(clean.as_bytes())
        .map_err(|e| format!("Invalid base64: {e}"))
}

#[cfg(test)]
mod protected_page_takeover_tests {
    use super::*;
    use async_trait::async_trait;
    use bot_browser::backend::{
        ActionOutcome, BrowserCookie, BrowserHealthReport, NavigationResult,
    };
    use bot_browser::host_facts::HostFactsCollector;
    use bot_browser::types::DomNodeSnapshot;
    use browser_policy::OriginPolicyConfig;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    use crate::hermes::browser_session::BrowserSessionRegistry;

    struct MockProtectedBackend {
        url: StdMutex<String>,
        title: StdMutex<String>,
        text_excerpt: StdMutex<String>,
        has_password_input: StdMutex<bool>,
        has_card_input: StdMutex<bool>,
        click_count: AtomicUsize,
    }

    impl MockProtectedBackend {
        fn new(url: &str, title: &str, text: &str, has_password: bool, has_card: bool) -> Self {
            Self {
                url: StdMutex::new(url.to_string()),
                title: StdMutex::new(title.to_string()),
                text_excerpt: StdMutex::new(text.to_string()),
                has_password_input: StdMutex::new(has_password),
                has_card_input: StdMutex::new(has_card),
                click_count: AtomicUsize::new(0),
            }
        }

        fn ok_outcome(op: &str) -> ActionOutcome {
            ActionOutcome {
                ok: true,
                operation: op.to_string(),
                duration_ms: 1,
                matched_strategy: Some("mock".to_string()),
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            }
        }
    }

    #[async_trait]
    impl BrowserSessionBackend for MockProtectedBackend {
        fn backend_kind(&self) -> BrowserBackendKind {
            BrowserBackendKind::MockCdp
        }

        async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
            *self.url.lock().unwrap() = url.to_string();
            let origin = NormalizedOrigin::parse(url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| url.to_string());
            Ok(NavigationResult {
                url: url.to_string(),
                origin,
                title: self.title.lock().unwrap().clone(),
                duration_ms: 5,
                backend: BrowserBackendKind::MockCdp,
            })
        }

        async fn go_back(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn go_forward(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn reload(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn current_url(&self) -> Result<String, BotBrowserError> {
            Ok(self.url.lock().unwrap().clone())
        }
        async fn page_title(&self) -> Result<String, BotBrowserError> {
            Ok(self.title.lock().unwrap().clone())
        }

        async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
            let url = self.url.lock().unwrap().clone();
            let origin = NormalizedOrigin::parse(&url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| url.clone());
            let mut elements = Vec::new();
            if *self.has_password_input.lock().unwrap() {
                elements.push(DomNodeSnapshot {
                    ref_id: "e1".to_string(),
                    tag: "input".to_string(),
                    selector: "input[name='password']".to_string(),
                    input_type: Some("password".to_string()),
                    name: Some("password".to_string()),
                    is_password: true,
                    value: Some("super-secret-value".to_string()),
                    ..Default::default()
                });
            }
            if *self.has_card_input.lock().unwrap() {
                elements.push(DomNodeSnapshot {
                    ref_id: "e2".to_string(),
                    tag: "input".to_string(),
                    selector: "input[name='cardnumber']".to_string(),
                    input_type: Some("text".to_string()),
                    name: Some("cardnumber".to_string()),
                    ..Default::default()
                });
            }
            Ok(BrowserSnapshot {
                url,
                origin,
                title: self.title.lock().unwrap().clone(),
                text_excerpt: self.text_excerpt.lock().unwrap().clone(),
                interactive_elements: elements,
                ..Default::default()
            })
        }

        async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
            Ok(json!({}))
        }

        async fn click_locator(
            &self,
            _locator: &SemanticLocator,
        ) -> Result<ActionOutcome, BotBrowserError> {
            self.click_count.fetch_add(1, Ordering::SeqCst);
            Ok(Self::ok_outcome("click"))
        }

        async fn fill_locator(
            &self,
            _locator: &SemanticLocator,
            _value: &str,
            _is_secret: bool,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("fill"))
        }

        async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("press_key"))
        }

        async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("scroll"))
        }

        async fn wait_for_locator(
            &self,
            _locator: &SemanticLocator,
            _timeout_ms: u64,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("wait"))
        }

        async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
            Ok(vec![137, 80, 78, 71, 13, 10, 26, 10])
        }

        async fn export_cookies(
            &self,
            _domain_filter: Option<&str>,
        ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
            Ok(Vec::new())
        }

        async fn import_cookies(
            &self,
            _cookies: &[BrowserCookie],
        ) -> Result<usize, BotBrowserError> {
            Ok(0)
        }

        async fn dispatch_pointer_event(
            &self,
            _event: PointerInputEvent,
        ) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn health_report(&self) -> BrowserHealthReport {
            BrowserHealthReport::healthy_minimal(
                BrowserBackendKind::MockCdp,
                self.url.lock().unwrap().clone(),
                self.title.lock().unwrap().clone(),
            )
        }

        async fn inspect_page_protection_signals(
            &self,
        ) -> Result<PageProtectionSignals, BotBrowserError> {
            let url = self.url.lock().unwrap().clone();
            let origin = NormalizedOrigin::parse(&url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_default();
            Ok(PageProtectionSignals {
                url,
                origin,
                title: self.title.lock().unwrap().clone(),
                visible_text_excerpt: self.text_excerpt.lock().unwrap().clone(),
                has_password_input: *self.has_password_input.lock().unwrap(),
                has_otp_input: false,
                has_card_input: *self.has_card_input.lock().unwrap(),
                iframe_origins: Vec::new(),
            })
        }
    }

    fn build_test_ctx(
        backend: Arc<MockProtectedBackend>,
        allowlist: Vec<String>,
    ) -> (
        tempfile::TempDir,
        HermesToolContext,
        Arc<BrowserSessionRegistry>,
        Arc<HostFactsCollector>,
        mpsc::Receiver<HermesEvent>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Arc::new(BrowserSessionRegistry::new());
        reg.set_origin_policy(OriginPolicyConfig {
            allowlist,
            allow_loopback_dev: true,
            ..Default::default()
        });
        reg.register_active_backend("tab-1", backend);
        let facts = Arc::new(HostFactsCollector::new("bsub_test", "tab-1"));
        let (tx, rx) = mpsc::channel(32);

        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.session_id = "tab-1".to_string();
        ctx.browser_sessions = Some(Arc::clone(&reg));
        ctx.browser_host_facts = Some(Arc::clone(&facts));
        ctx.browser_subagent_session_id = Some("bsub_test".to_string());
        ctx.browser_subagent_tab_session_id = Some("tab-1".to_string());
        ctx.browser_parent_event_tx = Some(tx);
        (tmp, ctx, reg, facts, rx)
    }

    #[tokio::test]
    async fn browser_snapshot_reads_login_error_page_without_blocking_takeover() {
        let backend = Arc::new(MockProtectedBackend::new(
            "https://x.com/i/flow/login",
            "X - 登录",
            "看看正在发生什么 电子邮箱或用户名 出现意外错误。请重试。",
            true,
            false,
        ));
        let (_tmp, ctx, _reg, facts, mut rx) = build_test_ctx(backend, vec!["x.com".to_string()]);

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool("browser_snapshot", json!({}), &ctx),
        )
        .await
        .expect("browser_snapshot must never block waiting for login takeover");

        assert!(res.success, "expected ok snapshot, got: {}", res.output);
        assert!(res.output.contains("出现意外错误。请重试。"));
        assert!(!res.output.contains("super-secret-value"));
        assert!(res.output.contains("AUTH_REQUIRED"));
        assert!(res.output.contains("Read-only inspection succeeded"));
        assert!(
            rx.try_recv().is_err(),
            "read-only snapshot must NOT emit BrowserTakeoverRequired"
        );
        let host_snap = facts.snapshot();
        assert_eq!(host_snap.current_origin.as_deref(), Some("https://x.com"));
        assert!(host_snap.takeovers_triggered.is_empty());
    }

    #[tokio::test]
    async fn browser_navigate_to_auth_page_emits_advisory_without_unsolicited_login_popup() {
        let backend = Arc::new(MockProtectedBackend::new(
            "about:blank",
            "Sign In",
            "出现意外错误。请重试。",
            true,
            false,
        ));
        let (_tmp, ctx, _reg, facts, mut rx) =
            build_test_ctx(backend, vec!["http://127.0.0.1:8080".to_string()]);

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool(
                "browser_navigate",
                json!({ "url": "http://127.0.0.1:8080/login" }),
                &ctx,
            ),
        )
        .await
        .expect("navigating to login page to inspect must not block with unsolicited popup");

        assert!(res.success, "expected ok navigate, got: {}", res.output);
        assert!(res.output.contains("AUTH_REQUIRED"));
        assert!(res.output.contains("browser_request_takeover"));
        assert!(
            rx.try_recv().is_err(),
            "navigation to auth page must NOT auto-emit BrowserTakeoverRequired"
        );
        assert!(facts.snapshot().takeovers_triggered.is_empty());
    }

    #[tokio::test]
    async fn browser_navigate_to_payment_page_still_requires_mandatory_takeover() {
        let backend = Arc::new(MockProtectedBackend::new(
            "about:blank",
            "Checkout",
            "Complete your payment",
            false,
            true,
        ));
        let (_tmp, ctx, reg, facts, mut rx) =
            build_test_ctx(backend, vec!["http://127.0.0.1:8080".to_string()]);

        let sess = reg.get_session("tab-1").unwrap();
        let resumer = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .expect("expected BrowserTakeoverRequired event")
                .expect("channel open");
            assert!(matches!(
                ev,
                HermesEvent::BrowserTakeoverRequired {
                    reason: TakeoverReason::Payment { .. },
                    ..
                }
            ));
            sess.user_resume_ai();
        });

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool(
                "browser_navigate",
                json!({ "url": "http://127.0.0.1:8080/checkout" }),
                &ctx,
            ),
        )
        .await
        .expect("payment takeover should resume after user confirms");

        resumer.await.unwrap();
        assert!(res.success, "expected resumed ok, got: {}", res.output);
        assert!(res.output.contains("PAYMENT_REQUIRED"));
        assert!(
            facts
                .snapshot()
                .takeovers_triggered
                .iter()
                .any(|t| matches!(t, TakeoverReason::Payment { .. }))
        );
    }

    #[tokio::test]
    async fn browser_click_on_payment_page_blocks_before_executing_click() {
        let backend = Arc::new(MockProtectedBackend::new(
            "https://checkout.stripe.com/c/pay/cs_test",
            "Stripe Checkout",
            "Pay $49.00",
            false,
            true,
        ));
        let (_tmp, ctx, reg, _facts, mut rx) = build_test_ctx(
            Arc::clone(&backend),
            vec!["checkout.stripe.com".to_string()],
        );

        let sess = reg.get_session("tab-1").unwrap();
        let resumer = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .expect("expected BrowserTakeoverRequired event")
                .expect("channel open");
            assert!(matches!(
                ev,
                HermesEvent::BrowserTakeoverRequired {
                    reason: TakeoverReason::Payment { .. },
                    ..
                }
            ));
            sess.user_resume_ai();
        });

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool("browser_click", json!({ "selector": "#pay-now" }), &ctx),
        )
        .await
        .expect("payment click guard should resume");

        resumer.await.unwrap();
        assert!(res.success);
        assert_eq!(
            backend.click_count.load(Ordering::SeqCst),
            0,
            "click must NEVER execute on a payment page before human takeover"
        );
    }

    #[tokio::test]
    async fn browser_click_on_login_page_still_enforces_login_takeover() {
        let backend = Arc::new(MockProtectedBackend::new(
            "https://x.com/i/flow/login",
            "X - 登录",
            "Sign in to X",
            true,
            false,
        ));
        let (_tmp, ctx, reg, _facts, mut rx) = build_test_ctx(backend, vec!["x.com".to_string()]);

        let sess = reg.get_session("tab-1").unwrap();
        let resumer = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .expect("expected BrowserTakeoverRequired event")
                .expect("channel open");
            assert!(matches!(
                ev,
                HermesEvent::BrowserTakeoverRequired {
                    reason: TakeoverReason::Login { .. },
                    ..
                }
            ));
            sess.user_resume_ai();
        });

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool("browser_click", json!({ "selector": "#next-btn" }), &ctx),
        )
        .await
        .expect("login click takeover should resume");

        resumer.await.unwrap();
        assert!(res.success);
        assert!(res.output.contains("AUTH_REQUIRED"));
    }

    #[tokio::test]
    async fn browser_request_takeover_emits_structured_login_and_does_not_loop_on_resume() {
        let backend = Arc::new(MockProtectedBackend::new(
            "https://x.com/i/flow/login",
            "X - 登录",
            "出现意外错误。请重试。",
            true,
            false,
        ));
        let (_tmp, ctx, reg, _facts, mut rx) = build_test_ctx(backend, vec!["x.com".to_string()]);

        let sess = reg.get_session("tab-1").unwrap();
        let resumer = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .expect("expected BrowserTakeoverRequired event")
                .expect("channel open");
            assert!(matches!(
                ev,
                HermesEvent::BrowserTakeoverRequired {
                    reason: TakeoverReason::Login { .. },
                    ..
                }
            ));
            sess.user_resume_ai();
            rx
        });

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool(
                "browser_request_takeover",
                json!({ "reason": "请在 x.com 完成登录" }),
                &ctx,
            ),
        )
        .await
        .expect(
            "resuming while still on failing login screen must NOT loop into a second takeover",
        );

        let mut rx = resumer.await.unwrap();
        assert!(res.success, "expected ok resume, got: {}", res.output);
        assert!(res.output.contains("出现意外错误。请重试。"));
        assert!(
            rx.try_recv().is_err(),
            "takeover_resume must NOT emit a second BrowserTakeoverRequired"
        );
    }

    #[tokio::test]
    async fn browser_request_takeover_emits_structured_event_without_origin_policy_and_records_side_chat_thread() {
        let backend = Arc::new(MockProtectedBackend::new(
            "https://mp.weixin.qq.com/cgi-bin/home",
            "微信公众平台",
            "请扫描二维码确认登录",
            false,
            false,
        ));
        let tmp = tempfile::tempdir().unwrap();
        let reg = Arc::new(BrowserSessionRegistry::new());
        // Intentionally leave origin_policy unset/default (non-subagent direct chat path).
        reg.register_active_backend("btab_mp_1", backend);
        let (tx, mut rx) = mpsc::channel(32);

        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.session_id = "local_chat_88_thread_side_gemini".to_string();
        ctx.browser_sessions = Some(Arc::clone(&reg));
        ctx.browser_parent_event_tx = Some(tx);

        let sess = reg.get_session("btab_mp_1").unwrap();
        let resumer = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                .await
                .expect("expected BrowserTakeoverRequired even without origin_policy")
                .expect("channel open");
            match ev {
                HermesEvent::BrowserTakeoverRequired {
                    browser_session_id,
                    reason,
                    ..
                } => {
                    assert_eq!(browser_session_id, "btab_mp_1");
                    match reason {
                        TakeoverReason::UserAssist {
                            origin,
                            description,
                        } => {
                            assert!(origin.contains("mp.weixin.qq.com"));
                            assert!(description.contains("扫码登录微信公众号"));
                        }
                        other => panic!("expected UserAssist fallback, got {other:?}"),
                    }
                }
                other => panic!("expected BrowserTakeoverRequired, got {other:?}"),
            }
            sess.user_resume_ai();
        });

        let res = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool(
                "browser_request_takeover",
                json!({
                    "session_id": "btab_mp_1",
                    "reason": "请扫码登录微信公众号后点击我已完成"
                }),
                &ctx,
            ),
        )
        .await
        .expect("browser_request_takeover should resume after user_resume_ai");

        resumer.await.unwrap();
        assert!(res.success, "expected ok resume, got: {}", res.output);
        assert_eq!(
            reg.tab_owner_thread_id("btab_mp_1").as_deref(),
            Some("side_gemini"),
            "Side Chat thread_id must be tagged onto the browser tab session"
        );

        // Explicit `sensitive: true` must still emit `TakeoverReason::SensitiveAction`.
        let sess2 = reg.get_session("btab_mp_1").unwrap();
        let (tx2, mut rx2) = mpsc::channel(8);
        ctx.browser_parent_event_tx = Some(tx2);
        let resumer2 = tokio::spawn(async move {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx2.recv())
                .await
                .expect("expected BrowserTakeoverRequired for sensitive=true")
                .expect("channel open");
            match ev {
                HermesEvent::BrowserTakeoverRequired {
                    reason: TakeoverReason::SensitiveAction { description, .. },
                    ..
                } => assert!(description.contains("最终发表")),
                other => panic!("expected SensitiveAction when sensitive=true, got {other:?}"),
            }
            sess2.user_resume_ai();
        });
        let res2 = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            execute_web_media_tool(
                "browser_request_takeover",
                json!({
                    "session_id": "btab_mp_1",
                    "reason": "请确认最终发表视频",
                    "sensitive": true
                }),
                &ctx,
            ),
        )
        .await
        .expect("sensitive takeover should resume");
        resumer2.await.unwrap();
        assert!(res2.success, "expected ok resume, got: {}", res2.output);
    }

    #[test]
    fn browser_download_filename_derivation_and_confined_workspace_writer() {
        assert_eq!(
            derive_download_filename_from_url(
                "https://raw.githubusercontent.com/cbeta-org/xml-p5/master/T/T13/T13n0423.xml",
                Some("text/xml; charset=utf-8"),
            ),
            "T13n0423.xml"
        );
        let decoded = derive_download_filename_from_url(
            "https://zh.wikisource.org/zh-hans/%E5%83%A7%E4%BC%BD%E5%90%92%E7%B6%93",
            Some("text/html; charset=utf-8"),
        );
        assert_eq!(decoded, "僧伽吒經.html");

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let payload = b"<?xml version=\"1.0\"?><TEI>sutra</TEI>";
        let (name1, path1, rel1, sha1) =
            write_confined_workspace_download(tmp.path(), "T13n0423.xml", payload)
                .expect("first download write");
        assert_eq!(name1, "T13n0423.xml");
        assert_eq!(rel1, "downloads/T13n0423.xml");
        assert_eq!(fs::read(&path1).unwrap(), payload);
        assert_eq!(sha1, sha256_hex_bytes(payload));

        // Second download with the same name allocates a unique suffix without overwriting.
        let (name2, path2, rel2, sha2) =
            write_confined_workspace_download(tmp.path(), "T13n0423.xml", b"second copy")
                .expect("second unique download write");
        assert_eq!(name2, "T13n0423_1.xml");
        assert_eq!(rel2, "downloads/T13n0423_1.xml");
        assert_ne!(path1, path2);
        assert_ne!(sha1, sha2);
        assert_eq!(fs::read(&path1).unwrap(), payload);
        assert_eq!(fs::read(&path2).unwrap(), b"second copy");

        // Path traversal filenames are strictly rejected.
        assert!(write_confined_workspace_download(tmp.path(), "../escape.txt", b"x").is_err());
    }

    #[test]
    fn test_parse_press_key_args_locator_modifiers_and_chords() {
        // Explicit modifiers + ref_id locator
        let parsed = parse_press_key_args(&json!({
            "key": "a",
            "ref_id": "el_4",
            "modifiers": ["Control"]
        }))
        .expect("parse Control+a with ref_id");
        assert_eq!(parsed.dispatch_key, "a");
        assert_eq!(parsed.modifier_mask, 2);
        assert_eq!(parsed.display_chord, "Control+a");
        assert_eq!(
            parsed.locator.as_ref().and_then(|l| l.ref_id.as_deref()),
            Some("el_4")
        );

        // Full semantic locator fields (`selector`, `text_anchor`, `aria_label`, `role`, `name`, `test_id`) + Meta+Shift+Enter
        let semantic = parse_press_key_args(&json!({
            "key": "Enter",
            "selector": "#inspect-input",
            "text_anchor": "Inspect any URL",
            "aria_label": "Inspect URL",
            "role": "combobox",
            "name": "search_q",
            "test_id": "gsc-url-bar",
            "modifiers": ["Meta", "Shift"]
        }))
        .expect("parse Meta+Shift+Enter with semantic locator");
        assert_eq!(semantic.dispatch_key, "Enter");
        assert_eq!(semantic.modifier_mask, 12);
        assert!(semantic.resolved.is_enter);
        let loc = semantic.locator.expect("semantic locator present");
        assert_eq!(loc.css_selector.as_deref(), Some("#inspect-input"));
        assert_eq!(loc.text_anchor.as_deref(), Some("Inspect any URL"));
        assert_eq!(loc.aria_label.as_deref(), Some("Inspect URL"));
        assert_eq!(loc.role.as_deref(), Some("combobox"));
        assert_eq!(loc.name_attr.as_deref(), Some("search_q"));
        assert_eq!(loc.test_id.as_deref(), Some("gsc-url-bar"));

        // Chord string syntax without separate modifiers array
        let chord_ctrl_a = parse_press_key_args(&json!({ "key": "Control+a" }))
            .expect("parse Control+a chord");
        assert_eq!(chord_ctrl_a.dispatch_key, "a");
        assert_eq!(chord_ctrl_a.modifier_mask, 2);

        let chord_shift_enter = parse_press_key_args(&json!({ "key": "Shift+Enter" }))
            .expect("parse Shift+Enter chord");
        assert_eq!(chord_shift_enter.dispatch_key, "Enter");
        assert_eq!(chord_shift_enter.modifier_mask, 8);
        assert!(chord_shift_enter.resolved.is_enter);

        // Whitespace control keys (`\n`, `\r`, `\r\n`, `\t`, `" "`) must NOT be trimmed to empty.
        for raw_enter in ["\n", "\r", "\r\n"] {
            let parsed_enter = parse_press_key_args(&json!({ "key": raw_enter }))
                .unwrap_or_else(|e| panic!("expected {raw_enter:?} to parse as Enter, got {e}"));
            assert_eq!(parsed_enter.dispatch_key, "Enter");
            assert!(parsed_enter.resolved.is_enter);
        }
        let parsed_tab = parse_press_key_args(&json!({ "key": "\t" }))
            .expect("expected '\\t' to parse as Tab");
        assert_eq!(parsed_tab.dispatch_key, "Tab");
        assert_eq!(parsed_tab.resolved.code, "Tab");
        let parsed_space = parse_press_key_args(&json!({ "key": " " }))
            .expect("expected ' ' to parse as Space");
        assert_eq!(parsed_space.dispatch_key, " ");
        assert_eq!(parsed_space.resolved.code, "Space");

        // Validation errors
        assert!(
            parse_press_key_args(&json!({ "key": "Enter", "modifiers": ["HyperBogus"] })).is_err()
        );
        assert!(parse_press_key_args(&json!({ "key": "   " })).is_err());
    }

    #[test]
    fn test_parse_browser_run_step_press_key_with_locator_and_modifiers() {
        // Top-level ref_id + modifiers must NOT be dropped by raw serde deserialization.
        let step1 = parse_browser_run_step(
            &json!({
                "action": "press_key",
                "key": "Enter",
                "ref_id": "el_3",
                "modifiers": ["Shift"]
            }),
            0,
        )
        .expect("parse top-level press_key step");
        match step1.action {
            bot_browser::BrowserRunStepAction::PressKey {
                key,
                locator,
                modifiers,
            } => {
                assert_eq!(key, "Enter");
                assert_eq!(
                    locator.as_ref().and_then(|l| l.ref_id.as_deref()),
                    Some("el_3")
                );
                assert_eq!(modifiers, vec!["Shift".to_string()]);
            }
            other => panic!("expected PressKey action, got {other:?}"),
        }

        // Nested locator with selector + name alias + chord key
        let step2 = parse_browser_run_step(
            &json!({
                "action": "press_key",
                "key": "Control+a",
                "locator": {
                    "selector": "#url-bar",
                    "name": "inspect_url"
                }
            }),
            1,
        )
        .expect("parse nested locator press_key step");
        match step2.action {
            bot_browser::BrowserRunStepAction::PressKey {
                key,
                locator,
                modifiers,
            } => {
                assert_eq!(key, "Control+a");
                let loc = locator.expect("nested locator must be parsed");
                assert_eq!(loc.css_selector.as_deref(), Some("#url-bar"));
                assert_eq!(loc.name_attr.as_deref(), Some("inspect_url"));
                assert!(modifiers.is_empty());
            }
            other => panic!("expected PressKey action, got {other:?}"),
        }

        // Whitespace control keys (`\n`, `\r`, `\r\n`, `\t`) must be preserved in browser_run.
        for raw_key in ["\n", "\r", "\r\n", "\t"] {
            let step = parse_browser_run_step(
                &json!({
                    "action": "press_key",
                    "key": raw_key
                }),
                2,
            )
            .unwrap_or_else(|e| panic!("expected browser_run press_key {raw_key:?} to parse: {e}"));
            match step.action {
                bot_browser::BrowserRunStepAction::PressKey { key, .. } => {
                    assert_eq!(key, raw_key);
                }
                other => panic!("expected PressKey action, got {other:?}"),
            }
        }

        // Unknown modifier must fail cleanly.
        assert!(
            parse_browser_run_step(
                &json!({
                    "action": "press_key",
                    "key": "Enter",
                    "modifiers": ["NotAModifier"]
                }),
                3
            )
            .is_err()
        );
    }

    #[test]
    fn test_clear_focused_editable_result_blocks_sensitive_readonly_disabled_and_non_editable() {
        assert!(check_clear_focused_editable_result(&json!({ "cleared": true, "tag": "input" })).is_ok());
        assert!(check_clear_focused_editable_result(&json!({})).is_ok());

        let sens = check_clear_focused_editable_result(
            &json!({ "cleared": false, "reason": "sensitive", "tag": "input" }),
        )
        .expect_err("sensitive focused input must be rejected");
        assert!(matches!(sens, BotBrowserError::PermissionDenied(_)));

        let ro = check_clear_focused_editable_result(
            &json!({ "cleared": false, "reason": "readonly", "tag": "input" }),
        )
        .expect_err("readonly focused input must be rejected");
        assert!(ro.to_string().contains("browser_select"));

        assert!(
            check_clear_focused_editable_result(
                &json!({ "cleared": false, "reason": "disabled", "tag": "input" })
            )
            .is_err()
        );
        assert!(
            check_clear_focused_editable_result(
                &json!({ "cleared": false, "reason": "not_editable", "tag": "body" })
            )
            .is_err()
        );

        // Raw CDP `Runtime.evaluate` envelope (`{ "result": { "type": "object", "value": ... } }`)
        // returned by direct-CDP `bridge.evaluate_script` must also be unwrapped and enforced.
        let cdp_sens = check_clear_focused_editable_result(&json!({
            "result": {
                "type": "object",
                "value": { "cleared": false, "reason": "sensitive", "tag": "input" }
            }
        }))
        .expect_err("raw CDP envelope with sensitive reason must be rejected");
        assert!(matches!(cdp_sens, BotBrowserError::PermissionDenied(_)));

        let cdp_ro = check_clear_focused_editable_result(&json!({
            "result": {
                "type": "object",
                "value": { "cleared": false, "reason": "readonly", "tag": "input" }
            }
        }))
        .expect_err("raw CDP envelope with readonly reason must be rejected");
        assert!(cdp_ro.to_string().contains("<input>"));

        assert!(
            check_clear_focused_editable_result(&json!({
                "result": {
                    "type": "object",
                    "value": { "cleared": true, "tag": "input" }
                }
            }))
            .is_ok()
        );
    }

    #[test]
    fn test_split_type_text_and_submit_handles_trailing_newlines() {
        assert_eq!(
            split_type_text_and_submit("https://example.com\n", false),
            ("https://example.com", true)
        );
        assert_eq!(
            split_type_text_and_submit("https://example.com\r\n", false),
            ("https://example.com", true)
        );
        assert_eq!(
            split_type_text_and_submit("line1\nline2", false),
            ("line1\nline2", false)
        );
        assert_eq!(split_type_text_and_submit("query", true), ("query", true));
        assert_eq!(split_type_text_and_submit("\n", false), ("", true));
    }

    #[test]
    fn test_noop_submit_observation_warning_and_focus_telemetry() {
        let baseline = PreActionBaseline {
            seq: 1,
            url: "https://search.google.com/search-console".to_string(),
            title: "Search Console".to_string(),
            overlay_count: 0,
            text_hash: "h_same".to_string(),
            ..Default::default()
        };

        let rich_probe = PostActionProbe {
            seq: 1,
            url: baseline.url.clone(),
            title: baseline.title.clone(),
            overlay_count: 0,
            text_hash: baseline.text_hash.clone(),
            pending_requests: 0,
            active_element_tag: Some("input".to_string()),
            active_element_id: Some("url-input".to_string()),
            active_element_role: Some("combobox".to_string()),
            active_element_editable: Some(true),
            document_has_focus: Some(true),
            ..Default::default()
        };
        assert_eq!(
            format_active_element_summary(&rich_probe).as_deref(),
            Some("<input#url-input> (role=\"combobox\", editable=true, document_has_focus=true)")
        );

        // Unfocused document triggers clear warning mentioning document_has_focus=false.
        let unfocused_probe = PostActionProbe {
            document_has_focus: Some(false),
            ..rich_probe.clone()
        };
        let warn_unfocused =
            evaluate_noop_submit_warning(&baseline, &unfocused_probe, "Enter", false, false, false)
                .expect("expected warning when document lacks focus");
        assert!(warn_unfocused.contains("document_has_focus=false"));
        assert!(warn_unfocused.contains("browser_press_key"));

        // Focus drifted to <body> triggers <body> recovery guidance.
        let body_probe = PostActionProbe {
            active_element_tag: Some("body".to_string()),
            active_element_id: None,
            active_element_role: None,
            active_element_editable: Some(false),
            document_has_focus: Some(true),
            ..rich_probe.clone()
        };
        let warn_body =
            evaluate_noop_submit_warning(&baseline, &body_probe, "Enter", false, false, false)
                .expect("expected warning when focus is on <body>");
        assert!(warn_body.contains("<body>"));
        assert!(warn_body.contains("browser_press_key"));

        // Non-editable element triggers non-editable guidance.
        let div_probe = PostActionProbe {
            active_element_tag: Some("div".to_string()),
            active_element_editable: Some(false),
            document_has_focus: Some(true),
            ..rich_probe.clone()
        };
        let warn_div =
            evaluate_noop_submit_warning(&baseline, &div_probe, "Enter", false, false, false)
                .expect("expected warning on non-editable element");
        assert!(warn_div.contains("non-editable"));

        // Any observable change suppresses the no-op warning.
        let url_changed_probe = PostActionProbe {
            url: "https://search.google.com/search-console/inspect".to_string(),
            ..body_probe.clone()
        };
        assert!(
            evaluate_noop_submit_warning(
                &baseline,
                &url_changed_probe,
                "Enter",
                false,
                false,
                false
            )
            .is_none()
        );
        let pending_probe = PostActionProbe {
            pending_requests: 1,
            ..body_probe.clone()
        };
        assert!(
            evaluate_noop_submit_warning(&baseline, &pending_probe, "Enter", false, false, false)
                .is_none()
        );
        assert!(
            evaluate_noop_submit_warning(&baseline, &body_probe, "Enter", true, false, false)
                .is_none()
        );

        // Snapshot formatting hint uses subagent-compatible tool names.
        let snap = BrowserSnapshot {
            url: baseline.url.clone(),
            origin: "https://search.google.com".to_string(),
            title: baseline.title.clone(),
            ..Default::default()
        };
        let rendered = format_snapshot_for_llm(&snap);
        assert!(rendered.contains("browser_select"));
        assert!(rendered.contains("browser_press_key"));
        assert!(!rendered.contains("browser_select_option"));
    }

    struct MockKeyObservationBackend {
        url: String,
        press_calls: StdMutex<Vec<(String, Option<SemanticLocator>, u8)>>,
        snapshot_opts: StdMutex<Vec<bot_browser::SnapshotCaptureOptions>>,
        cleared_focused: AtomicUsize,
        char_keys: StdMutex<Vec<String>>,
        fail_enter: StdMutex<bool>,
    }

    impl MockKeyObservationBackend {
        fn new(url: &str) -> Self {
            Self {
                url: url.to_string(),
                press_calls: StdMutex::new(Vec::new()),
                snapshot_opts: StdMutex::new(Vec::new()),
                cleared_focused: AtomicUsize::new(0),
                char_keys: StdMutex::new(Vec::new()),
                fail_enter: StdMutex::new(false),
            }
        }

        fn ok_outcome(op: &str) -> ActionOutcome {
            ActionOutcome {
                ok: true,
                operation: op.to_string(),
                duration_ms: 1,
                matched_strategy: Some("mock".to_string()),
                matched_selector: None,
                x: Some(120.0),
                y: Some(64.0),
                extracted_text: None,
            }
        }
    }

    #[async_trait]
    impl BrowserSessionBackend for MockKeyObservationBackend {
        fn backend_kind(&self) -> BrowserBackendKind {
            BrowserBackendKind::MockCdp
        }

        async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
            Ok(NavigationResult {
                url: url.to_string(),
                origin: NormalizedOrigin::parse(url)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default(),
                title: "Search Console".to_string(),
                duration_ms: 1,
                backend: BrowserBackendKind::MockCdp,
            })
        }

        async fn go_back(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn go_forward(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn reload(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }
        async fn current_url(&self) -> Result<String, BotBrowserError> {
            Ok(self.url.clone())
        }
        async fn page_title(&self) -> Result<String, BotBrowserError> {
            Ok("Search Console".to_string())
        }

        async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
            self.snapshot_dom_with_options(&bot_browser::SnapshotCaptureOptions::default())
                .await
        }

        async fn snapshot_dom_with_options(
            &self,
            options: &bot_browser::SnapshotCaptureOptions,
        ) -> Result<BrowserSnapshot, BotBrowserError> {
            self.snapshot_opts.lock().unwrap().push(options.clone());
            Ok(BrowserSnapshot {
                url: self.url.clone(),
                origin: NormalizedOrigin::parse(&self.url)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default(),
                title: "Search Console".to_string(),
                scope: options.scope.clone(),
                snapshot_rev: 2,
                ..Default::default()
            })
        }

        async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError> {
            if script.contains("deleteContentBackward") {
                self.cleared_focused.fetch_add(1, Ordering::SeqCst);
                return Ok(json!({ "cleared": true }));
            }
            Ok(json!({
                "seq": 1,
                "url": self.url,
                "title": "Search Console",
                "ready_state": "complete",
                "pending_requests": 0,
                "ms_since_mutation": 500,
                "overlay_count": 0,
                "events": [],
                "inline_errors": [],
                "active_element_tag": "body",
                "active_element_editable": false,
                "document_has_focus": false,
                "text_len": 120,
                "text_hash": "stable_hash_v1"
            }))
        }

        async fn click_locator(
            &self,
            _locator: &SemanticLocator,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("click"))
        }

        async fn fill_locator(
            &self,
            _locator: &SemanticLocator,
            _value: &str,
            _is_secret: bool,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("fill"))
        }

        async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
            self.press_key_with_options(key, None, 0).await
        }

        async fn press_key_with_options(
            &self,
            key: &str,
            locator: Option<&SemanticLocator>,
            modifiers: u8,
        ) -> Result<ActionOutcome, BotBrowserError> {
            self.press_calls
                .lock()
                .unwrap()
                .push((key.to_string(), locator.cloned(), modifiers));
            if *self.fail_enter.lock().unwrap() && key.eq_ignore_ascii_case("enter") {
                return Err(BotBrowserError::Cdp("simulated enter dispatch failure".into()));
            }
            Ok(Self::ok_outcome("press_key"))
        }

        async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("scroll"))
        }

        async fn wait_for_locator(
            &self,
            _locator: &SemanticLocator,
            _timeout_ms: u64,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(Self::ok_outcome("wait"))
        }

        async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
            Ok(vec![137, 80, 78, 71, 13, 10, 26, 10])
        }

        async fn export_cookies(
            &self,
            _domain_filter: Option<&str>,
        ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
            Ok(Vec::new())
        }

        async fn import_cookies(
            &self,
            _cookies: &[BrowserCookie],
        ) -> Result<usize, BotBrowserError> {
            Ok(0)
        }

        async fn dispatch_pointer_event(
            &self,
            _event: PointerInputEvent,
        ) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError> {
            if event.kind == KeyEventKind::Char {
                assert_eq!(
                    event.key, "Unidentified",
                    "standalone Char events must use key='Unidentified' for ExtensionBridgeBackend compatibility"
                );
                self.char_keys
                    .lock()
                    .unwrap()
                    .push(event.text.unwrap_or_default());
            }
            Ok(())
        }

        async fn health_report(&self) -> BrowserHealthReport {
            BrowserHealthReport::healthy_minimal(
                BrowserBackendKind::MockCdp,
                self.url.clone(),
                "Search Console".to_string(),
            )
        }

        async fn inspect_page_protection_signals(
            &self,
        ) -> Result<PageProtectionSignals, BotBrowserError> {
            Ok(PageProtectionSignals {
                url: self.url.clone(),
                origin: NormalizedOrigin::parse(&self.url)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default(),
                title: "Search Console".to_string(),
                visible_text_excerpt: "URL Inspection".to_string(),
                has_password_input: false,
                has_otp_input: false,
                has_card_input: false,
                iframe_origins: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn test_browser_press_key_type_and_batch_propagate_enter_errors_and_capture_viewport() {
        let backend = Arc::new(MockKeyObservationBackend::new(
            "https://search.google.com/search-console",
        ));
        let tmp = tempfile::tempdir().unwrap();
        let reg = Arc::new(BrowserSessionRegistry::new());
        reg.set_origin_policy(OriginPolicyConfig {
            allowlist: vec!["search.google.com".to_string()],
            allow_loopback_dev: true,
            ..Default::default()
        });
        let backend_dyn: Arc<dyn BrowserSessionBackend> = backend.clone();
        reg.register_active_backend("tab-key", backend_dyn);
        let facts = Arc::new(HostFactsCollector::new("bsub_key", "tab-key"));
        let (tx, _rx) = mpsc::channel(32);

        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.session_id = "tab-key".to_string();
        ctx.browser_sessions = Some(Arc::clone(&reg));
        ctx.browser_host_facts = Some(Arc::clone(&facts));
        ctx.browser_subagent_session_id = Some("bsub_key".to_string());
        ctx.browser_subagent_tab_session_id = Some("tab-key".to_string());
        ctx.browser_parent_event_tx = Some(tx);

        // 1. browser_press_key with locator + modifiers calls press_key_with_options, captures
        //    viewport snapshot_v2, and emits no-op Enter warning + structured focus metadata.
        let res = execute_web_media_tool(
            "browser_press_key",
            json!({
                "key": "Enter",
                "ref_id": "el_7",
                "modifiers": ["Control"]
            }),
            &ctx,
        )
        .await;
        assert!(res.success, "expected ok press_key, got: {}", res.output);
        assert!(
            res.output.contains("produced no observable"),
            "expected no-op Enter warning in output: {}",
            res.output
        );
        assert!(
            res.output.contains("document_has_focus=false"),
            "expected focus telemetry in output: {}",
            res.output
        );
        let structured = res.structured.expect("structured result");
        assert_eq!(structured.get("url_changed"), Some(&json!(false)));
        assert_eq!(structured.get("dom_changed"), Some(&json!(false)));
        assert_eq!(structured.get("active_element_tag"), Some(&json!("body")));
        assert_eq!(structured.get("document_has_focus"), Some(&json!(false)));
        assert_eq!(structured.get("noop_submit"), Some(&json!(true)));
        {
            let calls = backend.press_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "Enter");
            assert_eq!(
                calls[0].1.as_ref().and_then(|l| l.ref_id.as_deref()),
                Some("el_7")
            );
            assert_eq!(calls[0].2, 2);
        }
        {
            let snap_opts = backend.snapshot_opts.lock().unwrap();
            assert!(!snap_opts.is_empty());
            assert_eq!(snap_opts[0].scope, bot_browser::SnapshotScope::Viewport);
        }

        // 2. browser_batch press_key forwards chord + locator via press_key_with_options.
        let batch_ok = execute_web_media_tool(
            "browser_batch",
            json!({
                "actions": [
                    { "action": "press_key", "key": "Shift+Enter", "ref_id": "el_2" }
                ]
            }),
            &ctx,
        )
        .await;
        assert!(batch_ok.success, "expected batch press_key ok: {}", batch_ok.output);
        {
            let calls = backend.press_calls.lock().unwrap();
            let last = calls.last().expect("recorded batch press_key");
            assert_eq!(last.0, "Enter");
            assert_eq!(
                last.1.as_ref().and_then(|l| l.ref_id.as_deref()),
                Some("el_2")
            );
            assert_eq!(last.2, 8);
        }

        // 3. When Enter dispatch fails, tool_browser_type (locator & no-locator + trailing '\n')
        //    and tool_browser_batch MUST propagate the error instead of silently swallowing it,
        //    and must pass `None` locator to Enter after `fill_locator` (avoiding redundant re-click).
        *backend.fail_enter.lock().unwrap() = true;

        let type_loc_err = execute_web_media_tool(
            "browser_type",
            json!({
                "ref_id": "el_1",
                "text": "https://example.com",
                "submit": true
            }),
            &ctx,
        )
        .await;
        assert!(
            !type_loc_err.success,
            "browser_type with locator must propagate Enter error"
        );
        assert!(type_loc_err.output.contains("simulated enter dispatch failure"));
        {
            let calls = backend.press_calls.lock().unwrap();
            let last = calls.last().expect("recorded Enter after fill_locator");
            assert_eq!(last.0, "Enter");
            assert!(
                last.1.is_none(),
                "browser_type submit must pass None locator to Enter after fill_locator"
            );
            assert_eq!(last.2, 0);
        }

        let type_focus_err = execute_web_media_tool(
            "browser_type",
            json!({ "text": "hi\n" }),
            &ctx,
        )
        .await;
        assert!(
            !type_focus_err.success,
            "browser_type without locator + trailing newline must propagate Enter error"
        );
        assert_eq!(
            backend.cleared_focused.load(Ordering::SeqCst),
            1,
            "no-locator browser_type must clear focused editable element before typing"
        );
        assert_eq!(
            *backend.char_keys.lock().unwrap(),
            vec!["h".to_string(), "i".to_string()]
        );

        let batch_err = execute_web_media_tool(
            "browser_batch",
            json!({
                "actions": [
                    { "action": "type", "ref_id": "el_1", "text": "abc", "submit": true }
                ]
            }),
            &ctx,
        )
        .await;
        assert!(
            batch_err.output.contains("simulated enter dispatch failure"),
            "browser_batch type(submit=true) must record Enter failure instead of swallowing it: {}",
            batch_err.output
        );
        {
            let calls = backend.press_calls.lock().unwrap();
            let last = calls.last().expect("recorded batch Enter after fill_locator");
            assert_eq!(last.0, "Enter");
            assert!(
                last.1.is_none(),
                "browser_batch type(submit=true) must pass None locator to Enter after fill_locator"
            );
            assert_eq!(last.2, 0);
        }
    }

    #[test]
    fn format_snapshot_renders_media_elements_and_unsupported_video_notice() {
        let snap = BrowserSnapshot {
            url: "https://gemini.google.com/app/test".to_string(),
            origin: "https://gemini.google.com".to_string(),
            title: "Gemini".to_string(),
            media_elements: vec![bot_browser::BrowserMediaElementInfo {
                ref_id: Some("el_9".to_string()),
                tag: "video".to_string(),
                src: "https://contribution.usercontent.google.com/download?token=secret123".to_string(),
                current_src: "https://contribution.usercontent.google.com/download?token=secret123"
                    .to_string(),
                ready_state: 0,
                network_state: 3,
                error_code: Some(4),
                error_message: Some("MEDIA_ERR_SRC_NOT_SUPPORTED".to_string()),
                paused: true,
                duration_secs: Some(12.5),
                video_width: 1280,
                video_height: 720,
                in_shadow_dom: true,
            }],
            unsupported_video: Some(bot_browser::BrowserUnsupportedVideoInfo {
                src: "https://contribution.usercontent.google.com/download?token=secret123"
                    .to_string(),
                page_url: "https://gemini.google.com/app/test".to_string(),
                codec_hint: "avc1.640028".to_string(),
                reason: "H.264/AAC codec unavailable in minimal CEF".to_string(),
            }),
            ..Default::default()
        };

        let rendered = format_snapshot_for_llm(&snap);
        assert!(rendered.contains("Media elements:"));
        assert!(rendered.contains("[el_9] <video> [shadow]"));
        assert!(rendered.contains("readyState=0 networkState=3 paused=true 1280x720"));
        assert!(rendered.contains("error_code=4"));
        assert!(rendered.contains("MEDIA_ERR_SRC_NOT_SUPPORTED"));
        assert!(rendered.contains("⚠️ Unsupported video detected on page:"));
        assert!(rendered.contains("codec=avc1.640028"));
        assert!(
            !rendered.contains("secret123"),
            "signed download tokens in media URLs must be redacted in snapshot text: {rendered}"
        );
    }

    #[test]
    fn browser_batch_step_locator_parses_nested_locator_objects_and_download_helpers_work() {
        let nested_click = json!({
            "action": "click",
            "locator": {
                "ref_id": "el_42",
                "aria_label": "Download video"
            }
        });
        let loc = parse_step_locator(&nested_click, true);
        assert_eq!(loc.ref_id.as_deref(), Some("el_42"));
        assert_eq!(loc.aria_label.as_deref(), Some("Download video"));

        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"project-build.zip\""),
            Some("project-build.zip".to_string())
        );
        assert_eq!(
            parse_content_disposition_filename("attachment; filename*=UTF-8''demo%20video.mp4"),
            Some("demo video.mp4".to_string())
        );

        assert!(looks_like_auth_redirect_or_html_wall(
            "https://contribution.usercontent.google.com/download?c=1",
            "https://accounts.google.com/ServiceLogin?continue=...",
            reqwest::StatusCode::OK,
            Some("text/html; charset=utf-8"),
            Some("video.mp4"),
        ));
        assert!(looks_like_auth_redirect_or_html_wall(
            "https://gemini.google.com/download/archive.zip",
            "https://gemini.google.com/download/archive.zip",
            reqwest::StatusCode::FORBIDDEN,
            Some("application/json"),
            None,
        ));
        assert!(!looks_like_auth_redirect_or_html_wall(
            "https://contribution.usercontent.google.com/download?c=1",
            "https://contribution.usercontent.google.com/download?c=1",
            reqwest::StatusCode::OK,
            Some("video/mp4"),
            Some("video.mp4"),
        ));
    }
}
