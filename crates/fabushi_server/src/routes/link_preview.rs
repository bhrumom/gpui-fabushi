use crate::routes::{err_resp, parse_json_object};
use crate::security::ssrf::{build_ssrf_safe_http_client, validate_outbound_url};
use crate::server::{AppState, AuthBearer};
use axum::{
    Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 3;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/media/webpage-preview",
            post(webpage_preview_handler),
        )
        .route("/api/v1/iv/fetch", get(instant_view_fetch_handler))
}

struct FetchedHtml {
    final_url: Url,
    content_type: String,
    body: String,
}

async fn fetch_html_ssrf_safe(state: &AppState, raw_url: &str) -> Result<FetchedHtml, Response> {
    let mut current_url = raw_url.trim().to_string();
    if current_url.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_url",
            "url is required",
        ));
    }

    for hop in 0..=MAX_REDIRECT_HOPS {
        let validated = validate_outbound_url(&current_url, state.config.ssrf_allow_private_nets)
            .await
            .map_err(|reason| err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason))?;

        let client = build_ssrf_safe_http_client(
            &validated,
            Duration::from_secs(5),
            Duration::from_secs(10),
        )
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, "http_client_error", &e.to_string()))?;

        let mut resp = client
            .get(validated.url.clone())
            .header("User-Agent", "FabushiLinkPreview/2.2")
            .header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
            .send()
            .await
            .map_err(|e| {
                err_resp(
                    StatusCode::BAD_GATEWAY,
                    "upstream_fetch_failed",
                    &e.to_string(),
                )
            })?;

        let status = resp.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if hop >= MAX_REDIRECT_HOPS {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "too_many_redirects",
                    "Exceeded maximum redirect hops",
                ));
            }
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    err_resp(
                        StatusCode::BAD_GATEWAY,
                        "invalid_redirect",
                        "Redirect missing Location header",
                    )
                })?;
            let next_url = validated.url.join(loc).map_err(|e| {
                err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_url",
                    &e.to_string(),
                )
            })?;
            current_url = next_url.to_string();
            continue;
        }

        if !status.is_success() {
            return Err(err_resp(
                StatusCode::BAD_GATEWAY,
                "upstream_http_error",
                &format!("Target returned HTTP {}", status.as_u16()),
            ));
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("text/html")
            .to_string();

        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            err_resp(
                StatusCode::BAD_GATEWAY,
                "upstream_read_failed",
                &e.to_string(),
            )
        })? {
            let remaining = MAX_HTML_BYTES.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            let take = chunk.len().min(remaining);
            buf.extend_from_slice(&chunk[..take]);
            if buf.len() >= MAX_HTML_BYTES {
                break;
            }
        }

        let body = String::from_utf8_lossy(&buf).into_owned();
        return Ok(FetchedHtml {
            final_url: validated.url,
            content_type,
            body,
        });
    }

    Err(err_resp(
        StatusCode::BAD_REQUEST,
        "too_many_redirects",
        "Exceeded maximum redirect hops",
    ))
}

pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = input[i..].find(';') {
                let semi = i + semi_rel;
                let entity = &input[i + 1..semi];
                let decoded = match entity {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" | "#39" | "#x27" | "#X27" => Some("'".to_string()),
                    "nbsp" => Some(" ".to_string()),
                    "mdash" => Some("\u{2014}".to_string()),
                    "ndash" => Some("\u{2013}".to_string()),
                    "hellip" => Some("\u{2026}".to_string()),
                    s if s.starts_with("#x") || s.starts_with("#X") => {
                        u32::from_str_radix(&s[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    }
                    s if s.starts_with('#') => s[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string()),
                    _ => None,
                };
                if let Some(rep) = decoded {
                    out.push_str(&rep);
                    i = semi + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_tag_attrs(tag_inner: &str) -> HashMap<String, String> {
    let mut attrs = HashMap::new();
    let mut rest = tag_inner.trim();
    // Skip tag name
    if let Some(ws) = rest.find(|c: char| c.is_whitespace() || c == '/') {
        rest = &rest[ws..];
    } else {
        return attrs;
    }
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = rest[key_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val = if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let slice = &rest[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                slice.to_string()
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                rest[v_start..i].to_string()
            };
            if !key.is_empty() {
                attrs.insert(key, decode_html_entities(&val));
            }
        }
    }
    attrs
}

pub fn strip_tag_blocks(html: &str, tag_names: &[&str]) -> String {
    let mut current = html.to_string();
    for tag in tag_names {
        let open_pat = format!("<{tag}");
        let close_pat = format!("</{tag}");
        let mut search_from = 0usize;
        while search_from < current.len() {
            let lower = current.to_ascii_lowercase();
            let Some(rel_start) = lower[search_from..].find(&open_pat) else {
                break;
            };
            let start = search_from + rel_start;
            let after_tag = start + open_pat.len();
            if after_tag < lower.len() {
                let next = lower.as_bytes()[after_tag];
                if !matches!(next, b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/') {
                    search_from = after_tag;
                    continue;
                }
            }
            let mut close_search = after_tag;
            let mut found_end: Option<usize> = None;
            while close_search < lower.len() {
                let Some(close_rel) = lower[close_search..].find(&close_pat) else {
                    break;
                };
                let close_start = close_search + close_rel;
                let after_close = close_start + close_pat.len();
                if after_close < lower.len()
                    && !matches!(
                        lower.as_bytes()[after_close],
                        b' ' | b'\t' | b'\n' | b'\r' | b'>'
                    )
                {
                    close_search = after_close;
                    continue;
                }
                if let Some(gt_rel) = lower[after_close..].find('>') {
                    found_end = Some(after_close + gt_rel + 1);
                }
                break;
            }
            if let Some(end) = found_end {
                current.replace_range(start..end, " ");
                search_from = start + 1;
                continue;
            }
            if let Some(gt_rel) = lower[start..].find('>') {
                current.replace_range(start..start + gt_rel + 1, " ");
                search_from = start + 1;
            } else {
                break;
            }
        }
    }
    current
}

fn strip_html_tags(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut in_tag = false;
    for ch in fragment.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_whitespace(&decode_html_entities(&out))
}

fn extract_tag_inner<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find(&open_pat) {
        let pos = search_from + rel;
        let after = pos + open_pat.len();
        if after < lower.len()
            && !matches!(lower.as_bytes()[after], b' ' | b'\t' | b'\n' | b'\r' | b'>')
        {
            search_from = after;
            continue;
        }
        let gt_rel = lower[pos..].find('>')?;
        let content_start = pos + gt_rel + 1;
        let close_rel = lower[content_start..].find(&close_pat)?;
        return Some(&html[content_start..content_start + close_rel]);
    }
    None
}

struct OpenGraphMeta {
    title: Option<String>,
    description: Option<String>,
    image_url: Option<String>,
    site_name: Option<String>,
    media_type: Option<String>,
    author: Option<String>,
    canonical_url: Option<String>,
}

fn extract_open_graph(html: &str, base_url: &Url) -> OpenGraphMeta {
    let mut og_title = None;
    let mut tw_title = None;
    let mut og_desc = None;
    let mut meta_desc = None;
    let mut og_image = None;
    let mut tw_image = None;
    let mut site_name = None;
    let mut media_type = None;
    let mut author = None;
    let mut canonical_url = None;

    let mut idx = 0;
    while let Some(lt_rel) = html[idx..].find('<') {
        let start = idx + lt_rel;
        let Some(gt_rel) = html[start..].find('>') else {
            break;
        };
        let end = start + gt_rel;
        let inner = &html[start + 1..end];
        let trimmed = inner.trim();
        let lower_head = trimmed.to_ascii_lowercase();
        if lower_head.starts_with("meta ")
            || lower_head.starts_with("meta\t")
            || lower_head.starts_with("meta\n")
        {
            let attrs = parse_tag_attrs(trimmed);
            let prop = attrs
                .get("property")
                .or_else(|| attrs.get("name"))
                .map(|s| s.to_ascii_lowercase());
            let content = attrs
                .get("content")
                .map(|s| collapse_whitespace(s))
                .filter(|s| !s.is_empty());
            if let (Some(p), Some(c)) = (prop, content) {
                match p.as_str() {
                    "og:title" if og_title.is_none() => og_title = Some(c),
                    "twitter:title" if tw_title.is_none() => tw_title = Some(c),
                    "og:description" if og_desc.is_none() => og_desc = Some(c),
                    "description" | "twitter:description" if meta_desc.is_none() => {
                        meta_desc = Some(c)
                    }
                    "og:image" if og_image.is_none() => og_image = Some(c),
                    "twitter:image" if tw_image.is_none() => tw_image = Some(c),
                    "og:site_name" if site_name.is_none() => site_name = Some(c),
                    "og:type" if media_type.is_none() => media_type = Some(c),
                    "og:url" if canonical_url.is_none() => canonical_url = Some(c),
                    "author" | "article:author" if author.is_none() => author = Some(c),
                    _ => {}
                }
            }
        } else if lower_head.starts_with("link ") {
            let attrs = parse_tag_attrs(trimmed);
            if attrs
                .get("rel")
                .is_some_and(|r| r.eq_ignore_ascii_case("canonical"))
            {
                if let Some(href) = attrs.get("href").filter(|s| !s.trim().is_empty()) {
                    if canonical_url.is_none() {
                        canonical_url = Some(href.trim().to_string());
                    }
                }
            }
        }
        idx = end + 1;
    }

    let html_title = extract_tag_inner(html, "title")
        .map(strip_html_tags)
        .filter(|s| !s.is_empty());
    let resolve_rel = |raw: String| -> String {
        base_url
            .join(raw.trim())
            .map(|u| u.to_string())
            .unwrap_or(raw)
    };

    OpenGraphMeta {
        title: og_title.or(tw_title).or(html_title),
        description: og_desc.or(meta_desc),
        image_url: og_image.or(tw_image).map(resolve_rel),
        site_name: site_name.or_else(|| base_url.host_str().map(str::to_string)),
        media_type,
        author,
        canonical_url: canonical_url.map(resolve_rel),
    }
}

fn extract_instant_view_blocks(html: &str, base_url: &Url) -> (Vec<Value>, String) {
    let cleaned = strip_tag_blocks(
        html,
        &[
            "script", "style", "noscript", "svg", "nav", "footer", "aside",
        ],
    );
    let scoped = extract_tag_inner(&cleaned, "article")
        .or_else(|| extract_tag_inner(&cleaned, "main"))
        .or_else(|| extract_tag_inner(&cleaned, "body"))
        .unwrap_or(&cleaned);

    let lower = scoped.to_ascii_lowercase();
    let mut blocks: Vec<Value> = Vec::new();
    let mut md_parts: Vec<String> = Vec::new();
    let mut pos = 0usize;

    while let Some(lt_rel) = lower[pos..].find('<') {
        let start = pos + lt_rel;
        let Some(gt_rel) = lower[start..].find('>') else {
            break;
        };
        let open_end = start + gt_rel + 1;
        let tag_header = scoped[start + 1..start + gt_rel].trim();
        let tag_name = tag_header
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();

        match tag_name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let close = format!("</{tag_name}>");
                if let Some(c_rel) = lower[open_end..].find(&close) {
                    let text = strip_html_tags(&scoped[open_end..open_end + c_rel]);
                    if !text.is_empty() {
                        let level: u8 = tag_name.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
                        let hashes = "#".repeat(level as usize);
                        md_parts.push(format!("{hashes} {text}"));
                        blocks.push(json!({ "kind": "heading", "type": "heading", "level": level, "text": text }));
                    }
                    pos = open_end + c_rel + close.len();
                    continue;
                }
            }
            "p" => {
                if let Some(c_rel) = lower[open_end..].find("</p>") {
                    let text = strip_html_tags(&scoped[open_end..open_end + c_rel]);
                    if !text.is_empty() {
                        md_parts.push(text.clone());
                        blocks.push(
                            json!({ "kind": "paragraph", "type": "paragraph", "text": text }),
                        );
                    }
                    pos = open_end + c_rel + 4;
                    continue;
                }
            }
            "blockquote" => {
                if let Some(c_rel) = lower[open_end..].find("</blockquote>") {
                    let text = strip_html_tags(&scoped[open_end..open_end + c_rel]);
                    if !text.is_empty() {
                        md_parts.push(format!("> {text}"));
                        blocks.push(
                            json!({ "kind": "blockquote", "type": "blockquote", "text": text }),
                        );
                    }
                    pos = open_end + c_rel + 13;
                    continue;
                }
            }
            "pre" => {
                if let Some(c_rel) = lower[open_end..].find("</pre>") {
                    let raw_inner = &scoped[open_end..open_end + c_rel];
                    let text = decode_html_entities(&strip_html_tags(raw_inner));
                    if !text.is_empty() {
                        md_parts.push(format!("```\n{text}\n```"));
                        blocks.push(json!({ "kind": "code", "type": "code", "language": Value::Null, "text": text }));
                    }
                    pos = open_end + c_rel + 6;
                    continue;
                }
            }
            "ul" | "ol" => {
                let close = format!("</{tag_name}>");
                if let Some(c_rel) = lower[open_end..].find(&close) {
                    let list_html = &scoped[open_end..open_end + c_rel];
                    let list_lower = list_html.to_ascii_lowercase();
                    let mut items = Vec::new();
                    let mut lpos = 0;
                    while let Some(li_rel) = list_lower[lpos..].find("<li") {
                        let li_start = lpos + li_rel;
                        let Some(li_gt) = list_lower[li_start..].find('>') else {
                            break;
                        };
                        let li_body_start = li_start + li_gt + 1;
                        let li_end = list_lower[li_body_start..]
                            .find("</li>")
                            .map(|r| li_body_start + r)
                            .unwrap_or(list_html.len());
                        let item_text = strip_html_tags(&list_html[li_body_start..li_end]);
                        if !item_text.is_empty() {
                            items.push(item_text);
                        }
                        lpos = (li_end + 5).min(list_html.len());
                    }
                    if !items.is_empty() {
                        let ordered = tag_name == "ol";
                        let md_lines: Vec<String> = items
                            .iter()
                            .enumerate()
                            .map(|(i, it)| {
                                if ordered {
                                    format!("{}. {it}", i + 1)
                                } else {
                                    format!("- {it}")
                                }
                            })
                            .collect();
                        md_parts.push(md_lines.join("\n"));
                        blocks.push(json!({ "kind": "list", "type": "list", "ordered": ordered, "items": items }));
                    }
                    pos = open_end + c_rel + close.len();
                    continue;
                }
            }
            "table" => {
                if let Some(c_rel) = lower[open_end..].find("</table>") {
                    let tbl_html = &scoped[open_end..open_end + c_rel];
                    let tbl_lower = tbl_html.to_ascii_lowercase();
                    let mut rows: Vec<Vec<String>> = Vec::new();
                    let mut rpos = 0;
                    while let Some(tr_rel) = tbl_lower[rpos..].find("<tr") {
                        let tr_start = rpos + tr_rel;
                        let Some(tr_gt) = tbl_lower[tr_start..].find('>') else {
                            break;
                        };
                        let tr_body = tr_start + tr_gt + 1;
                        let tr_end = tbl_lower[tr_body..]
                            .find("</tr>")
                            .map(|r| tr_body + r)
                            .unwrap_or(tbl_html.len());
                        let row_slice = &tbl_html[tr_body..tr_end];
                        let row_lower = row_slice.to_ascii_lowercase();
                        let mut cells = Vec::new();
                        let mut cpos = 0;
                        while let Some(cell_rel) = row_lower[cpos..]
                            .find("<td")
                            .or_else(|| row_lower[cpos..].find("<th"))
                        {
                            let c_start = cpos + cell_rel;
                            let Some(c_gt) = row_lower[c_start..].find('>') else {
                                break;
                            };
                            let c_body = c_start + c_gt + 1;
                            let c_end = row_lower[c_body..]
                                .find("</td>")
                                .or_else(|| row_lower[c_body..].find("</th>"))
                                .map(|r| c_body + r)
                                .unwrap_or(row_slice.len());
                            cells.push(strip_html_tags(&row_slice[c_body..c_end]));
                            cpos = (c_end + 5).min(row_slice.len());
                        }
                        if !cells.is_empty() {
                            rows.push(cells);
                        }
                        rpos = (tr_end + 5).min(tbl_html.len());
                    }
                    if !rows.is_empty() {
                        let md = rows
                            .iter()
                            .map(|r| format!("| {} |", r.join(" | ")))
                            .collect::<Vec<_>>()
                            .join("\n");
                        md_parts.push(md);
                        blocks.push(json!({ "kind": "table", "type": "table", "rows": rows }));
                    }
                    pos = open_end + c_rel + 8;
                    continue;
                }
            }
            "img" => {
                let attrs = parse_tag_attrs(tag_header);
                if let Some(src_raw) = attrs.get("src").map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    let src = base_url
                        .join(src_raw)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| src_raw.to_string());
                    let alt = attrs.get("alt").cloned().unwrap_or_default();
                    md_parts.push(format!("![{alt}]({src})"));
                    blocks
                        .push(json!({ "kind": "image", "type": "image", "src": src, "alt": alt }));
                }
            }
            "hr" => {
                md_parts.push("---".to_string());
                blocks.push(json!({ "kind": "divider", "type": "divider" }));
            }
            _ => {}
        }
        pos = open_end;
    }

    if blocks.is_empty() {
        let fallback = strip_html_tags(scoped);
        if !fallback.is_empty() {
            let trimmed: String = fallback.chars().take(4096).collect();
            md_parts.push(trimmed.clone());
            blocks.push(json!({ "kind": "paragraph", "type": "paragraph", "text": trimmed }));
        }
    }

    (blocks, md_parts.join("\n\n"))
}

