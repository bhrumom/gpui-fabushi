//! Offline HTML tag/attribute extraction, PWA icon selection, and visible-text sanitization
//! helpers for [`super::web_inspect`].

use std::collections::BTreeMap;

use url::Url;

use super::web_inspect::{
    WEB_INSPECT_MAX_RAW_SNIPPET_BYTES, WebsiteInspectionReport, WebsiteRenderArchitecture,
    WebsiteRenderSignals, contains_bidi_or_invisible_control,
};
use crate::atomic_io::truncate_utf8_bytes;

pub(super) fn resolve_safe_public_https_asset(base: &Url, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_bidi_or_invisible_control(trimmed) {
        return None;
    }
    let joined = base.join(trimmed).ok()?;
    let url_str = joined.to_string();
    if joined.scheme() != "https"
        || browser_policy::is_http_with_credentials(&url_str)
        || !browser_policy::is_public_http_url(&url_str)
    {
        return None;
    }
    Some(url_str)
}

pub(super) fn pwa_str(pwa: Option<&serde_json::Value>, key: &str) -> Option<String> {
    pwa?.get(key)?
        .as_str()
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty())
}

pub(super) fn select_best_pwa_icon(pwa: &serde_json::Value, base: &Url) -> Option<String> {
    let icons = pwa.get("icons")?.as_array()?;
    let mut best: Option<(u32, bool, String)> = None;
    for icon in icons {
        let Some(src) = icon.get("src").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(safe_url) = resolve_safe_public_https_asset(base, src) else {
            continue;
        };
        let mime = icon
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_preferred_fmt = mime.contains("png")
            || mime.contains("svg")
            || safe_url.to_ascii_lowercase().ends_with(".png")
            || safe_url.to_ascii_lowercase().ends_with(".svg");
        let max_dim = icon
            .get("sizes")
            .and_then(|v| v.as_str())
            .map(parse_max_icon_dimension)
            .unwrap_or(0);
        let rank_dim = if max_dim >= 180 { max_dim + 10_000 } else { max_dim };
        let replace = match &best {
            None => true,
            Some((b_dim, b_pref, _)) => (rank_dim, is_preferred_fmt) > (*b_dim, *b_pref),
        };
        if replace {
            best = Some((rank_dim, is_preferred_fmt, safe_url));
        }
    }
    best.map(|(_, _, url)| url)
}

fn parse_max_icon_dimension(sizes: &str) -> u32 {
    if sizes.eq_ignore_ascii_case("any") {
        return 512;
    }
    sizes
        .split_whitespace()
        .filter_map(|part| {
            let lower = part.to_ascii_lowercase();
            let (w, h) = lower.split_once('x')?;
            Some(w.parse::<u32>().ok()?.max(h.parse::<u32>().ok()?))
        })
        .max()
        .unwrap_or(0)
}

pub(super) fn lookup_header_ci<'a>(
    headers: &'a BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub(super) fn extract_csp_frame_ancestors(csp: &str) -> Option<String> {
    for directive in csp.split(';') {
        let trimmed = directive.trim();
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "frame-ancestors") {
            let val = sanitize_single_line(rest);
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

pub(super) fn iter_opening_tags(html: &str, tag_name: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("<{}", tag_name.to_ascii_lowercase());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&needle) {
        let start = pos + rel;
        let after_name = start + needle.len();
        let boundary_ok = lower
            .as_bytes()
            .get(after_name)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !boundary_ok {
            pos = after_name;
            continue;
        }
        let Some(end_rel) = lower[after_name..].find('>') else {
            break;
        };
        let end = after_name + end_rel + 1;
        out.push(html[start..end].to_string());
        pos = end;
    }
    out
}

pub(super) fn extract_tag_inner_text(html: &str, tag_name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{}", tag_name.to_ascii_lowercase());
    let close = format!("</{}", tag_name.to_ascii_lowercase());
    let start = lower.find(&open)?;
    let content_start = start + lower[start..].find('>')? + 1;
    let end_rel = lower[content_start..].find(&close)?;
    let raw = &html[content_start..content_start + end_rel];
    let decoded = decode_html_entities(raw);
    let cleaned = sanitize_single_line(&decoded);
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(super) fn extract_attr(tag: &str, attr_name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let target = attr_name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            let name_slice = &bytes[name_start..i];
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                let val_str = if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    i += 1;
                    let val_start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    let slice = &tag[val_start..i];
                    if i < bytes.len() {
                        i += 1;
                    }
                    slice
                } else {
                    let val_start = i;
                    while i < bytes.len()
                        && !bytes[i].is_ascii_whitespace()
                        && bytes[i] != b'>'
                        && bytes[i] != b'/'
                    {
                        i += 1;
                    }
                    &tag[val_start..i]
                };
                if name_slice.eq_ignore_ascii_case(target) {
                    return Some(val_str.trim().to_string());
                }
                continue;
            }
        }
        i += 1;
    }
    None
}

