//! Pure proof parsers for cryptographic domain ownership verification
//! (`.well-known` txt/json, RFC 1035 DNS TXT + DoH JSON, and `<head>`-only HTML `<meta>`).

use std::future::Future;
use std::time::Duration;

use chrono::Utc;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, LOCATION};
use reqwest::{Method, Response, StatusCode};
use serde::Deserialize;
use subtle::ConstantTimeEq;

use super::domain_verify::{
    DOMAIN_VERIFY_DNS_SUBDOMAIN_PREFIX, DOMAIN_VERIFY_HTML_META_NAME,
    DOMAIN_VERIFY_MAX_DOH_JSON_BYTES, DOMAIN_VERIFY_MAX_HTML_META_BYTES,
    DOMAIN_VERIFY_MAX_HTML_SAME_HOST_REDIRECTS, DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES,
    DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES, DOMAIN_VERIFY_PROBE_TIMEOUT_SECS,
    DOMAIN_VERIFY_REVERIFY_INTERVAL_MS, DOMAIN_VERIFY_WELL_KNOWN_JSON_PATH,
    DOMAIN_VERIFY_WELL_KNOWN_TXT_PATH, DomainVerificationMethod, DomainVerificationProof,
    DomainVerifyError, WellKnownJsonMatch, canonicalize_verifiable_domain,
};
use crate::security::http_client::{SafeHttpClient, read_body_bounded};
use crate::security::policy::{SafeHttpConfig, SafeHttpPolicy};

const VERIFIER_USER_AGENT: &str = "FabushiDomainVerifier/1.0";
const DOH_ENDPOINTS: &[&str] = &[
    "https://cloudflare-dns.com/dns-query",
    "https://dns.google/resolve",
];

pub(crate) fn ct_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub(crate) fn extract_media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Pure verifier for `/.well-known/fabushi-site-verification.txt` (<= 4 KiB, rejects HTML catch-alls).
pub fn match_well_known_txt(
    body: &[u8],
    expected_token: &str,
    content_type: Option<&str>,
) -> Result<(), DomainVerifyError> {
    if body.len() > DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES {
        return Err(DomainVerifyError::ResponseTooLarge {
            max_bytes: DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES,
        });
    }
    if let Some(ct) = content_type.filter(|s| !s.trim().is_empty()) {
        if !matches!(
            extract_media_type(ct).as_str(),
            "text/plain" | "application/octet-stream" | ""
        ) {
            return Err(DomainVerifyError::ContentTypeRejected {
                content_type: ct.to_string(),
            });
        }
    }
    let text = std::str::from_utf8(body).map_err(|_| DomainVerifyError::TokenNotFound {
        method: DomainVerificationMethod::WellKnownFile,
        detail: "response body is not valid UTF-8".into(),
    })?;
    let cleaned = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lower = cleaned.trim_start().to_ascii_lowercase();
    if lower.starts_with("<!doctype")
        || lower.starts_with("<html")
        || lower.starts_with("<head")
        || lower.starts_with("<body")
        || lower.starts_with("<script")
        || lower.contains("<!doctype html")
        || lower.contains("<html")
    {
        return Err(DomainVerifyError::TokenNotFound {
            method: DomainVerificationMethod::WellKnownFile,
            detail: "rejected HTML/SPA catch-all response for .well-known text proof".into(),
        });
    }
    if cleaned
        .lines()
        .any(|line| ct_eq_str(line.trim(), expected_token.trim()))
    {
        return Ok(());
    }
    Err(DomainVerifyError::TokenNotFound {
        method: DomainVerificationMethod::WellKnownFile,
        detail: "expected verification token line not found".into(),
    })
}

#[derive(Debug, Deserialize)]
struct WellKnownJsonPayload {
    version: u32,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    tokens: Vec<String>,
    #[serde(default, alias = "authorizedPublishers")]
    authorized_publishers: Vec<i64>,
    #[serde(default, alias = "appOrigins")]
    app_origins: Vec<String>,
}

