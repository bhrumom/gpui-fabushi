//! Pure-Rust charset detection (`GB18030`/`GBK`/`Big5`/`UTF-8`), HTML entity decoding,
//! HTML-to-Markdown extraction, and low-level zero-regex HTML scanning primitives.

use serde::{Deserialize, Serialize};

/// Structured output returned by [`html_to_markdown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedWebPage {
    pub title: String,
    pub markdown: String,
    pub links: Vec<(String, String)>,
}

/// Returns true when an HTTP `Content-Type` denotes plain or structured text that should
/// pass through without HTML tag stripping.
pub fn is_plain_text_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "text/plain"
            | "text/markdown"
            | "text/x-markdown"
            | "text/csv"
            | "text/tab-separated-values"
            | "application/json"
            | "application/ld+json"
            | "application/xml"
            | "text/xml"
    )
}

/// Decodes raw HTTP response bytes into UTF-8 `String` using:
/// 1. BOM detection (`UTF-8` / `UTF-16LE` / `UTF-16BE`),
/// 2. HTTP `Content-Type` header `charset=...`,
/// 3. HTML `<meta charset="...">` / `<meta http-equiv="Content-Type" content="...charset=...">`,
/// 4. Strict UTF-8 validation,
/// 5. `GB18030` heuristic fallback for undeclared CJK legacy pages (e.g. `gb2312`/`gbk`).
pub fn decode_response_bytes(bytes: &[u8], content_type: Option<&str>) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (cow, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return cow.into_owned();
    }

    let declared = content_type
        .and_then(extract_charset_from_content_type)
        .and_then(lookup_encoding_label)
        .or_else(|| {
            sniff_html_meta_charset(bytes)
                .as_deref()
                .and_then(lookup_encoding_label)
        });

    if let Some(enc) = declared {
        if enc == encoding_rs::UTF_8 {
            if let Ok(valid) = std::str::from_utf8(bytes) {
                return valid.to_string();
            }
        }
        let (cow, _) = enc.decode_without_bom_handling(bytes);
        return cow.into_owned();
    }

    if let Ok(valid) = std::str::from_utf8(bytes) {
        return valid.to_string();
    }

    let utf8_lossy = String::from_utf8_lossy(bytes);
    let (gb_cow, _) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
    let utf8_bad = utf8_lossy.chars().filter(|&c| c == '\u{FFFD}').count();
    let gb_bad = gb_cow.chars().filter(|&c| c == '\u{FFFD}').count();
    if gb_bad < utf8_bad {
        gb_cow.into_owned()
    } else {
        utf8_lossy.into_owned()
    }
}

fn lookup_encoding_label(label: &str) -> Option<&'static encoding_rs::Encoding> {
    let cleaned = label
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == ';')
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        return None;
    }
    if matches!(
        cleaned.as_str(),
        "gb2312" | "gbk" | "gb_2312" | "gb_2312-80" | "csgb2312" | "x-gbk" | "gb18030"
    ) {
        return Some(encoding_rs::GB18030);
    }
    encoding_rs::Encoding::for_label(cleaned.as_bytes())
}

fn extract_charset_from_content_type(ct: &str) -> Option<&str> {
    let lower = ct.to_ascii_lowercase();
    let pos = lower.find("charset=")?;
    let rest = ct[pos + "charset=".len()..].trim_start();
    let end = rest
        .find(|c: char| c == ';' || c.is_whitespace() || c == ',' || c == '>')
        .unwrap_or(rest.len());
    let token = rest[..end].trim_matches(|c: char| c == '"' || c == '\'');
    (!token.is_empty()).then_some(token)
}

