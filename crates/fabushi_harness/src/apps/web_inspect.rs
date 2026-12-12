//! Track A Third-Party Website Inspector (`fabushi_harness::apps::web_inspect`).
//!
//! Safely normalizes public HTTPS URLs, probes websites via `SafeHttpClient`
//! (connect-time DNS SSRF pinning, per-hop redirect validation, 10s timeout,
//! bounded <=512 KiB HTML and <=64 KiB PWA `manifest.json`), extracts metadata
//! and embeddability facts, and builds a ready `HostedUrl` `FabushiAppManifestV1`.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use super::manifest::{
    AppAuthorSpec, AppCapabilitiesSpec, AppContributions, AppDistributionKind, AppEntrypointsSpec,
    AppNetworkPolicy, AppPlatform, AppSourceTrack, AppStoreListingSpec, AppTrustTier,
    FABUSHI_APP_SCHEMA_V1, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, HostedWebAppSpec,
    HostedWebBridgeMode, HostedWebEmbeddability, HostedWebOwnershipMode, validate_manifest,
};
use super::package::sha256_hex;
use super::web_inspect_html::{
    decode_html_entities, extract_attr, extract_csp_frame_ancestors,
    extract_head_and_scripts_snippet, extract_tag_inner_text, extract_visible_text_excerpt,
    iter_opening_tags, lookup_header_ci, pwa_str, resolve_safe_public_https_asset,
    sanitize_single_line, sanitize_theme_color, select_best_pwa_icon, truncate_chars,
};
use crate::atomic_io::truncate_utf8_bytes;
use crate::security::http_client::SafeHttpClient;
use crate::security::policy::{HttpPolicyError, SafeHttpConfig};

pub const WEB_INSPECT_TIMEOUT_SECS: u64 = 10;
pub const WEB_INSPECT_MAX_REDIRECTS: usize = 5;
pub const WEB_INSPECT_MAX_HTML_BYTES: usize = 512 * 1024;
pub const WEB_INSPECT_MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const WEB_INSPECT_MAX_TEXT_EXCERPT_BYTES: usize = 12 * 1024;
pub const WEB_INSPECT_MAX_RAW_SNIPPET_BYTES: usize = 16 * 1024;

const INSPECTOR_USER_AGENT: &str = "FabushiMiniAppInspector/1.0";

/// Errors produced during website URL normalization, probing, or HTML metadata extraction.
#[derive(Debug, Error)]
pub enum WebInspectError {
    #[error("website URL cannot be empty")]
    EmptyUrl,
    #[error("website URL contains forbidden BiDi or control characters")]
    ForbiddenCharacters,
    #[error("unsupported URL scheme `{scheme}`: only public `https://` websites are supported")]
    UnsupportedScheme { scheme: String },
    #[error("website URL must not contain embedded username or password credentials")]
    CredentialsForbidden,
    #[error("website URL `{url}` rejected by public network SSRF guard")]
    NotPublicUrl { url: String },
    #[error("invalid website URL `{url}`: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("website fetch failed: {0}")]
    Http(#[from] HttpPolicyError),
    #[error("website responded with non-HTTPS final URL `{url}`")]
    DowngradedToNonHttps { url: String },
    #[error("generated hosted manifest failed validation: {0}")]
    InvalidGeneratedManifest(String),
}

/// Normalized, SSRF-checked public HTTPS website URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedWebsiteUrl {
    pub normalized_url: String,
    pub canonical_origin: String,
    pub host: String,
}

/// Pure metadata extraction result from HTML + HTTP headers + optional PWA manifest JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedHtmlMetadata {
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pwa_manifest_url: Option<String>,
    pub embeddability: HostedWebEmbeddability,
    pub text_excerpt: String,
    pub raw_head_and_scripts_snippet: String,
    pub html_excerpt_sha256: String,
    pub inline_script_count: usize,
    #[serde(default)]
    pub external_script_srcs: Vec<String>,
}