/// Pure verifier for `/.well-known/fabushi-site-verification.json` (<= 8 KiB, `version == 1`).
pub fn match_well_known_json(
    body: &[u8],
    expected_token: &str,
    content_type: Option<&str>,
) -> Result<WellKnownJsonMatch, DomainVerifyError> {
    if body.len() > DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES {
        return Err(DomainVerifyError::ResponseTooLarge {
            max_bytes: DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES,
        });
    }
    if let Some(ct) = content_type.filter(|s| !s.trim().is_empty()) {
        let media = extract_media_type(ct);
        let ok = !matches!(media.as_str(), "text/html" | "application/xhtml+xml")
            && (matches!(
                media.as_str(),
                "application/json" | "text/plain" | "application/octet-stream" | ""
            ) || media.ends_with("+json"));
        if !ok {
            return Err(DomainVerifyError::ContentTypeRejected {
                content_type: ct.to_string(),
            });
        }
    }
    let parsed: WellKnownJsonPayload = serde_json::from_slice(body).map_err(|e| {
        DomainVerifyError::TokenNotFound {
            method: DomainVerificationMethod::WellKnownJson,
            detail: format!("invalid verification JSON: {e}"),
        }
    })?;
    if parsed.version != 1 {
        return Err(DomainVerifyError::TokenNotFound {
            method: DomainVerificationMethod::WellKnownJson,
            detail: format!("unsupported version `{}` (expected 1)", parsed.version),
        });
    }
    let expected = expected_token.trim();
    let matched = parsed
        .token
        .as_deref()
        .is_some_and(|t| ct_eq_str(t.trim(), expected))
        || parsed.tokens.iter().any(|t| ct_eq_str(t.trim(), expected));
    if !matched {
        return Err(DomainVerifyError::TokenNotFound {
            method: DomainVerificationMethod::WellKnownJson,
            detail: "expected token not present in `token` or `tokens[]`".into(),
        });
    }
    Ok(WellKnownJsonMatch {
        authorized_publishers: parsed.authorized_publishers,
        app_origins: parsed.app_origins,
    })
}

/// Normalizes an RFC 1035 TXT record string, concatenating multi-chunk quoted segments.
pub fn normalize_dns_txt_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('"') {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\' {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            } else if ch == '"' {
                in_quotes = false;
            } else {
                out.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        }
    }
    out.trim().to_string()
}

/// Pure verifier for DNS TXT records (handles plain and RFC 1035 multi-chunk quoted TXT values).
pub fn match_dns_txt_records(
    records: &[String],
    expected_token: &str,
) -> Result<(), DomainVerifyError> {
    let expected = expected_token.trim();
    if records
        .iter()
        .any(|raw| ct_eq_str(normalize_dns_txt_value(raw).trim(), expected))
    {
        return Ok(());
    }
    Err(DomainVerifyError::TokenNotFound {
        method: DomainVerificationMethod::DnsTxt,
        detail: "matching TXT record not found".into(),
    })
}

/// Parses DNS-over-HTTPS JSON (`application/dns-json`) answers and extracts TXT (`type == 16`) strings.
pub fn parse_doh_txt_answer_json(body: &[u8]) -> Result<Vec<String>, DomainVerifyError> {
    if body.len() > DOMAIN_VERIFY_MAX_DOH_JSON_BYTES {
        return Err(DomainVerifyError::ResponseTooLarge {
            max_bytes: DOMAIN_VERIFY_MAX_DOH_JSON_BYTES,
        });
    }
    let val: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| DomainVerifyError::ProbeFailed(format!("invalid DoH JSON: {e}")))?;
    Ok(val
        .get("Answer")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|ans| ans.get("type").and_then(|v| v.as_u64()) == Some(16))
        .filter_map(|ans| {
            ans.get("data")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .collect())
}