pub(super) fn extract_head_and_scripts_snippet(html: &str) -> (usize, Vec<String>, String) {
    let lower = html.to_ascii_lowercase();
    let mut snippet = String::new();
    if let Some(h_start) = lower.find("<head") {
        if let Some(h_end_rel) = lower[h_start..].find("</head>") {
            let head_chunk = &html[h_start..h_start + h_end_rel + "</head>".len()];
            snippet.push_str(truncate_utf8_bytes(head_chunk, 8 * 1024));
            snippet.push('\n');
        }
    }

    let mut inline_count = 0usize;
    let mut external_srcs = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<script") {
        let start = pos + rel;
        let Some(open_end_rel) = lower[start..].find('>') else {
            break;
        };
        let open_end = start + open_end_rel + 1;
        let open_tag = &html[start..open_end];
        let close_end = lower[open_end..]
            .find("</script>")
            .map(|c| open_end + c + "</script>".len())
            .unwrap_or(open_end);

        if let Some(src) = extract_attr(open_tag, "src") {
            if !src.is_empty() && external_srcs.len() < 64 {
                external_srcs.push(src);
            }
        } else {
            inline_count += 1;
        }
        if snippet.len() < WEB_INSPECT_MAX_RAW_SNIPPET_BYTES {
            let remaining = WEB_INSPECT_MAX_RAW_SNIPPET_BYTES - snippet.len();
            snippet.push_str(truncate_utf8_bytes(&html[start..close_end], remaining));
            snippet.push('\n');
        }
        pos = close_end;
    }

    append_spa_mount_and_noscript_markers(html, &lower, &mut snippet);

    let bounded = truncate_utf8_bytes(&snippet, WEB_INSPECT_MAX_RAW_SNIPPET_BYTES).to_string();
    (inline_count, external_srcs, bounded)
}

fn append_spa_mount_and_noscript_markers(html: &str, lower: &str, snippet: &mut String) {
    const SPA_MOUNT_PATTERNS: &[&str] = &[
        "id=\"root\"",
        "id='root'",
        "id=\"app\"",
        "id='app'",
        "id=\"__next\"",
        "id='__next'",
        "id=\"__nuxt\"",
        "id='__nuxt'",
        "id=\"svelte\"",
        "id='svelte'",
        "id=\"___gatsby\"",
        "id='___gatsby'",
        "data-reactroot",
        "ng-version=",
        "ng-app",
    ];
    let snippet_lower = snippet.to_ascii_lowercase();
    let mut added_mounts = 0usize;
    for pat in SPA_MOUNT_PATTERNS {
        if added_mounts >= 4 || snippet.len() >= WEB_INSPECT_MAX_RAW_SNIPPET_BYTES {
            break;
        }
        if snippet_lower.contains(pat) {
            continue;
        }
        if let Some(hit) = lower.find(pat) {
            if let Some(open_lt) = lower[..hit].rfind('<') {
                if let Some(close_rel) = lower[hit..].find('>') {
                    let tag_end = hit + close_rel + 1;
                    let tag = &html[open_lt..tag_end];
                    if tag.len() <= 512 && !snippet.contains(tag) {
                        let remaining = WEB_INSPECT_MAX_RAW_SNIPPET_BYTES.saturating_sub(snippet.len());
                        if remaining > 0 {
                            snippet.push_str(truncate_utf8_bytes(tag, remaining));
                            snippet.push('\n');
                            added_mounts += 1;
                        }
                    }
                }
            }
        }
    }

    if snippet.len() < WEB_INSPECT_MAX_RAW_SNIPPET_BYTES && !snippet_lower.contains("<noscript") {
        if let Some(ns_start) = lower.find("<noscript") {
            if let Some(ns_close_rel) = lower[ns_start..].find("</noscript>") {
                let ns_end = ns_start + ns_close_rel + "</noscript>".len();
                let ns_chunk = truncate_utf8_bytes(&html[ns_start..ns_end], 512);
                let remaining = WEB_INSPECT_MAX_RAW_SNIPPET_BYTES.saturating_sub(snippet.len());
                if remaining > 0 {
                    snippet.push_str(truncate_utf8_bytes(ns_chunk, remaining));
                    snippet.push('\n');
                }
            }
        }
    }
}