fn sniff_html_meta_charset(bytes: &[u8]) -> Option<String> {
    let prefix_len = bytes.len().min(4096);
    let head: String = bytes[..prefix_len]
        .iter()
        .map(|&b| if b.is_ascii() { b as char } else { ' ' })
        .collect();
    let lower = head.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<meta") {
        let start = cursor + rel;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_inner = &head[start + 1..start + end_rel];
        if let Some(cs) = extract_attr(tag_inner, "charset") {
            let trimmed = cs.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(http_equiv) = extract_attr(tag_inner, "http-equiv") {
            if http_equiv.trim().eq_ignore_ascii_case("content-type") {
                if let Some(content) = extract_attr(tag_inner, "content") {
                    if let Some(cs) = extract_charset_from_content_type(&content) {
                        return Some(cs.to_string());
                    }
                }
            }
        }
        cursor = start + end_rel + 1;
    }
    None
}

/// Percent-encodes a query string value (`application/x-www-form-urlencoded`: spaces -> `+`).
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 2);
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Percent-encodes a URL path segment (spaces -> `%20`, preserves `/` when `keep_slash` is true).
pub(crate) fn percent_encode_path(input: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 2);
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(*b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && *b == b'/')
        {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Decodes `%XX` percent-encoded sequences into UTF-8 without altering literal `+`.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes numeric (`&#1234;`, `&#x50E7;`) and common named HTML entities.
pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let max_end = (i + 16).min(bytes.len());
            if let Some(rel_semi) = bytes[i + 1..max_end].iter().position(|&b| b == b';') {
                let entity = &s[i + 1..i + 1 + rel_semi];
                if let Some(decoded) = resolve_html_entity(entity) {
                    out.push_str(&decoded);
                    i += rel_semi + 2;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn resolve_html_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    let mapped = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" | "ensp" | "emsp" | "thinsp" => " ",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "ldquo" => "“",
        "rdquo" => "”",
        "lsquo" => "‘",
        "rsquo" => "’",
        "middot" => "·",
        "bull" => "•",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "laquo" => "«",
        "raquo" => "»",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "deg" => "°",
        "yen" => "¥",
        "euro" => "€",
        "pound" => "£",
        "cent" => "¢",
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Pure-Rust HTML-to-Markdown converter stripping script/style/head/comments while preserving
/// headings, lists, code blocks, links, and decoded numeric + named HTML entities.
pub fn html_to_markdown(html: &str, include_links: bool) -> ExtractedWebPage {
    let title = extract_tag_inner(html, "title")
        .map(|s| collapse_whitespace_trimmed(&decode_html_entities(s.trim())))
        .unwrap_or_default();

    let mut cleaned = strip_html_comments(html);
    cleaned = strip_tag_blocks(&cleaned, "script");
    cleaned = strip_tag_blocks(&cleaned, "style");
    cleaned = strip_tag_blocks(&cleaned, "noscript");
    cleaned = strip_tag_blocks(&cleaned, "svg");
    cleaned = strip_tag_blocks(&cleaned, "head");

    let mut out = String::with_capacity(cleaned.len() / 2);
    let mut links = Vec::new();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    let mut link_href: Option<String> = None;
    let mut link_text = String::new();
    let mut in_pre = false;

    while i < cleaned.len() {
        if bytes[i] == b'<' {
            if let Some(rel_end) = cleaned[i..].find('>') {
                let tag_raw = &cleaned[i + 1..i + rel_end];
                let tag_trim = tag_raw.trim();
                let is_close = tag_trim.starts_with('/');
                let tag_name = tag_trim
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();

                match (tag_name.as_str(), is_close) {
                    ("h1", false) => out.push_str("\n# "),
                    ("h2", false) => out.push_str("\n## "),
                    ("h3", false) => out.push_str("\n### "),
                    ("h4", false) => out.push_str("\n#### "),
                    ("h5", false) => out.push_str("\n##### "),
                    ("h6", false) => out.push_str("\n###### "),
                    (
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "section"
                        | "article" | "blockquote",
                        true,
                    ) => out.push('\n'),
                    ("p" | "div" | "br" | "tr", false) => out.push('\n'),
                    ("li", false) => out.push_str("\n- "),
                    ("pre", false) => {
                        in_pre = true;
                        out.push_str("\n```\n");
                    }
                    ("pre", true) => {
                        in_pre = false;
                        out.push_str("\n```\n");
                    }
                    ("code", false) | ("code", true) if !in_pre => out.push('`'),
                    ("strong" | "b", _) => out.push_str("**"),
                    ("em" | "i", _) => out.push('*'),
                    ("a", false) if include_links => {
                        link_href = extract_attr(tag_raw, "href").map(|h| decode_html_entities(&h));
                        link_text.clear();
                    }
                    ("a", true) if include_links => {
                        if let Some(href) = link_href.take() {
                            let label = collapse_whitespace_trimmed(link_text.trim());
                            if !label.is_empty() && !href.is_empty() {
                                links.push((label.clone(), href.clone()));
                                out.push_str(&format!("[{label}]({href})"));
                            } else {
                                out.push_str(&label);
                            }
                            link_text.clear();
                        }
                    }
                    _ => {}
                }
                i += rel_end + 1;
                continue;
            }
            // Bare `<` with no closing `>`: emit literally and advance so we never loop.
            if link_href.is_some() {
                link_text.push('<');
            } else {
                out.push('<');
            }
            i += 1;
            continue;
        }

        let next_tag = cleaned[i..]
            .find('<')
            .map(|p| i + p)
            .unwrap_or(cleaned.len());
        let chunk = decode_html_entities(&cleaned[i..next_tag]);
        if link_href.is_some() {
            link_text.push_str(&chunk);
        } else if in_pre {
            out.push_str(&chunk);
        } else {
            let collapsed = collapse_inline_whitespace(&chunk);
            if !collapsed.is_empty() {
                if !out.ends_with(['\n', ' ', '`', '*'])
                    && !collapsed.starts_with([' ', '.', ',', ':', ';', '!', '?'])
                {
                    out.push(' ');
                }
                out.push_str(&collapsed);
            }
        }
        i = next_tag;
    }

    ExtractedWebPage {
        title,
        markdown: normalize_markdown_newlines(&out),
        links,
    }
}

pub(crate) fn is_cjk_ideograph(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

pub(crate) fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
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
    collapse_whitespace_trimmed(&decode_html_entities(&out))
}

pub(crate) fn attr_has_class_token(tag_raw: &str, expected: &str) -> bool {
    extract_attr(tag_raw, "class").is_some_and(|classes| {
        classes
            .split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case(expected))
    })
}

pub(crate) fn extract_first_class_element_text(slice: &str, class_token: &str) -> Option<String> {
    let lower = slice.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find('<') {
        let start = cursor + rel;
        let Some(tag_end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_end = start + tag_end_rel;
        let tag_raw = &slice[start + 1..tag_end];
        if !tag_raw.trim_start().starts_with('/') && attr_has_class_token(tag_raw, class_token) {
            let tag_name = tag_raw
                .trim_start()
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if !tag_name.is_empty() {
                let close = format!("</{tag_name}>");
                if let Some(close_rel) = lower[tag_end + 1..].find(&close) {
                    let raw_inner = &slice[tag_end + 1..tag_end + 1 + close_rel];
                    let text = strip_html_tags(raw_inner);
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
        }
        cursor = tag_end + 1;
    }
    None
}

fn is_tag_name_boundary(bytes: &[u8], pos: usize) -> bool {
    pos >= bytes.len() || matches!(bytes[pos], b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
}

pub(crate) fn extract_first_anchor(slice: &str) -> Option<(String, String)> {
    let lower = slice.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut scan = 0usize;
    while let Some(rel) = lower[scan..].find("<a") {
        let a_start = scan + rel;
        let after = a_start + 2;
        if !is_tag_name_boundary(lower_bytes, after) {
            scan = after;
            continue;
        }
        let tag_end = a_start + lower[a_start..].find('>')?;
        let close_pos = tag_end + 1 + lower[tag_end + 1..].find("</a>")?;
        if let Some(href) = extract_attr(&slice[a_start + 1..tag_end], "href") {
            let title = strip_html_tags(&slice[tag_end + 1..close_pos]);
            return Some((href, title));
        }
        scan = close_pos + 4;
    }
    None
}

pub(crate) fn extract_first_paragraph_text(slice: &str) -> Option<String> {
    let lower = slice.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<p") {
        let start = cursor + rel;
        let after_p = start + 2;
        if after_p < lower.len()
            && !matches!(lower.as_bytes()[after_p], b'>' | b' ' | b'\t' | b'\n' | b'\r')
        {
            cursor = after_p;
            continue;
        }
        let Some(tag_end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_end = start + tag_end_rel;
        let Some(close_rel) = lower[tag_end + 1..].find("</p>") else {
            break;
        };
        let text = strip_html_tags(&slice[tag_end + 1..tag_end + 1 + close_rel]);
        if !text.is_empty() {
            return Some(text);
        }
        cursor = tag_end + 1 + close_rel + 4;
    }
    None
}

pub(crate) fn extract_attr(tag_raw: &str, attr: &str) -> Option<String> {
    let lower = tag_raw.to_ascii_lowercase();
    let needle = format!("{attr}=");
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(&needle) {
        let pos = search_from + rel;
        if pos > 0 {
            let prev = lower.as_bytes()[pos - 1];
            if prev.is_ascii_alphanumeric() || prev == b'-' || prev == b'_' {
                search_from = pos + needle.len();
                continue;
            }
        }
        let rest = tag_raw[pos + needle.len()..].trim_start();
        if let Some(stripped) = rest.strip_prefix('"') {
            return stripped.split('"').next().map(ToString::to_string);
        } else if let Some(stripped) = rest.strip_prefix('\'') {
            return stripped.split('\'').next().map(ToString::to_string);
        } else {
            return rest.split_whitespace().next().map(ToString::to_string);
        }
    }
    None
}

fn extract_tag_inner(html: &str, tag: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut scan = 0usize;
    while let Some(rel) = lower[scan..].find(&open) {
        let start = scan + rel;
        let after = start + open.len();
        if !is_tag_name_boundary(lower_bytes, after) {
            scan = after;
            continue;
        }
        let after_open = html[after..].find('>')? + after + 1;
        let end = lower[after_open..].find(&close)? + after_open;
        return Some(html[after_open..end].to_string());
    }
    None
}

fn strip_html_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut idx = 0usize;
    while idx < html.len() {
        if let Some(rel) = html[idx..].find("<!--") {
            let start = idx + rel;
            out.push_str(&html[idx..start]);
            if let Some(end_rel) = html[start + 4..].find("-->") {
                idx = start + 4 + end_rel + 3;
            } else {
                break;
            }
        } else {
            out.push_str(&html[idx..]);
            break;
        }
    }
    out
}

fn strip_tag_blocks(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(html.len());
    let mut idx = 0usize;
    let mut scan = 0usize;
    while scan < html.len() {
        let Some(rel) = lower[scan..].find(&open) else {
            out.push_str(&html[idx..]);
            return out;
        };
        let start = scan + rel;
        let after = start + open.len();
        if !is_tag_name_boundary(lower_bytes, after) {
            scan = after;
            continue;
        }
        out.push_str(&html[idx..start]);
        if let Some(tag_end_rel) = lower[after..].find('>') {
            let tag_end = after + tag_end_rel;
            if tag_end > start && lower_bytes[tag_end - 1] == b'/' {
                idx = tag_end + 1;
                scan = idx;
                continue;
            }
        }
        if let Some(close_rel) = lower[after..].find(&close) {
            idx = after + close_rel + close.len();
            scan = idx;
        } else {
            return out;
        }
    }
    if idx < html.len() {
        out.push_str(&html[idx..]);
    }
    out
}

fn collapse_inline_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

pub(crate) fn collapse_whitespace_trimmed(s: &str) -> String {
    collapse_inline_whitespace(s).trim().to_string()
}

fn normalize_markdown_newlines(s: &str) -> String {
    let mut lines = Vec::new();
    let mut blank_run = 0usize;
    for line in s.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push(String::new());
            }
        } else {
            blank_run = 0;
            lines.push(trimmed.to_string());
        }
    }
    lines.join("\n").trim().to_string()
}