/// Full Track A website inspection report, including a ready `HostedUrl` manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteInspectionReport {
    pub requested_url: String,
    pub normalized_url: String,
    pub final_url: String,
    pub final_origin: String,
    #[serde(default)]
    pub allowed_nav_origins: Vec<String>,
    pub http_status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pwa_manifest_url: Option<String>,
    pub embeddability: HostedWebEmbeddability,
    pub text_excerpt: String,
    pub raw_head_and_scripts_snippet: String,
    pub html_excerpt_sha256: String,
    pub suggested_app_id: String,
    pub suggested_slug: String,
    pub attribution_text: String,
    pub suggested_manifest: FabushiAppManifestV1,
}

/// Deterministic static-HTML rendering classification for a probed Track A `hostedUrl` website.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WebsiteRenderArchitecture {
    /// Client-side rendered SPA shell (React/Vue/Next/Nuxt/Vite/Angular etc.) with JS bundles.
    SpaClientRendered,
    /// Server-rendered or static HTML with populated visible text.
    StaticOrServerRendered,
    /// Minimal visible text and no client-side app bundle scripts (likely empty/broken page).
    SparseUnbundled,
    /// Explicit domain-parking, for-sale, or default server placeholder markers detected.
    ParkedOrPlaceholder,
}

impl WebsiteRenderArchitecture {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpaClientRendered => "spa_client_rendered",
            Self::StaticOrServerRendered => "static_or_ssr",
            Self::SparseUnbundled => "sparse_unbundled",
            Self::ParkedOrPlaceholder => "parked_or_placeholder",
        }
    }
}

/// Deterministic structural evidence extracted from a static HTTP [`WebsiteInspectionReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteRenderSignals {
    pub architecture: WebsiteRenderArchitecture,
    pub inline_script_count: usize,
    pub external_script_count: usize,
    pub module_script_count: usize,
    pub stylesheet_count: usize,
    pub visible_text_chars: usize,
    pub has_app_mount_root: bool,
    pub has_hydration_data: bool,
    pub has_noscript_js_notice: bool,
    pub has_loading_shell_text: bool,
    pub has_pwa_manifest: bool,
    pub viewport_responsive: bool,
    pub has_rich_metadata: bool,
    #[serde(default)]
    pub parked_indicators: Vec<String>,
}

impl WebsiteRenderSignals {
    /// Formats a compact, deterministic key=value fragment for `[PREFLIGHT_HOST_FACTS]`.
    pub fn host_facts_fragment(&self) -> String {
        let parked = if self.parked_indicators.is_empty() {
            "none".to_string()
        } else {
            self.parked_indicators.join(",")
        };
        format!(
            "render_architecture={} viewport_responsive={} visible_text_chars={} external_scripts={} module_scripts={} inline_scripts={} stylesheets={} app_root={} hydration_data={} noscript_js={} loading_shell_text={} pwa_manifest={} rich_metadata={} parked_signals={}",
            self.architecture.as_str(),
            self.viewport_responsive,
            self.visible_text_chars,
            self.external_script_count,
            self.module_script_count,
            self.inline_script_count,
            self.stylesheet_count,
            self.has_app_mount_root,
            self.has_hydration_data,
            self.has_noscript_js_notice,
            self.has_loading_shell_text,
            self.has_pwa_manifest,
            self.has_rich_metadata,
            parked,
        )
    }
}

/// Deterministically classifies static-HTML SPA/CSR vs SSR/static vs sparse/parked signals
/// from any [`WebsiteInspectionReport`] without modifying its wire/struct layout.
pub fn analyze_website_render_signals(report: &WebsiteInspectionReport) -> WebsiteRenderSignals {
    super::web_inspect_html::analyze_report_render_signals(report)
}