pub(super) fn extract_visible_text_excerpt(html: &str, max_bytes: usize) -> String {
    let lower = html.to_ascii_lowercase();
    let mut stripped = String::with_capacity(html.len().min(max_bytes * 2));
    let mut pos = 0usize;
    let bytes = html.as_bytes();
    while pos < html.len() {
        if bytes[pos] == b'<' {
            let rest_lower = &lower[pos..];
            if rest_lower.starts_with("<script") {
                pos = lower[pos..]
                    .find("</script>")
                    .map(|i| pos + i + "</script>".len())
                    .unwrap_or(html.len());
                stripped.push(' ');
                continue;
            }
            if rest_lower.starts_with("<style") {
                pos = lower[pos..]
                    .find("</style>")
                    .map(|i| pos + i + "</style>".len())
                    .unwrap_or(html.len());
                stripped.push(' ');
                continue;
            }
            if rest_lower.starts_with("<noscript") {
                pos = lower[pos..]
                    .find("</noscript>")
                    .map(|i| pos + i + "</noscript>".len())
                    .unwrap_or(html.len());
                stripped.push(' ');
                continue;
            }
            if let Some(gt) = html[pos..].find('>') {
                pos += gt + 1;
                stripped.push(' ');
                continue;
            }
            break;
        }
        let next_lt = html[pos..].find('<').map(|i| pos + i).unwrap_or(html.len());
        stripped.push_str(&html[pos..next_lt]);
        pos = next_lt;
        if stripped.len() >= max_bytes * 3 {
            break;
        }
    }
    let decoded = decode_html_entities(&stripped);
    let collapsed = sanitize_single_line(&decoded);
    truncate_utf8_bytes(&collapsed, max_bytes).to_string()
}

pub(super) fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

pub(super) fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if browser_policy::is_bidi_control(ch)
            || matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2060}'..='\u{2064}')
        {
            continue;
        }
        if ch.is_whitespace() || ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

pub(super) fn sanitize_theme_color(raw: &str) -> Option<String> {
    let cleaned = raw.trim();
    if cleaned.is_empty() || cleaned.len() > 32 {
        return None;
    }
    if cleaned
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'#' | b'(' | b')' | b',' | b' ' | b'%' | b'.'))
    {
        Some(cleaned.to_string())
    } else {
        None
    }
}

pub(super) fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        input.to_string()
    } else {
        input.chars().take(max_chars).collect()
    }
}