/// Pure `<head>`-only HTML `<meta name="fabushi-site-verification" content="...">` verifier.
/// Strictly ignores comments, `<script>`, `<style>`, `<textarea>`, `<noscript>`, `<title>`, and `<body>`.
pub fn match_html_meta_head(html: &[u8], expected_token: &str) -> Result<(), DomainVerifyError> {
    if html.len() > DOMAIN_VERIFY_MAX_HTML_META_BYTES {
        return Err(DomainVerifyError::ResponseTooLarge {
            max_bytes: DOMAIN_VERIFY_MAX_HTML_META_BYTES,
        });
    }
    let text = String::from_utf8_lossy(html);
    let expected = expected_token.trim();
    let (mut i, mut in_head) = (0usize, false);

    while let Some(rel_lt) = text[i..].find('<') {
        i += rel_lt;
        if text[i..].starts_with("<!--") {
            let Some(end_rel) = text[i + 4..].find("-->") else {
                break;
            };
            i += 4 + end_rel + 3;
            continue;
        }
        let Some(tag_end) = find_html_tag_end(&text, i) else {
            break;
        };
        let trimmed_tag = text[i + 1..tag_end].trim();
        i = tag_end + 1;
        if trimmed_tag.is_empty() || trimmed_tag.starts_with('!') || trimmed_tag.starts_with('?') {
            continue;
        }
        let is_closing = trimmed_tag.starts_with('/');
        let name_slice = trimmed_tag.trim_start_matches('/').trim_start();
        let name_len = name_slice
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        if name_len == 0 {
            continue;
        }
        let tag_name = name_slice[..name_len].to_ascii_lowercase();
        let attr_str = &name_slice[name_len..];

        if !is_closing && tag_name == "head" {
            in_head = true;
            continue;
        }
        if (is_closing && tag_name == "head") || (!is_closing && tag_name == "body") {
            break;
        }
        if !is_closing
            && matches!(
                tag_name.as_str(),
                "script" | "style" | "textarea" | "noscript" | "title"
            )
            && !trimmed_tag.ends_with('/')
        {
            let Some(after) = skip_raw_text_element(&text, i, &tag_name) else {
                break;
            };
            i = after;
            continue;
        }
        if in_head && !is_closing && tag_name == "meta" {
            if let (Some(n), Some(c)) = parse_meta_name_and_content(attr_str) {
                if n.trim().eq_ignore_ascii_case(DOMAIN_VERIFY_HTML_META_NAME)
                    && ct_eq_str(c.trim(), expected)
                {
                    return Ok(());
                }
            }
        }
    }
    Err(DomainVerifyError::TokenNotFound {
        method: DomainVerificationMethod::HtmlMeta,
        detail: "matching <meta name=\"fabushi-site-verification\"> not found inside <head>".into(),
    })
}

fn find_html_tag_end(text: &str, start_lt: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(start_lt + 1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn skip_raw_text_element(text: &str, start: usize, tag_name: &str) -> Option<usize> {
    let needle = format!("</{tag_name}");
    let (h, n) = (text.as_bytes(), needle.as_bytes());
    let mut cursor = start;
    while cursor + n.len() <= h.len() {
        if h[cursor..cursor + n.len()].eq_ignore_ascii_case(n) {
            let after = cursor + n.len();
            if matches!(
                h.get(after).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            ) {
                return text[after..].find('>').map(|gt| after + gt + 1);
            }
            cursor = after;
        } else {
            cursor += 1;
        }
    }
    None
}

fn parse_meta_name_and_content(attrs: &str) -> (Option<String>, Option<String>) {
    let bytes = attrs.as_bytes();
    let (mut i, mut found_name, mut found_content) = (0usize, None, None);
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let attr_name = attrs[start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut attr_val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                attr_val = attrs[vs..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                attr_val = attrs[vs..i].to_string();
            }
        }
        if attr_name == "name" && found_name.is_none() {
            found_name = Some(attr_val);
        } else if attr_name == "content" && found_content.is_none() {
            found_content = Some(attr_val);
        }
    }
    (found_name, found_content)
}

async fn read_body_prefix(
    resp: &mut Response,
    max_bytes: usize,
) -> Result<Vec<u8>, DomainVerifyError> {
    let mut buf = Vec::with_capacity(max_bytes.min(16 * 1024));
    while buf.len() < max_bytes {
        let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| DomainVerifyError::ProbeFailed(e.to_string()))?
        else {
            break;
        };
        buf.extend_from_slice(&chunk[..(max_bytes - buf.len()).min(chunk.len())]);
    }
    Ok(buf)
}