/// Returns `true` if `text` contains BiDi overrides, zero-width smuggling characters, or non-whitespace ASCII control chars.
pub fn contains_bidi_or_invisible_control(text: &str) -> bool {
    text.chars().any(|c| {
        browser_policy::is_bidi_control(c)
            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2060}'..='\u{2064}')
    })
}

/// Normalizes a user-supplied URL or bare domain (e.g. `sarvakosa.com` -> `https://sarvakosa.com/`)
/// while enforcing HTTPS-only, no credentials, no BiDi/control chars, and `browser_policy::is_public_http_url`.
pub fn normalize_public_https_url(raw: &str) -> Result<NormalizedWebsiteUrl, WebInspectError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WebInspectError::EmptyUrl);
    }
    if contains_bidi_or_invisible_control(trimmed)
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WebInspectError::ForbiddenCharacters);
    }

    let candidate = if let Some((scheme, _)) = trimmed.split_once("://") {
        let lower_scheme = scheme.to_ascii_lowercase();
        if lower_scheme != "https" {
            return Err(WebInspectError::UnsupportedScheme {
                scheme: lower_scheme,
            });
        }
        format!("https://{}", &trimmed[scheme.len() + 3..])
    } else if let Some((prefix, rest)) = trimmed.split_once(':') {
        let looks_like_scheme = !prefix.is_empty()
            && prefix.as_bytes()[0].is_ascii_alphabetic()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        let looks_like_port = !rest.is_empty()
            && rest
                .split(['/', '?', '#'])
                .next()
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if looks_like_scheme && !looks_like_port {
            return Err(WebInspectError::UnsupportedScheme {
                scheme: prefix.to_ascii_lowercase(),
            });
        }
        format!("https://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };

    if browser_policy::is_http_with_credentials(&candidate) {
        return Err(WebInspectError::CredentialsForbidden);
    }
    if !browser_policy::is_public_http_url(&candidate) {
        return Err(WebInspectError::NotPublicUrl {
            url: candidate,
        });
    }

    let parsed = Url::parse(&candidate).map_err(|e| WebInspectError::InvalidUrl {
        url: candidate.clone(),
        reason: e.to_string(),
    })?;
    if parsed.scheme() != "https" {
        return Err(WebInspectError::UnsupportedScheme {
            scheme: parsed.scheme().to_string(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WebInspectError::CredentialsForbidden);
    }
    let host = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| WebInspectError::InvalidUrl {
            url: candidate.clone(),
            reason: "URL has no valid host".to_string(),
        })?;
    let normalized_url = parsed.to_string();
    let canonical_origin = browser_policy::destination_origin(&normalized_url).ok_or_else(|| {
        WebInspectError::InvalidUrl {
            url: normalized_url.clone(),
            reason: "could not derive canonical HTTPS origin".to_string(),
        }
    })?;

    Ok(NormalizedWebsiteUrl {
        normalized_url,
        canonical_origin,
        host,
    })
}

/// Derives deterministic reverse-DNS `(app_id, slug)` for a third-party website host:
/// `("web.thirdparty.<reversed-host>", "<slug>")`, e.g. `sarvakosa.com` -> `("web.thirdparty.com.sarvakosa", "sarvakosa-com")`.
pub fn derive_third_party_app_id(host: &str) -> (String, String) {
    let clean_host = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(':')
        .next()
        .unwrap_or("")
        .trim_matches('.')
        .to_ascii_lowercase();

    let sanitize_label = |label: &str| -> String {
        let mut out = String::with_capacity(label.len());
        let mut prev_dash = false;
        for ch in label.chars() {
            let mapped = if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                prev_dash = false;
                Some(ch)
            } else if ch.is_ascii_uppercase() {
                prev_dash = false;
                Some(ch.to_ascii_lowercase())
            } else if !prev_dash {
                prev_dash = true;
                Some('-')
            } else {
                None
            };
            if let Some(c) = mapped {
                out.push(c);
            }
        }
        let trimmed = out.trim_matches('-').to_string();
        if trimmed.is_empty() {
            "site".to_string()
        } else {
            trimmed
        }
    };

    let labels: Vec<String> = clean_host
        .split('.')
        .filter(|s| !s.is_empty())
        .map(sanitize_label)
        .collect();
    let effective_labels = if labels.is_empty() {
        vec!["site".to_string()]
    } else {
        labels
    };

    let mut reversed_parts: Vec<String> = effective_labels.iter().rev().cloned().collect();
    let prefix = "web.thirdparty.";
    let mut app_id = format!("{prefix}{}", reversed_parts.join("."));
    if app_id.len() > 96 {
        let mut built = String::from(prefix);
        for (idx, part) in reversed_parts.drain(..).enumerate() {
            let sep = if idx == 0 { "" } else { "." };
            let remaining = 96usize.saturating_sub(built.len() + sep.len());
            if remaining == 0 {
                break;
            }
            built.push_str(sep);
            let slice = truncate_utf8_bytes(&part, remaining).trim_end_matches('-');
            if slice.is_empty() {
                built.push('x');
            } else {
                built.push_str(slice);
            }
        }
        app_id = built.trim_end_matches('.').to_string();
    }

    let raw_slug = effective_labels.join("-");
    let mut slug = sanitize_label(&raw_slug);
    if slug.len() > 64 {
        slug = truncate_utf8_bytes(&slug, 64)
            .trim_end_matches('-')
            .to_string();
    }
    if slug.is_empty() {
        slug = "web-app".to_string();
    }
    (app_id, slug)
}

/// Returns `true` iff two HTTPS origins are identical or exact apex/`www.` counterparts on the same port.
pub fn is_apex_www_counterpart(origin_a: &str, origin_b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(origin_a), Url::parse(origin_b)) else {
        return false;
    };
    if a.scheme() != "https" || b.scheme() != "https" || a.port_or_known_default() != b.port_or_known_default() {
        return false;
    }
    let (Some(ha), Some(hb)) = (a.host_str(), b.host_str()) else {
        return false;
    };
    let ha = ha.to_ascii_lowercase();
    let hb = hb.to_ascii_lowercase();
    ha == hb
        || ha.strip_prefix("www.") == Some(hb.as_str())
        || hb.strip_prefix("www.") == Some(ha.as_str())
}