pub(super) fn analyze_report_render_signals(
    report: &WebsiteInspectionReport,
) -> WebsiteRenderSignals {
    let snippet = &report.raw_head_and_scripts_snippet;
    let snippet_lower = snippet.to_ascii_lowercase();
    let text_lower = report.text_excerpt.to_ascii_lowercase();
    let title_lower = report.title.to_ascii_lowercase();
    let visible_text_chars = report
        .text_excerpt
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .count();

    let mut external_script_count = 0usize;
    let mut inline_script_count = 0usize;
    let mut module_script_count = 0usize;
    let mut has_hydration_data = false;

    for tag in iter_opening_tags(snippet, "script") {
        let script_type = extract_attr(&tag, "type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let script_id = extract_attr(&tag, "id")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if script_type == "module" {
            module_script_count += 1;
        }
        if matches!(
            script_type.as_str(),
            "application/ld+json" | "application/json"
        ) || matches!(script_id.as_str(), "__next_data__" | "__nuxt_data__")
        {
            has_hydration_data = true;
        }
        if extract_attr(&tag, "src").is_some_and(|s| !s.is_empty()) {
            external_script_count += 1;
        } else if !matches!(
            script_type.as_str(),
            "application/ld+json" | "application/json"
        ) {
            inline_script_count += 1;
        }
    }

    let mut stylesheet_count = 0usize;
    for tag in iter_opening_tags(snippet, "link") {
        let Some(rel) = extract_attr(&tag, "rel") else {
            continue;
        };
        let rel_lower = rel.to_ascii_lowercase();
        let tokens: Vec<&str> = rel_lower.split_whitespace().collect();
        if tokens.contains(&"stylesheet") {
            stylesheet_count += 1;
        }
        if tokens.contains(&"modulepreload") {
            module_script_count += 1;
        }
    }

    if !has_hydration_data {
        has_hydration_data = [
            "__next_data__",
            "__nuxt__",
            "__initial_state__",
            "__remixcontext",
            "window.__sveltekit",
        ]
        .iter()
        .any(|m| snippet_lower.contains(m));
    }

    let has_app_mount_root = [
        "id=\"root\"",
        "id='root'",
        "id=\"app\"",
        "id='app'",
        "id=\"__next\"",
        "id='__next'",
        "id=\"__nuxt\"",
        "id='__nuxt'",
        "id=\"svelte\"",
        "id='svelte'",
        "id=\"___gatsby\"",
        "id='___gatsby'",
        "data-reactroot",
        "ng-version=",
        "ng-app",
        "/_next/static/",
        "/_nuxt/",
        "/assets/index-",
        "/static/js/main.",
        "/static/js/bundle.",
    ]
    .iter()
    .any(|m| snippet_lower.contains(m));

    let has_noscript_js_notice = snippet_lower.contains("<noscript")
        && (snippet_lower.contains("javascript")
            || snippet_lower.contains("enable js")
            || snippet_lower.contains("启用"));

    let has_loading_shell_text = visible_text_chars < 600
        && [
            "loading",
            "加载中",
            "正在加载",
            "initializing",
            "please wait",
            "enable javascript",
        ]
        .iter()
        .any(|m| text_lower.contains(m));

    let combined_surface = format!("{title_lower} {text_lower}");
    let mut parked_indicators = Vec::new();
    // Explicit parking/marketplace vendor markers always indicate a parked page, even with JS landers.
    for marker in [
        "sedoparking",
        "hugedomains",
        "afternic",
        "godaddy.com/domainsearch",
        "dan.com/buy-domain",
        "bodis.com",
    ] {
        if combined_surface.contains(marker) || snippet_lower.contains(marker) {
            parked_indicators.push(marker.replace([' ', '/', '.'], "_"));
        }
    }
    // Strong sale/parked/default-server phrases trigger even when JS landers are present,
    // bounded by visible_text_chars < 600 so long articles mentioning domain sales don't false-positive.
    if visible_text_chars < 600 {
        for marker in [
            "this domain is for sale",
            "domain is for sale",
            "buy this domain",
            "this domain is parked",
            "domain parked",
            "welcome to nginx",
            "apache2 ubuntu default page",
            "apache2 debian default page",
        ] {
            if combined_surface.contains(marker) {
                parked_indicators.push(marker.replace(' ', "_"));
            }
        }
    }
    if external_script_count == 0 && module_script_count == 0 && visible_text_chars < 200 {
        for marker in [
            "404 not found",
            "page not found",
            "under construction",
            "coming soon",
            "it works!",
        ] {
            if combined_surface.contains(marker) {
                parked_indicators.push(marker.replace([' ', '!'], "_"));
            }
        }
    }

    let has_pwa_manifest = report.pwa_manifest_url.is_some();
    let viewport_responsive = report.embeddability.viewport_responsive;
    let desc_trimmed = report.description.trim();
    let is_generic_fallback_desc = desc_trimmed.starts_with("Third-party web application hosted at ");
    let has_og_meta = snippet_lower.contains("og:title")
        || snippet_lower.contains("og:description")
        || snippet_lower.contains("og:site_name");
    let has_rich_metadata = !report.title.trim().is_empty()
        && ((desc_trimmed.chars().count() >= 10 && !is_generic_fallback_desc)
            || has_og_meta
            || has_pwa_manifest);

    let has_spa_bundle = has_app_mount_root
        || module_script_count > 0
        || has_hydration_data
        || has_noscript_js_notice
        || (external_script_count > 0
            && (has_loading_shell_text || visible_text_chars < 240));

    let architecture = if !parked_indicators.is_empty() {
        WebsiteRenderArchitecture::ParkedOrPlaceholder
    } else if has_spa_bundle {
        WebsiteRenderArchitecture::SpaClientRendered
    } else if visible_text_chars < 16 {
        WebsiteRenderArchitecture::SparseUnbundled
    } else {
        WebsiteRenderArchitecture::StaticOrServerRendered
    };

    WebsiteRenderSignals {
        architecture,
        inline_script_count,
        external_script_count,
        module_script_count,
        stylesheet_count,
        visible_text_chars,
        has_app_mount_root,
        has_hydration_data,
        has_noscript_js_notice,
        has_loading_shell_text,
        has_pwa_manifest,
        viewport_responsive,
        has_rich_metadata,
        parked_indicators,
    }
}