async fn query_doh_txt_records(qname: &str) -> Result<Vec<String>, DomainVerifyError> {
    let client = SafeHttpClient::new(SafeHttpConfig {
        max_redirects: 0,
        timeout: Duration::from_secs(DOMAIN_VERIFY_PROBE_TIMEOUT_SECS),
        max_response_bytes: DOMAIN_VERIFY_MAX_DOH_JSON_BYTES,
        user_agent: VERIFIER_USER_AGENT.to_string(),
    })?;
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/dns-json"));
    let mut last_err = None;
    for base in DOH_ENDPOINTS {
        let url = format!("{base}?name={qname}&type=TXT");
        match client
            .send_once(
                Method::GET,
                &url,
                Some(headers.clone()),
                None,
                DOMAIN_VERIFY_MAX_DOH_JSON_BYTES,
            )
            .await
        {
            Ok(resp) if resp.status.is_success() => return parse_doh_txt_answer_json(&resp.body),
            Ok(resp) => {
                last_err = Some(DomainVerifyError::ProbeFailed(format!(
                    "DoH `{base}` HTTP {}",
                    resp.status.as_u16()
                )));
            }
            Err(err) => {
                last_err = Some(DomainVerifyError::ProbeFailed(format!(
                    "DoH `{base}`: {err}"
                )));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DomainVerifyError::ProbeFailed("no DoH endpoints".into())))
}

/// Live SSRF-hardened domain ownership verifier supporting `.well-known`, DNS TXT (DoH), and HTML `<meta>`.
pub async fn verify_domain_ownership_live(
    normalized_host: &str,
    challenge_id: &str,
    expected_token: &str,
    method: DomainVerificationMethod,
) -> Result<DomainVerificationProof, DomainVerifyError> {
    verify_domain_ownership_with_dns_lookup(
        normalized_host,
        challenge_id,
        expected_token,
        method,
        |qname| async move { query_doh_txt_records(&qname).await },
    )
    .await
}

/// Live verifier with injectable DNS TXT lookup closure for deterministic offline testing.
pub async fn verify_domain_ownership_with_dns_lookup<F, Fut>(
    normalized_host: &str,
    challenge_id: &str,
    expected_token: &str,
    method: DomainVerificationMethod,
    mut dns_lookup: F,
) -> Result<DomainVerificationProof, DomainVerifyError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Vec<String>, DomainVerifyError>>,
{
    let host = canonicalize_verifiable_domain(normalized_host)?;
    let policy = SafeHttpPolicy::new(SafeHttpConfig {
        max_redirects: 0,
        timeout: Duration::from_secs(DOMAIN_VERIFY_PROBE_TIMEOUT_SECS),
        max_response_bytes: DOMAIN_VERIFY_MAX_HTML_META_BYTES,
        user_agent: VERIFIER_USER_AGENT.to_string(),
    });
    let now_ms = Utc::now().timestamp_millis();
    let reverify_due_at_ms = now_ms.saturating_add(DOMAIN_VERIFY_REVERIFY_INTERVAL_MS);

    match method {
        DomainVerificationMethod::WellKnownFile | DomainVerificationMethod::WellKnownJson => {
            let (path, max_bytes) = if method == DomainVerificationMethod::WellKnownFile {
                (
                    DOMAIN_VERIFY_WELL_KNOWN_TXT_PATH,
                    DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES,
                )
            } else {
                (
                    DOMAIN_VERIFY_WELL_KNOWN_JSON_PATH,
                    DOMAIN_VERIFY_MAX_WELL_KNOWN_JSON_BYTES,
                )
            };
            let target = format!("https://{host}{path}");
            let endpoint = policy.validate_url_and_resolved_ips(&target).await?;
            let resolved_ips = endpoint
                .resolved_addrs
                .iter()
                .map(|a| a.ip().to_string())
                .collect();
            let mut resp = policy
                .build_pinned_no_redirect_client(&endpoint)?
                .get(endpoint.url.clone())
                .send()
                .await
                .map_err(|e| DomainVerifyError::ProbeFailed(e.to_string()))?;
            if resp.status().is_redirection() {
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("<missing>");
                return Err(DomainVerifyError::RedirectRejected {
                    from_host: host,
                    target: loc.to_string(),
                });
            }
            if resp.status() != StatusCode::OK {
                return Err(DomainVerifyError::ProbeFailed(format!(
                    "`{target}` returned HTTP {} (expected 200)",
                    resp.status().as_u16()
                )));
            }
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string);
            let body = read_body_bounded(&mut resp, max_bytes).await?;
            let authorized_publishers = if method == DomainVerificationMethod::WellKnownFile {
                match_well_known_txt(&body, expected_token, ct.as_deref())?;
                Vec::new()
            } else {
                match_well_known_json(&body, expected_token, ct.as_deref())?.authorized_publishers
            };
            Ok(DomainVerificationProof {
                method,
                normalized_host: host,
                challenge_id: challenge_id.to_string(),
                verified_at_ms: now_ms,
                reverify_due_at_ms,
                resolved_ips,
                probe_target: target,
                authorized_publishers,
            })
        }
        DomainVerificationMethod::DnsTxt => {
            let sub_qname = format!("{DOMAIN_VERIFY_DNS_SUBDOMAIN_PREFIX}{host}");
            let sub_records = dns_lookup(sub_qname.clone()).await?;
            let probe_target = if match_dns_txt_records(&sub_records, expected_token).is_ok() {
                sub_qname
            } else {
                let apex_records = dns_lookup(host.clone()).await?;
                match_dns_txt_records(&apex_records, expected_token)?;
                host.clone()
            };
            let resolved_ips = policy
                .validate_url_and_resolved_ips(&format!("https://{host}/"))
                .await
                .map(|ep| ep.resolved_addrs.iter().map(|a| a.ip().to_string()).collect())
                .unwrap_or_default();
            Ok(DomainVerificationProof {
                method,
                normalized_host: host,
                challenge_id: challenge_id.to_string(),
                verified_at_ms: now_ms,
                reverify_due_at_ms,
                resolved_ips,
                probe_target,
                authorized_publishers: Vec::new(),
            })
        }
        DomainVerificationMethod::HtmlMeta => {
            let (mut current_url, mut hops) = (format!("https://{host}/"), 0usize);
            loop {
                let endpoint = policy.validate_url_and_resolved_ips(&current_url).await?;
                if endpoint.url.scheme() != "https"
                    || endpoint.port != 443
                    || !endpoint.host.eq_ignore_ascii_case(&host)
                {
                    return Err(DomainVerifyError::RedirectRejected {
                        from_host: host,
                        target: current_url,
                    });
                }
                let resolved_ips = endpoint
                    .resolved_addrs
                    .iter()
                    .map(|a| a.ip().to_string())
                    .collect();
                let mut resp = policy
                    .build_pinned_no_redirect_client(&endpoint)?
                    .get(endpoint.url.clone())
                    .send()
                    .await
                    .map_err(|e| DomainVerifyError::ProbeFailed(e.to_string()))?;
                if resp.status().is_redirection() {
                    if hops >= DOMAIN_VERIFY_MAX_HTML_SAME_HOST_REDIRECTS {
                        return Err(DomainVerifyError::RedirectRejected {
                            from_host: host,
                            target: format!(
                                "exceeded {DOMAIN_VERIFY_MAX_HTML_SAME_HOST_REDIRECTS} redirects"
                            ),
                        });
                    }
                    let loc = resp
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| DomainVerifyError::RedirectRejected {
                            from_host: host.clone(),
                            target: "<missing>".into(),
                        })?;
                    let next = SafeHttpPolicy::resolve_and_validate_redirect(&endpoint.url, loc)?;
                    let next_host = next
                        .host_str()
                        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
                        .unwrap_or_default();
                    if next.scheme() != "https"
                        || next.port_or_known_default() != Some(443)
                        || next_host != host
                    {
                        return Err(DomainVerifyError::RedirectRejected {
                            from_host: host,
                            target: next.to_string(),
                        });
                    }
                    current_url = next.to_string();
                    hops += 1;
                    continue;
                }
                if resp.status() != StatusCode::OK {
                    return Err(DomainVerifyError::ProbeFailed(format!(
                        "`{current_url}` returned HTTP {} (expected 200)",
                        resp.status().as_u16()
                    )));
                }
                if let Some(ct) = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
                    if !matches!(
                        extract_media_type(ct).as_str(),
                        "text/html" | "application/xhtml+xml" | ""
                    ) {
                        return Err(DomainVerifyError::ContentTypeRejected {
                            content_type: ct.to_string(),
                        });
                    }
                }
                let prefix =
                    read_body_prefix(&mut resp, DOMAIN_VERIFY_MAX_HTML_META_BYTES).await?;
                match_html_meta_head(&prefix, expected_token)?;
                return Ok(DomainVerificationProof {
                    method,
                    normalized_host: host,
                    challenge_id: challenge_id.to_string(),
                    verified_at_ms: now_ms,
                    reverify_due_at_ms,
                    resolved_ips,
                    probe_target: current_url,
                    authorized_publishers: Vec::new(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::domain_verify::{DomainVerificationHmacKey, issue_domain_challenge};

    #[test]
    fn pure_parsers_validate_well_known_dns_txt_and_head_only_html_meta() {
        let key = DomainVerificationHmacKey::for_tests([0x5A; 32]);
        let chg = issue_domain_challenge(&key, 7, "sarvakosa.com", 1000).unwrap();
        let tok = &chg.token;

        // 1. .well-known txt (accepts plain text, rejects HTML SPA catch-all & oversized)
        let txt = format!("# Fabushi verification\n  {tok}  \n");
        assert!(match_well_known_txt(txt.as_bytes(), tok, Some("text/plain; charset=utf-8")).is_ok());
        assert!(match_well_known_txt(
            format!("<!doctype html><html><body>{tok}</body></html>").as_bytes(),
            tok,
            Some("text/plain"),
        )
        .is_err());
        assert!(match_well_known_txt(txt.as_bytes(), tok, Some("text/html")).is_err());
        assert!(matches!(
            match_well_known_txt(&vec![b'a'; DOMAIN_VERIFY_MAX_WELL_KNOWN_TXT_BYTES + 1], tok, None),
            Err(DomainVerifyError::ResponseTooLarge { .. })
        ));

        // 2. .well-known json
        let json_body = serde_json::json!({
            "version": 1,
            "tokens": [tok],
            "authorized_publishers": [7, 8],
            "app_origins": ["https://sarvakosa.com"]
        });
        let matched = match_well_known_json(
            json_body.to_string().as_bytes(),
            tok,
            Some("application/json"),
        )
        .expect("json match");
        assert_eq!(matched.authorized_publishers, vec![7, 8]);
        assert!(match_well_known_json(
            br#"{"version":2,"tokens":["x"]}"#,
            "x",
            Some("application/json"),
        )
        .is_err());

        // 3. DNS TXT multi-chunk RFC 1035 quoting & DoH JSON parser
        let (left, right) = tok.split_at(24);
        let chunked = format!("\"{left}\" \"{right}\"");
        assert!(match_dns_txt_records(&[chunked.clone()], tok).is_ok());
        let doh = serde_json::json!({ "Answer": [{ "type": 16, "data": chunked }] });
        let parsed = parse_doh_txt_answer_json(doh.to_string().as_bytes()).unwrap();
        assert!(match_dns_txt_records(&parsed, tok).is_ok());

        // 4. HTML <head> ONLY (accepts inside <head>, rejects comment/script/textarea/noscript/<body>)
        let valid_html = format!(
            "<!doctype html><html><head><title>App</title><meta name=\"fabushi-site-verification\" content=\"{tok}\"></head><body>hi</body></html>"
        );
        assert!(match_html_meta_head(valid_html.as_bytes(), tok).is_ok());

        for hijacked in [
            format!("<html><head><title>x</title></head><body><meta name=\"fabushi-site-verification\" content=\"{tok}\"></body></html>"),
            format!("<html><head><!-- <meta name=\"fabushi-site-verification\" content=\"{tok}\"> --></head><body></body></html>"),
            format!("<html><head><script>const x = '<meta name=\"fabushi-site-verification\" content=\"{tok}\">';</script></head><body></body></html>"),
            format!("<html><head><noscript><meta name=\"fabushi-site-verification\" content=\"{tok}\"></noscript></head><body></body></html>"),
            format!("<html><head><textarea><meta name=\"fabushi-site-verification\" content=\"{tok}\"></textarea></head><body></body></html>"),
            format!("<html><head><style>/* <meta name=\"fabushi-site-verification\" content=\"{tok}\"> */</style></head><body></body></html>"),
        ] {
            assert!(
                match_html_meta_head(hijacked.as_bytes(), tok).is_err(),
                "must reject spoofed HTML meta: {hijacked}"
            );
        }
    }
}