/// Pure offline HTML + header + optional PWA manifest metadata parser reused by Desktop, CLI, and Server.
pub fn parse_html_metadata(
    base_url: &str,
    html: &str,
    headers: &BTreeMap<String, String>,
    pwa_manifest_json: Option<&str>,
) -> Result<ParsedHtmlMetadata, WebInspectError> {
    let base = Url::parse(base_url).map_err(|e| WebInspectError::InvalidUrl {
        url: base_url.to_string(),
        reason: e.to_string(),
    })?;
    let host = base
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_else(|| "website".to_string());

    let pwa = pwa_manifest_json
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());

    let html_title = extract_tag_inner_text(html, "title");
    let mut og_site_name: Option<String> = None;
    let mut og_title: Option<String> = None;
    let mut og_desc: Option<String> = None;
    let mut meta_desc: Option<String> = None;
    let mut og_image: Option<String> = None;
    let mut twitter_image: Option<String> = None;
    let mut theme_color: Option<String> = None;
    let mut has_viewport_meta = false;
    let mut viewport_responsive = true;

    for tag in iter_opening_tags(html, "meta") {
        let name_attr = extract_attr(&tag, "name").map(|s| s.to_ascii_lowercase());
        let prop_attr = extract_attr(&tag, "property").map(|s| s.to_ascii_lowercase());
        let key = prop_attr.or(name_attr);
        let Some(key) = key else { continue };
        let Some(content) = extract_attr(&tag, "content").map(|s| decode_html_entities(&s)) else {
            continue;
        };
        let content = sanitize_single_line(&content);
        if content.is_empty() {
            continue;
        }
        match key.as_str() {
            "og:site_name" if og_site_name.is_none() => og_site_name = Some(content),
            "og:title" if og_title.is_none() => og_title = Some(content),
            "og:description" if og_desc.is_none() => og_desc = Some(content),
            "description" if meta_desc.is_none() => meta_desc = Some(content),
            "og:image" if og_image.is_none() => og_image = Some(content),
            "twitter:image" | "twitter:image:src" if twitter_image.is_none() => {
                twitter_image = Some(content)
            }
            "theme-color" if theme_color.is_none() => theme_color = sanitize_theme_color(&content),
            "viewport" => {
                has_viewport_meta = true;
                let lower = content.to_ascii_lowercase();
                viewport_responsive = lower.contains("device-width") || !lower.contains("width=");
            }
            _ => {}
        }
    }

    let mut pwa_manifest_url: Option<String> = None;
    let mut apple_touch_icon: Option<String> = None;
    let mut rel_icon: Option<String> = None;

    for tag in iter_opening_tags(html, "link") {
        let Some(rel_raw) = extract_attr(&tag, "rel") else {
            continue;
        };
        let Some(href_raw) = extract_attr(&tag, "href") else {
            continue;
        };
        let rel = rel_raw.to_ascii_lowercase();
        let tokens: Vec<&str> = rel.split_whitespace().collect();
        if tokens.contains(&"manifest") && pwa_manifest_url.is_none() {
            pwa_manifest_url = resolve_safe_public_https_asset(&base, &href_raw);
        } else if tokens.iter().any(|t| *t == "apple-touch-icon" || *t == "apple-touch-icon-precomposed")
            && apple_touch_icon.is_none()
        {
            apple_touch_icon = resolve_safe_public_https_asset(&base, &href_raw);
        } else if tokens.contains(&"icon") && rel_icon.is_none() {
            rel_icon = resolve_safe_public_https_asset(&base, &href_raw);
        }
    }

    let pwa_short_name = pwa_str(pwa.as_ref(), "short_name");
    let pwa_name = pwa_str(pwa.as_ref(), "name");
    let pwa_desc = pwa_str(pwa.as_ref(), "description");
    let pwa_theme = pwa_str(pwa.as_ref(), "theme_color").and_then(|s| sanitize_theme_color(&s));
    let pwa_icon = pwa
        .as_ref()
        .and_then(|v| select_best_pwa_icon(v, &base));

    let title = pwa_short_name
        .or(pwa_name)
        .or(og_site_name)
        .or(og_title)
        .or(html_title.map(|s| sanitize_single_line(&s)).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| host.clone());

    let description = og_desc
        .or(meta_desc)
        .or(pwa_desc)
        .unwrap_or_else(|| format!("Third-party web application hosted at {host}."));

    let default_favicon = resolve_safe_public_https_asset(&base, "/favicon.ico");
    let icon_url = pwa_icon
        .or(apple_touch_icon)
        .or(rel_icon)
        .or(default_favicon);

    let cover_image_url = og_image
        .and_then(|u| resolve_safe_public_https_asset(&base, &u))
        .or_else(|| twitter_image.and_then(|u| resolve_safe_public_https_asset(&base, &u)));

    let final_theme_color = theme_color.or(pwa_theme);

    let x_frame_options = lookup_header_ci(headers, "x-frame-options")
        .map(|s| sanitize_single_line(s))
        .filter(|s| !s.is_empty());
    let csp_frame_ancestors = lookup_header_ci(headers, "content-security-policy")
        .and_then(extract_csp_frame_ancestors);

    let embeddability = HostedWebEmbeddability {
        x_frame_options,
        csp_frame_ancestors,
        prefers_native_webview: true,
        viewport_responsive: if has_viewport_meta { viewport_responsive } else { true },
    };

    let (inline_script_count, external_script_srcs, raw_head_and_scripts_snippet) =
        extract_head_and_scripts_snippet(html);
    let text_excerpt = extract_visible_text_excerpt(html, WEB_INSPECT_MAX_TEXT_EXCERPT_BYTES);
    let html_excerpt_sha256 = sha256_hex(text_excerpt.as_bytes());

    Ok(ParsedHtmlMetadata {
        title: truncate_chars(&title, 80),
        description: truncate_chars(&description, 400),
        icon_url,
        cover_image_url,
        theme_color: final_theme_color,
        pwa_manifest_url,
        embeddability,
        text_excerpt,
        raw_head_and_scripts_snippet,
        html_excerpt_sha256,
        inline_script_count,
        external_script_srcs,
    })
}