pub async fn webpage_preview_handler(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let raw_url = payload.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let fetched = match fetch_html_ssrf_safe(&state, raw_url).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let og = extract_open_graph(&fetched.body, &fetched.final_url);
    let (blocks, _) = extract_instant_view_blocks(&fetched.body, &fetched.final_url);
    let final_url_str = og
        .canonical_url
        .unwrap_or_else(|| fetched.final_url.to_string());
    let display_url = fetched
        .final_url
        .host_str()
        .map(|h| format!("{h}{}", fetched.final_url.path().trim_end_matches('/')))
        .unwrap_or_else(|| final_url_str.clone());
    (
        StatusCode::OK,
        Json(json!({
            "url": final_url_str,
            "display_url": display_url,
            "site_name": og.site_name,
            "title": og.title,
            "description": og.description,
            "image_url": og.image_url,
            "media_type": og.media_type.unwrap_or_else(|| if fetched.content_type.contains("html") { "article".into() } else { fetched.content_type }),
            "has_instant_view": !blocks.is_empty(),
        })),
    ).into_response()
}

pub async fn instant_view_fetch_handler(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw_url = q.get("url").map(String::as_str).unwrap_or("");
    let fetched = match fetch_html_ssrf_safe(&state, raw_url).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let og = extract_open_graph(&fetched.body, &fetched.final_url);
    let (blocks, markdown) = extract_instant_view_blocks(&fetched.body, &fetched.final_url);
    let final_url_str = og
        .canonical_url
        .unwrap_or_else(|| fetched.final_url.to_string());
    (
        StatusCode::OK,
        Json(json!({
            "url": final_url_str,
            "title": og.title.unwrap_or_else(|| final_url_str.clone()),
            "site_name": og.site_name,
            "author": og.author,
            "description": og.description,
            "cover_image": og.image_url,
            "blocks": blocks,
            "markdown": markdown,
        })),
    )
        .into_response()
}