/// Builds a strictly validated Track A `HostedUrl` manifest from normalized inspection facts.
pub fn build_hosted_web_manifest_from_metadata(
    final_url: &str,
    final_origin: &str,
    host: &str,
    allowed_nav_origins: Vec<String>,
    meta: &ParsedHtmlMetadata,
) -> Result<(String, String, String, FabushiAppManifestV1), WebInspectError> {
    let (app_id, slug) = derive_third_party_app_id(host);
    let attribution_text =
        format!("Third-party website hosted at {host} — not affiliated with Fabushi");
    let tagline = truncate_chars(&meta.description, 80);

    let manifest = FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: app_id.clone(),
        slug: slug.clone(),
        name: meta.title.clone(),
        version: "1.0.0".to_string(),
        description: meta.description.clone(),
        author: AppAuthorSpec {
            name: host.to_string(),
            url: Some(final_origin.to_string()),
            public_key_id: None,
            creator_bot_user_id: None,
        },
        license: None,
        icon: None,
        icon_emoji: Some("🌐".to_string()),
        category: "web".to_string(),
        trust_tier: AppTrustTier::Community,
        min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        platforms: vec![
            AppPlatform::Desktop,
            AppPlatform::Ios,
            AppPlatform::Android,
            AppPlatform::Web,
            AppPlatform::Extension,
        ],
        i18n: BTreeMap::new(),
        entry: AppEntrypointsSpec::default(),
        capabilities: AppCapabilitiesSpec::default(),
        network: AppNetworkPolicy::default(),
        contributions: AppContributions::default(),
        compat: None,
        distribution_kind: AppDistributionKind::HostedUrl,
        hosted_web: Some(HostedWebAppSpec {
            launch_url: final_url.to_string(),
            canonical_origin: final_origin.to_string(),
            allowed_nav_origins,
            ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
            attribution_text: attribution_text.clone(),
            icon_url: meta.icon_url.clone(),
            cover_image_url: meta.cover_image_url.clone(),
            theme_color: meta.theme_color.clone(),
            pwa_manifest_url: meta.pwa_manifest_url.clone(),
            embeddability: meta.embeddability.clone(),
            bridge_injection: HostedWebBridgeMode::None,
        }),
        listing: Some(AppStoreListingSpec {
            tagline: Some(tagline),
            tags: vec!["web".to_string()],
            screenshots: meta.cover_image_url.iter().cloned().collect(),
            release_notes: None,
            privacy_disclosure: Some(
                "Hosted third-party website opened in an isolated WebView partition with zero Fabushi host bridge privileges."
                    .to_string(),
            ),
            source_track: AppSourceTrack::ThirdPartyUrl,
            review_badge: None,
            repository_url: None,
            allow_remix: false,
            forked_from: None,
        }),
        source_policy: None,
        monetization: None,
        interactive: None,
    };

    validate_manifest(&manifest)
        .map_err(|e| WebInspectError::InvalidGeneratedManifest(e.to_string()))?;
    Ok((app_id, slug, attribution_text, manifest))
}

/// Probes a public HTTPS website via `SafeHttpClient` (10s timeout, max 5 redirects, bounded <=512 KiB HTML
/// and <=64 KiB PWA `manifest.json`) and returns a ready `WebsiteInspectionReport`.
pub async fn inspect_website_url(raw_url: &str) -> Result<WebsiteInspectionReport, WebInspectError> {
    let normalized = normalize_public_https_url(raw_url)?;
    let client = SafeHttpClient::new(SafeHttpConfig {
        max_redirects: WEB_INSPECT_MAX_REDIRECTS,
        timeout: Duration::from_secs(WEB_INSPECT_TIMEOUT_SECS),
        max_response_bytes: WEB_INSPECT_MAX_HTML_BYTES,
        user_agent: INSPECTOR_USER_AGENT.to_string(),
    })?;

    let resp = client.get(&normalized.normalized_url).await?;
    let final_url_str = resp.final_url.to_string();
    if resp.final_url.scheme() != "https" || !browser_policy::is_public_http_url(&final_url_str) {
        return Err(WebInspectError::DowngradedToNonHttps { url: final_url_str });
    }
    let final_origin = browser_policy::destination_origin(&final_url_str).ok_or_else(|| {
        WebInspectError::InvalidUrl {
            url: final_url_str.clone(),
            reason: "could not derive canonical origin from final URL".to_string(),
        }
    })?;
    let final_host = resp
        .final_url
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .unwrap_or_else(|| normalized.host.clone());

    let mut headers = BTreeMap::new();
    for (k, v) in &resp.headers {
        if let Ok(val) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), val.to_string());
        }
    }
    let content_type = headers.get("content-type").cloned();
    let html = String::from_utf8_lossy(&resp.body).into_owned();

    let initial_meta = parse_html_metadata(&final_url_str, &html, &headers, None)?;
    let meta = if let Some(ref manifest_url) = initial_meta.pwa_manifest_url {
        match client
            .send_with_redirects(
                Method::GET,
                manifest_url,
                None,
                None,
                3,
                WEB_INSPECT_MAX_MANIFEST_BYTES,
            )
            .await
        {
            Ok(m_resp)
                if m_resp.status.is_success()
                    && m_resp.final_url.scheme() == "https"
                    && browser_policy::is_public_http_url(m_resp.final_url.as_str()) =>
            {
                let m_text = String::from_utf8_lossy(&m_resp.body);
                parse_html_metadata(&final_url_str, &html, &headers, Some(&m_text))
                    .unwrap_or(initial_meta)
            }
            _ => initial_meta,
        }
    } else {
        initial_meta
    };

    let mut allowed_nav_origins = vec![final_origin.clone()];
    if !normalized.canonical_origin.eq_ignore_ascii_case(&final_origin)
        && is_apex_www_counterpart(&normalized.canonical_origin, &final_origin)
    {
        allowed_nav_origins.push(normalized.canonical_origin.clone());
    }

    let (suggested_app_id, suggested_slug, attribution_text, suggested_manifest) =
        build_hosted_web_manifest_from_metadata(
            &final_url_str,
            &final_origin,
            &final_host,
            allowed_nav_origins.clone(),
            &meta,
        )?;

    Ok(WebsiteInspectionReport {
        requested_url: raw_url.to_string(),
        normalized_url: normalized.normalized_url,
        final_url: final_url_str,
        final_origin,
        allowed_nav_origins,
        http_status: resp.status.as_u16(),
        content_type,
        title: meta.title,
        description: meta.description,
        icon_url: meta.icon_url,
        cover_image_url: meta.cover_image_url,
        theme_color: meta.theme_color,
        pwa_manifest_url: meta.pwa_manifest_url,
        embeddability: meta.embeddability,
        text_excerpt: meta.text_excerpt,
        raw_head_and_scripts_snippet: meta.raw_head_and_scripts_snippet,
        html_excerpt_sha256: meta.html_excerpt_sha256,
        suggested_app_id,
        suggested_slug,
        attribution_text,
        suggested_manifest,
    })
}
