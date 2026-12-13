//! Domain/origin access policy engine and protected-page (payment / auth / CAPTCHA) classifier.
//!
//! Pure, offline, `#![deny(unsafe_code)]`, and `wasm32`-safe. Shared across `bot-browser`,
//! `gpui_telegram_agent`, `gpui_telegram_desktop`, and `apps/browser-engine`.

use serde::{Deserialize, Serialize};

use crate::network::{is_valid_dns_label, looks_like_ipv4_number, parse_ipv4_permissive};
use crate::osc8_display::fold_fullwidth_host_char;
use crate::{
    destination_origin, extension_origin, extension_page_refusal, format_osc8_target,
    is_bidi_control, is_http_with_credentials, is_public_http_url, is_public_ipv4,
    is_strict_loopback_ip,
};

/// Unified origin access policy configuration (persisted in desktop preferences and hot-reloaded).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginPolicyConfig {
    /// Permanently allowed domains/patterns (exact host `"docs.rs"`, subdomain wildcard
    /// `"*.github.com"`, or explicit origin `"http://127.0.0.1:3000"`).
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// Permanently blocked domains/patterns (always takes precedence over `allowlist` and
    /// `session_allowed_origins`).
    #[serde(default)]
    pub blocklist: Vec<String>,
    /// Controlled localhost / `127.0.0.1` / `[::1]` loopback development mode (default `false`).
    /// Never overrides non-loopback RFC 1918, CGNAT, IMDS, or obfuscated IP SSRF blocks.
    #[serde(default)]
    pub allow_loopback_dev: bool,
    /// Optional explicit port allowlist for loopback development mode; when empty, loopback
    /// origins still require first-time approval unless allowed by `allowlist` or session.
    #[serde(default)]
    pub loopback_allowed_ports: Vec<u16>,
}

/// Decision produced by [`evaluate_origin_policy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum OriginDecision {
    Allow {
        matched_rule: String,
    },
    NeedsApproval {
        origin: String,
        host: String,
        is_loopback: bool,
        display_warning: Option<String>,
    },
    Deny {
        code: OriginDenyCode,
        reason: String,
    },
}

/// Structured machine-readable denial code for origin policy enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginDenyCode {
    InvalidSchemeOrCredentials,
    PrivateOrMetadataNetwork,
    ExtensionOrigin,
    ExplicitBlocklist,
    LoopbackDisabled,
}

/// Protected page category that mandates human takeover (never bypassed by the agent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedPageKind {
    /// Payment / checkout / billing / card entry (`PAYMENT_REQUIRED`, mandatory takeover).
    PaymentRequired,
    /// Login / OAuth / SSO / 2FA / Passkey (`AUTH_REQUIRED`, mandatory takeover).
    AuthRequired,
    /// CAPTCHA / anti-bot challenge (`CAPTCHA_CHALLENGE`, mandatory takeover; never bypassed).
    CaptchaChallenge,
}

impl ProtectedPageKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::PaymentRequired => "PAYMENT_REQUIRED",
            Self::AuthRequired => "AUTH_REQUIRED",
            Self::CaptchaChallenge => "CAPTCHA_CHALLENGE",
        }
    }
}

/// Page-level signals collected by the host browser layer for [`classify_protected_page`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageSignalInput<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub visible_text_excerpt: &'a str,
    pub has_password_input: bool,
    pub has_otp_input: bool,
    pub has_card_input: bool,
    pub iframe_origins: &'a [String],
}

/// Matched protected-page signal with canonical code and human-readable evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProtectedPageMatch {
    pub kind: ProtectedPageKind,
    pub code: &'static str,
    pub signal: String,
}

impl<'de> Deserialize<'de> for ProtectedPageMatch {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            kind: ProtectedPageKind,
            code: String,
            signal: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        let code = match raw.code.as_str() {
            "PAYMENT_REQUIRED" => "PAYMENT_REQUIRED",
            "AUTH_REQUIRED" => "AUTH_REQUIRED",
            "CAPTCHA_CHALLENGE" => "CAPTCHA_CHALLENGE",
            other => {
                return Err(serde::de::Error::unknown_variant(
                    other,
                    &["PAYMENT_REQUIRED", "AUTH_REQUIRED", "CAPTCHA_CHALLENGE"],
                ));
            }
        };
        Ok(Self {
            kind: raw.kind,
            code,
            signal: raw.signal,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedOriginRule {
    ExactOrigin(String),
    ExactHost(String),
    WildcardSubdomain(String),
}

impl ParsedOriginRule {
    fn canonical_string(&self) -> String {
        match self {
            Self::ExactOrigin(origin) => origin.clone(),
            Self::ExactHost(host) => host.clone(),
            Self::WildcardSubdomain(base) => format!("*.{base}"),
        }
    }

    fn matches(&self, canonical_origin: &str, normalized_host: &str) -> bool {
        match self {
            Self::ExactOrigin(rule_origin) => canonical_origin == rule_origin,
            Self::ExactHost(rule_host) => normalized_host == rule_host,
            Self::WildcardSubdomain(base) => host_is_strict_subdomain(normalized_host, base),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalTarget {
    scheme: String,
    origin: String,
    host: String,
    effective_port: u16,
    had_idn_or_fullwidth: bool,
    is_obfuscated_ip: bool,
    embedded_ipv4: Option<std::net::Ipv4Addr>,
}

/// Normalizes and validates a user-configured allowlist/blocklist rule entry.
///
/// Accepted forms:
/// - Exact host: `"docs.rs"`, `"localhost"`, `"127.0.0.1"`, `"[::1]"`
/// - Subdomain wildcard: `"*.github.com"` (requires at least two DNS labels after `*.`, never
///   matches `"evilgithub.com"` or bare `"github.com"`)
/// - Explicit HTTP(S) origin: `"https://pay.example.com:8443"`, `"http://127.0.0.1:3000"`
///   (default ports `:80` / `:443` are normalized away; paths/queries/credentials are refused).
pub fn normalize_origin_rule(input: &str) -> Result<String, String> {
    parse_origin_rule(input).map(|rule| rule.canonical_string())
}

/// Returns `true` when `input` is a valid allowlist/blocklist rule entry.
pub fn is_valid_origin_rule(input: &str) -> bool {
    parse_origin_rule(input).is_ok()
}

/// Evaluates an HTTP(S) navigation target against `config` and `session_allowed_origins`.
///
/// Precedence:
/// 1. `about:blank` -> `Allow`
/// 2. Browser extension schemes (`chrome-extension:`, `blob:chrome-extension:`, etc.) -> `Deny(ExtensionOrigin)`
/// 3. URL syntax, HTTP(S) scheme, embedded credentials, zero port, unsafe host chars -> `Deny(InvalidSchemeOrCredentials)`
/// 4. SSRF / private / metadata / obfuscated IP hard block via [`is_public_http_url`]:
///    - Non-canonical loopback forms (octal `0177.0.0.1`, hex `0x7f000001`, integer `2130706433`,
///      shorthand `127.1`, IPv4-mapped `[::ffff:127.0.0.1]`) and all RFC 1918 / CGNAT / IMDS /
///      `.local` / `.internal` hosts ALWAYS return `Deny(PrivateOrMetadataNetwork)` and can never
///      be overridden by `allowlist` or `allow_loopback_dev`.
///    - Canonical loopback hosts (`localhost`, `*.localhost`, canonical `127.0.0.0/8`, `[::1]`)
///      return `Deny(LoopbackDisabled)` when `config.allow_loopback_dev == false`.
/// 5. Explicit `config.blocklist` (always overrides `allowlist`, `loopback_allowed_ports`, and session)
/// 6. `loopback_allowed_ports` (when canonical loopback & `allow_loopback_dev == true`)
/// 7. `config.allowlist`
/// 8. `session_allowed_origins`
/// 9. `NeedsApproval` (enriched with [`format_osc8_target`] IDN homoglyph / bidi display warnings)
pub fn evaluate_origin_policy(
    url: &str,
    config: &OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> OriginDecision {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return OriginDecision::Allow {
            matched_rule: "about:blank".to_owned(),
        };
    }

    if extension_origin(trimmed) {
        return OriginDecision::Deny {
            code: OriginDenyCode::ExtensionOrigin,
            reason: extension_page_refusal(trimmed),
        };
    }

    if is_http_with_credentials(trimmed) {
        return OriginDecision::Deny {
            code: OriginDenyCode::InvalidSchemeOrCredentials,
            reason: "URLs with embedded credentials are not permitted.".to_owned(),
        };
    }

    let Some(target) = canonicalize_http_target(trimmed) else {
        return OriginDecision::Deny {
            code: OriginDenyCode::InvalidSchemeOrCredentials,
            reason: "Only valid credential-free http:// and https:// URLs are permitted.".to_owned(),
        };
    };

    let is_public = match target.embedded_ipv4 {
        Some(v4) => is_public_ipv4(v4),
        None => is_public_http_url(&target.origin),
    };
    let is_loopback = !is_public
        && !target.had_idn_or_fullwidth
        && !target.is_obfuscated_ip
        && is_canonical_loopback_dev_host(&target.host);

    if !is_public {
        if !is_loopback {
            return OriginDecision::Deny {
                code: OriginDenyCode::PrivateOrMetadataNetwork,
                reason: format!(
                    "Access to private, metadata, or non-public network host '{}' is blocked.",
                    target.host
                ),
            };
        }
        if !config.allow_loopback_dev {
            return OriginDecision::Deny {
                code: OriginDenyCode::LoopbackDisabled,
                reason: format!(
                    "Loopback host '{}' is blocked because loopback development mode is disabled.",
                    target.host
                ),
            };
        }
    }

    // Blocklist always has highest priority over allowlist, loopback port allowlist, and session.
    if let Some(matched) = find_matching_blocklist_rule(&config.blocklist, &target) {
        return OriginDecision::Deny {
            code: OriginDenyCode::ExplicitBlocklist,
            reason: format!("Origin '{}' is blocked by rule '{matched}'.", target.origin),
        };
    }

    // Refuse non-canonical public IPv4 encodings (hex/integer/octal/shorthand) and IPv4-mapped /
    // IPv4-compatible IPv6 literals so no parser differential can slip past policy checks.
    if target.is_obfuscated_ip {
        return OriginDecision::Deny {
            code: OriginDenyCode::InvalidSchemeOrCredentials,
            reason: format!(
                "Non-canonical IP literal targeting '{}' is not permitted.",
                target.host
            ),
        };
    }

    if is_loopback && config.loopback_allowed_ports.contains(&target.effective_port) {
        return OriginDecision::Allow {
            matched_rule: format!("loopback_port:{}", target.effective_port),
        };
    }

    if let Some(matched) = find_matching_rule(&config.allowlist, &target.origin, &target.host, true) {
        return OriginDecision::Allow {
            matched_rule: matched,
        };
    }

    if let Some(matched) =
        find_matching_rule(session_allowed_origins, &target.origin, &target.host, false)
    {
        return OriginDecision::Allow {
            matched_rule: format!("session:{matched}"),
        };
    }

    let display_warning = build_display_warning(trimmed, &target);
    OriginDecision::NeedsApproval {
        origin: target.origin,
        host: target.host,
        is_loopback,
        display_warning,
    }
}

/// Multi-part public suffixes whose registrable site requires three DNS labels (e.g. `bbc.co.uk`).
const MULTI_PART_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "gov.uk", "ac.uk", "me.uk", "net.uk", "ltd.uk", "plc.uk",
    "com.cn", "org.cn", "net.cn", "gov.cn", "edu.cn", "ac.cn", "mil.cn",
    "co.jp", "ne.jp", "or.jp", "go.jp", "ac.jp", "ed.jp", "gr.jp", "lg.jp",
    "com.au", "net.au", "org.au", "edu.au", "gov.au", "asn.au", "id.au",
    "com.br", "net.br", "org.br", "gov.br", "edu.br",
    "com.hk", "org.hk", "net.hk", "gov.hk", "edu.hk", "idv.hk",
    "com.tw", "org.tw", "net.tw", "gov.tw", "edu.tw", "idv.tw",
    "com.sg", "org.sg", "net.sg", "gov.sg", "edu.sg",
    "co.kr", "or.kr", "ne.kr", "go.kr", "ac.kr", "re.kr",
    "co.in", "net.in", "org.in", "gen.in", "firm.in", "ind.in", "gov.in", "ac.in", "edu.in",
    "co.nz", "net.nz", "org.nz", "govt.nz", "ac.nz",
    "co.za", "org.za", "net.za", "gov.za", "ac.za",
    "com.mx", "org.mx", "gob.mx", "edu.mx",
    "com.my", "net.my", "org.my", "gov.my", "edu.my",
    "com.ar", "com.tr", "com.ua", "com.vn", "co.id", "co.th", "co.il",
];

/// Shared multi-tenant hosting, PaaS, CDN, and user-content apex suffixes whose subdomains belong
/// to independent tenants and must never share a registrable site or wildcard allowlist rule.
const SHARED_MULTI_TENANT_APEXES: &[&str] = &[
    "github.io",
    "gitlab.io",
    "bitbucket.io",
    "githubusercontent.com",
    "googleusercontent.com",
    "googleapis.com",
    "appspot.com",
    "web.app",
    "firebaseapp.com",
    "pages.dev",
    "workers.dev",
    "r2.dev",
    "vercel.app",
    "netlify.app",
    "cloudfront.net",
    "amazonaws.com",
    "azurewebsites.net",
    "herokuapp.com",
    "blogspot.com",
    "wordpress.com",
    "tumblr.com",
    "fly.dev",
    "render.com",
    "onrender.com",
    "railway.app",
    "replit.app",
    "glitch.me",
    "surge.sh",
    "deno.dev",
    "hf.space",
    "ngrok.io",
    "ngrok-free.app",
    "trycloudflare.com",
    "myshopify.com",
    "pythonanywhere.com",
];

/// Subdomains of otherwise single-party registrable sites that isolate untrusted user content
/// (e.g. `contribution.usercontent.google.com` resolves `registrable_site` to `Some("google.com")`,
/// while bare `usercontent.google.com` returns `None`, and neither can generate `*.google.com` or
/// grant companion trust to sibling hosts).
const SHARED_USERCONTENT_SUBDOMAINS: &[&str] = &["usercontent.google.com"];

fn is_shared_multi_tenant_host(host: &str) -> bool {
    SHARED_MULTI_TENANT_APEXES
        .iter()
        .any(|&suffix| host_matches_domain(host, suffix))
        || SHARED_USERCONTENT_SUBDOMAINS
            .iter()
            .any(|&suffix| host_matches_domain(host, suffix))
}

/// Resolves a public DNS hostname to its registrable site (eTLD+1), normalizing trailing dots and
/// ASCII case.
///
/// Returns `None` for IP literals (IPv4/IPv6/obfuscated), `localhost`, private/internal TLDs,
/// single-label hosts, bare public suffixes (`co.uk`, `com.cn`, ...), and shared multi-tenant
/// hosting suffixes (`github.io`, `githubusercontent.com`, `googleusercontent.com`,
/// `googleapis.com`, `vercel.app`, `amazonaws.com`, etc.).
pub fn registrable_site(host: &str) -> Option<String> {
    let trimmed = host.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', '?', '#', '@', ':', '[', ']', '*', '%'])
        || has_unsafe_host_char(trimmed)
    {
        return None;
    }
    let (ascii_host, _) = normalize_host_unicode_to_ascii(trimmed)?;
    let normalized = ascii_host.strip_suffix('.').unwrap_or(&ascii_host);
    if normalized.is_empty()
        || normalized.len() > 253
        || normalized.starts_with('.')
        || normalized.ends_with('.')
        || normalized.contains("..")
    {
        return None;
    }
    let labels: Vec<&str> = normalized.split('.').collect();
    if labels.len() < 2 || !labels.iter().all(|l| is_valid_dns_label(l)) {
        return None;
    }
    if labels.last().is_some_and(|l| looks_like_ipv4_number(l)) {
        return None;
    }
    if !is_public_http_url(&format!("https://{normalized}/")) {
        return None;
    }
    if SHARED_MULTI_TENANT_APEXES
        .iter()
        .any(|&suffix| host_matches_domain(normalized, suffix))
    {
        return None;
    }
    if SHARED_USERCONTENT_SUBDOMAINS.contains(&normalized) {
        return None;
    }

    let suffix_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTI_PART_PUBLIC_SUFFIXES.contains(&suffix_two.as_str()) {
        if labels.len() < 3 {
            return None;
        }
        return Some(format!("{}.{suffix_two}", labels[labels.len() - 3]));
    }

    Some(suffix_two)
}

fn parse_safe_public_http_target(raw_url: &str) -> Option<CanonicalTarget> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("about:blank")
        || extension_origin(trimmed)
        || is_http_with_credentials(trimmed)
    {
        return None;
    }
    let target = canonicalize_http_target(trimmed)?;
    if target.is_obfuscated_ip
        || target.embedded_ipv4.is_some()
        || target.had_idn_or_fullwidth
        || !is_public_http_url(&target.origin)
        || format_osc8_target(trimmed).had_unsafe_chars
    {
        return None;
    }
    if target.host.starts_with('[')
        || target
            .host
            .rsplit('.')
            .next()
            .is_some_and(looks_like_ipv4_number)
    {
        return None;
    }
    Some(target)
}

/// Computes a safe wildcard site rule (`"*.<registrable_site>"`) for a public HTTP(S) subdomain
/// URL (for example `"https://gemini.google.com/app"` -> `Some("*.google.com")`,
/// `"https://mp.weixin.qq.com/"` -> `Some("*.qq.com")`).
///
/// Returns `None` for bare apex domains (`"https://google.com/"`), IP literals, `localhost`,
/// loopback/private/IMDS URLs, URLs with embedded credentials, IDN/fullwidth/bidi-spoofed URLs,
/// and shared multi-tenant hosting/user-content hosts (`foo.github.io`, `bar.vercel.app`,
/// `raw.githubusercontent.com`, `contribution.usercontent.google.com`).
pub fn canonical_allow_site_rule_for(url: &str) -> Option<String> {
    let target = parse_safe_public_http_target(url)?;
    if is_shared_multi_tenant_host(&target.host) {
        return None;
    }
    let site = registrable_site(&target.host)?;
    if host_is_strict_subdomain(&target.host, &site) {
        Some(format!("*.{site}"))
    } else {
        None
    }
}

fn curated_companion_download_patterns(source_site: &str) -> &'static [&'static str] {
    match source_site {
        "google.com" => &[
            "*.usercontent.google.com",
            "usercontent.google.com",
            "*.googleusercontent.com",
            "googleusercontent.com",
            "*.googlevideo.com",
            "storage.googleapis.com",
            "*.storage.googleapis.com",
            "storage.cloud.google.com",
            "*.gvt1.com",
        ],
        "github.com" => &[
            "*.githubusercontent.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
            "codeload.github.com",
        ],
        "qq.com" => &[
            "*.qpic.cn",
            "*.qlogo.cn",
            "*.gtimg.cn",
            "*.gtimg.com",
            "*.myqcloud.com",
        ],
        "x.com" | "twitter.com" => &["*.twimg.com", "video.twimg.com", "pbs.twimg.com"],
        "bilibili.com" => &["*.hdslb.com", "*.bilivideo.com", "*.bilivideo.cn"],
        "openai.com" | "chatgpt.com" => &[
            "*.oaiusercontent.com",
            "*.oaistatic.com",
            "files.oaiusercontent.com",
        ],
        "anthropic.com" | "claude.ai" => &[
            "*.anthropic.com",
            "*.claude.ai",
            "*.claudeusercontent.com",
        ],
        "figma.com" => &["*.figma.com", "s3-alpha.figma.com"],
        "notion.so" | "notion.site" => &[
            "*.notion-static.com",
            "file.notion.so",
            "prod-files-secure.s3.us-west-2.amazonaws.com",
        ],
        "taobao.com" | "tmall.com" | "1688.com" => &["*.alicdn.com", "*.tbcdn.cn", "*.mmcdn.cn"],
        "feishu.cn" | "larksuite.com" => &["*.feishucdn.com", "*.larkcdn.com", "*.byteimg.com"],
        _ => &[],
    }
}

fn companion_pattern_matches(target_host: &str, pattern: &str) -> bool {
    if let Some(base) = pattern.strip_prefix("*.") {
        host_is_strict_subdomain(target_host, base)
    } else {
        target_host == pattern
    }
}

/// Returns `true` when `target_url` is a validated companion asset/download host for a download
/// initiated from `source_origin_url`.
///
/// Enforces:
/// - Both URLs are credential-free public `http(s)` DNS URLs (never IP literals, loopback,
///   RFC 1918, CGNAT, IMDS, `.local`/`.internal`, obfuscated IPs, extensions, IDN/fullwidth
///   lookalikes, or bidi-spoofed URLs).
/// - No silent `https -> http` downgrade.
/// - Multi-tenant / shared user-content source origins never grant companion trust.
/// - Matches either (a) same safe non-multi-tenant registrable site or (b) curated first-party
///   companion asset/download hosts for the source site.
pub fn is_companion_download_host_for_origin(source_origin_url: &str, target_url: &str) -> bool {
    let Some(src) = parse_safe_public_http_target(source_origin_url) else {
        return false;
    };
    let Some(dst) = parse_safe_public_http_target(target_url) else {
        return false;
    };
    if src.scheme == "https" && dst.scheme != "https" {
        return false;
    }
    if is_shared_multi_tenant_host(&src.host) {
        return false;
    }
    let Some(src_site) = registrable_site(&src.host) else {
        return false;
    };

    if !is_shared_multi_tenant_host(&dst.host)
        && registrable_site(&dst.host).as_deref() == Some(src_site.as_str())
    {
        return true;
    }

    curated_companion_download_patterns(&src_site)
        .iter()
        .any(|&pattern| companion_pattern_matches(&dst.host, pattern))
}

/// Evaluates origin policy for a download target URL, allowing companion asset/download hosts for
/// an already-approved `source_origin_url` ONLY when `target_url` would otherwise be
/// `OriginDecision::NeedsApproval` (NEVER overriding `OriginDecision::Deny`, blocklists, SSRF,
/// loopback, credential, or extension checks).
pub fn evaluate_download_origin_policy(
    target_url: &str,
    source_origin_url: Option<&str>,
    config: &OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> OriginDecision {
    let decision = evaluate_origin_policy(target_url, config, session_allowed_origins);
    let OriginDecision::NeedsApproval { ref host, .. } = decision else {
        return decision;
    };

    let Some(src) = source_origin_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return decision;
    };

    if matches!(
        evaluate_origin_policy(src, config, session_allowed_origins),
        OriginDecision::Allow { .. }
    ) && is_companion_download_host_for_origin(src, target_url)
    {
        let src_host = parse_safe_public_http_target(src)
            .map(|t| t.host)
            .unwrap_or_default();
        return OriginDecision::Allow {
            matched_rule: format!("companion:{src_host}->{host}"),
        };
    }

    decision
}

fn match_any_domain(host: &str, domains: &[&'static str]) -> Option<&'static str> {
    domains.iter().copied().find(|&domain| host_matches_domain(host, domain))
}

fn matched_page(kind: ProtectedPageKind, signal: String) -> ProtectedPageMatch {
    ProtectedPageMatch {
        kind,
        code: kind.code(),
        signal,
    }
}

/// Classifies whether a loaded page requires mandatory human takeover.
///
/// Evaluation priority (strictly ordered so high-risk pages are never downgraded):
/// 1. [`ProtectedPageKind::PaymentRequired`] (`"PAYMENT_REQUIRED"`)
/// 2. [`ProtectedPageKind::CaptchaChallenge`] (`"CAPTCHA_CHALLENGE"`)
/// 3. [`ProtectedPageKind::AuthRequired`] (`"AUTH_REQUIRED"`)
pub fn classify_protected_page(input: &PageSignalInput<'_>) -> Option<ProtectedPageMatch> {
    let (url_host, url_path) = extract_url_host_and_path(input.url);
    let title_lower = input.title.to_ascii_lowercase();
    let text_lower = input.visible_text_excerpt.to_ascii_lowercase();

    if let Some(signal) = detect_payment_signal(input, url_host.as_deref(), &url_path) {
        return Some(matched_page(ProtectedPageKind::PaymentRequired, signal));
    }
    if let Some(signal) = detect_captcha_signal(
        input,
        url_host.as_deref(),
        &url_path,
        &title_lower,
        &text_lower,
    ) {
        return Some(matched_page(ProtectedPageKind::CaptchaChallenge, signal));
    }
    detect_auth_signal(input, url_host.as_deref(), &url_path)
        .map(|signal| matched_page(ProtectedPageKind::AuthRequired, signal))
}

fn detect_payment_signal(
    input: &PageSignalInput<'_>,
    url_host: Option<&str>,
    url_path: &str,
) -> Option<String> {
    if input.has_card_input {
        return Some("dom:card_input".to_owned());
    }

    const PAYMENT_IFRAME_HOSTS: &[&str] = &[
        "js.stripe.com", "checkout.stripe.com", "hooks.stripe.com", "elements.stripe.com",
        "paypal.com", "alipay.com", "pay.weixin.qq.com", "pay.google.com",
        "checkoutshopper-live.adyen.com", "js.braintreegateway.com", "assets.braintreegateway.com",
    ];
    for iframe in input.iframe_origins {
        if let Some(iframe_host) = extract_origin_or_host(iframe)
            && !is_passive_content_host(&iframe_host)
            && let Some(matched) = match_any_domain(&iframe_host, PAYMENT_IFRAME_HOSTS)
        {
            return Some(format!("iframe:{matched}"));
        }
    }

    // Documentation, blog, wiki, and developer portals (e.g. `docs.stripe.com/payments/checkout`,
    // `developer.paypal.com/docs/checkout`, `example.com/docs/checkout`) must not false-positive
    // when no card input or payment iframe is present.
    if is_passive_content_url(url_host, url_path) {
        return None;
    }

    if let Some(host) = url_host {
        const PAYMENT_HOSTS: &[&str] = &[
            "checkout.stripe.com", "buy.stripe.com", "billing.stripe.com", "invoice.stripe.com",
            "pay.stripe.com", "paypal.com", "alipay.com", "pay.weixin.qq.com", "wx.tenpay.com",
            "tenpay.com", "pay.google.com", "payments.google.com", "checkout.shopify.com",
            "pay.paddle.com", "checkout.paddle.com", "checkout.lemonsqueezy.com",
            "checkout.adyen.com", "checkout.square.site",
        ];
        if let Some(matched) = match_any_domain(host, PAYMENT_HOSTS) {
            return Some(format!("host:{matched}"));
        }
        if host_matches_domain(host, "stripe.com")
            && ["/pay", "/checkout", "/billing", "/payments"]
                .iter()
                .any(|p| path_has_segment_prefix(url_path, p))
        {
            return Some(format!("host:{host}{url_path}"));
        }
    }

    const PAYMENT_PATH_PATTERNS: &[&str] = &[
        "/checkout", "/payment", "/payments", "/billing/pay", "/order/pay", "/cashier",
    ];
    for &pat in PAYMENT_PATH_PATTERNS {
        if path_contains_segment_chain(url_path, pat) {
            return Some(format!("path:{pat}"));
        }
    }
    if url_path == "/pay"
        || url_path.starts_with("/pay/")
        || url_path.contains("/pay/")
        || url_path.ends_with("/pay")
    {
        return Some("path:/pay/".to_owned());
    }
    None
}

fn detect_captcha_signal(
    input: &PageSignalInput<'_>,
    url_host: Option<&str>,
    url_path: &str,
    title_lower: &str,
    text_lower: &str,
) -> Option<String> {
    const CAPTCHA_IFRAME_HOSTS: &[&str] = &[
        "challenges.cloudflare.com",
        "recaptcha.net",
        "hcaptcha.com",
        "arkoselabs.com",
        "funcaptcha.com",
        "perimeterx.net",
        "datadome.co",
        "captcha-delivery.com",
        "edge.sdk.awswaf.com",
        "awswaf.com",
        "cf.aliyun.com",
        "g.alicdn.com",
        "aeis.alicdn.com",
        "sec-cdn.static.xiaomi.net",
        "bnc.akamaihd.net",
        "geetest.com",
        "turing.captcha.qcloud.com",
        "ssl.captcha.qq.com",
    ];
    for iframe in input.iframe_origins {
        let (iframe_host, iframe_path) = extract_url_host_and_path(iframe);
        let candidate_host = iframe_host.or_else(|| extract_origin_or_host(iframe));
        if let Some(host) = candidate_host {
            if let Some(matched) = match_any_domain(&host, CAPTCHA_IFRAME_HOSTS) {
                return Some(format!("iframe:{matched}"));
            }
            if host_matches_domain(&host, "google.com")
                && (iframe_path.contains("/recaptcha")
                    || iframe.to_ascii_lowercase().contains("/recaptcha"))
            {
                return Some("iframe:google.com/recaptcha".to_owned());
            }
        }
    }

    if let Some(host) = url_host {
        if let Some(matched) = match_any_domain(host, CAPTCHA_IFRAME_HOSTS) {
            return Some(format!("host:{matched}"));
        }
        if host_matches_domain(host, "google.com") && url_path.contains("/recaptcha") {
            return Some("url:google.com/recaptcha".to_owned());
        }
    }

    if url_path.starts_with("/cdn-cgi/challenge-platform") {
        return Some(format!("path:{url_path}"));
    }

    let passive_url = is_passive_content_url(url_host, url_path);
    if !passive_url && path_contains_segment_chain(url_path, "/captcha") {
        return Some(format!("path:{url_path}"));
    }

    if (title_lower.contains("just a moment")
        || title_lower.contains("attention required! | cloudflare"))
        && (text_lower.contains("cloudflare")
            || text_lower.contains("ray id")
            || text_lower.contains("checking your browser")
            || text_lower.contains("verify you are human"))
    {
        return Some("text:cloudflare_interstitial".to_owned());
    }

    // Passive documentation/blog articles frequently quote phrases like "Verify you are human",
    // "I am not a robot", or "人机验证". When no challenge host/iframe/interstitial-platform path
    // is present, suppress text-only triggers on passive documentation/article pages unless the
    // page itself presents an active challenge title or terse challenge interstitial.
    let challenge_title = has_challenge_interstitial_title(title_lower, input.title);
    let suppress_text_only = if challenge_title {
        false
    } else if passive_url {
        true
    } else {
        is_passive_article_prose(title_lower, input.title, text_lower, input.visible_text_excerpt)
    };
    if suppress_text_only {
        return None;
    }

    const ENGLISH_CAPTCHA_MARKERS: &[&str] = &[
        "verify you are human",
        "checking if the site connection is secure",
        "complete the security check to access",
        "please complete the captcha",
        "i'm not a robot",
        "i am not a robot",
    ];
    for &marker in ENGLISH_CAPTCHA_MARKERS {
        if title_lower.contains(marker) || text_lower.contains(marker) {
            return Some(format!("text:{marker}"));
        }
    }

    const CHINESE_CAPTCHA_MARKERS: &[&str] = &[
        "请完成安全验证", "拖动滑块完成拼图", "向右滑动完成验证", "人机验证",
    ];
    for &marker in CHINESE_CAPTCHA_MARKERS {
        if input.title.contains(marker) || input.visible_text_excerpt.contains(marker) {
            return Some(format!("text:{marker}"));
        }
    }

    if (input.title.contains("安全验证") || input.visible_text_excerpt.contains("安全验证"))
        && (input.visible_text_excerpt.contains("滑块")
            || input.visible_text_excerpt.contains("拼图")
            || input.visible_text_excerpt.contains("验证码"))
    {
        return Some("text:安全验证".to_owned());
    }
    None
}

fn detect_auth_signal(
    input: &PageSignalInput<'_>,
    url_host: Option<&str>,
    url_path: &str,
) -> Option<String> {
    if input.has_password_input {
        return Some("dom:password_input".to_owned());
    }
    if input.has_otp_input {
        return Some("dom:otp_input".to_owned());
    }

    // Documentation, blog, wiki, and tutorial URLs discussing login/OAuth/2FA must not
    // false-positive on URL keywords or apex host rules when no password/OTP input is present.
    if is_passive_content_url(url_host, url_path) {
        return None;
    }

    if let Some(host) = url_host {
        const AUTH_HOSTS: &[&str] = &[
            "accounts.google.com", "login.microsoftonline.com", "login.live.com",
            "appleid.apple.com", "idmsa.apple.com", "auth.openai.com", "signin.aws.amazon.com",
            "login.salesforce.com", "passport.jd.com", "login.taobao.com", "passport.weibo.com",
            "open.weixin.qq.com",
        ];
        if let Some(matched) = match_any_domain(host, AUTH_HOSTS) {
            return Some(format!("host:{matched}"));
        }
        if host_matches_domain(host, "github.com")
            && ["/login", "/session", "/sessions/two-factor"]
                .iter()
                .any(|p| path_has_segment_prefix(url_path, p))
        {
            return Some(format!("host:{host}{url_path}"));
        }
    }

    const AUTH_PATH_PATTERNS: &[&str] = &[
        "/login", "/signin", "/sign-in", "/sign_in", "/log-in", "/log_in",
        "/oauth/authorize", "/oauth2/auth", "/oauth2/authorize", "/connect/authorize",
        "/sso", "/saml", "/2fa", "/mfa", "/two-factor", "/verify-otp", "/passkey",
    ];
    for &pat in AUTH_PATH_PATTERNS {
        if path_contains_segment_chain(url_path, pat) {
            return Some(format!("path:{pat}"));
        }
    }
    None
}

fn is_passive_content_host(host: &str) -> bool {
    const PASSIVE_HOST_PREFIXES: &[&str] = &[
        "docs.",
        "blog.",
        "wiki.",
        "developer.",
        "developers.",
        "learn.",
        "reference.",
        "help.",
    ];
    PASSIVE_HOST_PREFIXES.iter().any(|p| host.starts_with(p))
}

/// Whether `url_host` or `url_path` identifies passive documentation, blog, wiki, or article
/// content (where keyword URLs like `/docs/checkout` or `/blog/login` discuss those topics
/// passively rather than presenting a live checkout/auth/challenge gate).
fn is_passive_content_url(url_host: Option<&str>, url_path: &str) -> bool {
    const PASSIVE_PATH_SEGMENTS: &[&str] = &[
        "/docs",
        "/doc",
        "/documentation",
        "/blog",
        "/blogs",
        "/article",
        "/articles",
        "/wiki",
        "/guide",
        "/guides",
        "/tutorial",
        "/tutorials",
        "/reference",
        "/learn",
        "/handbook",
        "/manual",
        "/faq",
        "/kb",
        "/posts",
        "/post",
        "/changelog",
        "/release-notes",
        "/news",
        "/stories",
    ];
    if PASSIVE_PATH_SEGMENTS
        .iter()
        .any(|seg| path_contains_segment_chain(url_path, seg))
    {
        return true;
    }
    url_host.is_some_and(is_passive_content_host)
}

fn has_challenge_interstitial_title(title_lower: &str, raw_title: &str) -> bool {
    const EN_TITLES: &[&str] = &[
        "just a moment",
        "attention required",
        "human verification",
        "security check",
        "security verification",
        "robot or human",
        "verify you are human",
        "pardon our interruption",
        "access denied",
        "are you a robot",
        "bot verification",
    ];
    if EN_TITLES.iter().any(|t| title_lower.contains(t)) {
        return true;
    }
    const ZH_TITLES: &[&str] = &["安全验证", "人机验证", "请完成安全验证", "访问验证", "滑动验证"];
    ZH_TITLES.iter().any(|t| raw_title.contains(t))
}

fn is_passive_article_prose(
    title_lower: &str,
    raw_title: &str,
    text_lower: &str,
    raw_text: &str,
) -> bool {
    const EN_ARTICLE_TITLE_HINTS: &[&str] = &[
        "documentation",
        "docs",
        "guide",
        "tutorial",
        "blog",
        "article",
        "overview",
        "how to",
        "wikipedia",
        "reference",
        "faq",
        "handbook",
        "explained",
        "architecture",
    ];
    const ZH_ARTICLE_TITLE_HINTS: &[&str] = &[
        "文档", "指南", "教程", "博客", "原理", "介绍", "架构", "百科", "参考", "说明",
    ];
    let looks_like_article_title = EN_ARTICLE_TITLE_HINTS.iter().any(|h| title_lower.contains(h))
        || ZH_ARTICLE_TITLE_HINTS.iter().any(|h| raw_title.contains(h));
    if looks_like_article_title {
        return true;
    }
    // Long-form prose (> 600 chars) with a non-empty non-challenge title discussing CAPTCHA in
    // narrative text (not a terse interstitial challenge screen).
    !raw_title.trim().is_empty()
        && raw_text.chars().count() > 600
        && !text_lower.contains("ray id")
        && !text_lower.contains("checking if the site connection is secure")
}

fn format_origin(scheme: &str, host: &str, effective_port: u16) -> String {
    let default_port = if scheme == "https" { 443 } else { 80 };
    if effective_port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{effective_port}")
    }
}

fn embedded_ipv4_from_ipv6(ipv6: std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    if let Some(v4) = ipv6.to_ipv4_mapped() {
        return Some(v4);
    }
    if !ipv6.is_unspecified() && !ipv6.is_loopback() {
        let seg = ipv6.segments();
        if seg[..6] == [0; 6] {
            return Some(std::net::Ipv4Addr::from(
                ((seg[6] as u32) << 16) | (seg[7] as u32),
            ));
        }
    }
    None
}

fn canonicalize_http_target(trimmed: &str) -> Option<CanonicalTarget> {
    let raw_origin = destination_origin(trimmed)?;
    let (scheme, authority) = raw_origin.split_once("://")?;
    let (raw_host, explicit_port) = split_authority_host_port(authority)?;
    if explicit_port == Some(0) {
        return None;
    }

    let (ascii_host, had_idn_or_fullwidth) = normalize_host_unicode_to_ascii(raw_host)?;

    let (normalized_host, is_obfuscated_ip, embedded_ipv4) =
        if ascii_host.starts_with('[') || ascii_host.ends_with(']') {
            let inner = ascii_host.strip_prefix('[')?.strip_suffix(']')?;
            if inner.contains('%') {
                return None;
            }
            let ipv6 = inner.parse::<std::net::Ipv6Addr>().ok()?;
            let embedded = embedded_ipv4_from_ipv6(ipv6);
            (format!("[{ipv6}]"), embedded.is_some(), embedded)
        } else {
            let stripped = ascii_host.strip_suffix('.').unwrap_or(&ascii_host);
            if stripped.is_empty()
                || stripped.starts_with('.')
                || stripped.ends_with('.')
                || stripped.contains("..")
            {
                return None;
            }
            let last_label = stripped.rsplit('.').next()?;
            if looks_like_ipv4_number(last_label) {
                let v4 = parse_ipv4_permissive(stripped)?;
                let canonical = v4.to_string();
                let is_obfuscated = stripped != canonical;
                (canonical, is_obfuscated, None)
            } else {
                (stripped.to_owned(), false, None)
            }
        };

    let default_port = if scheme == "https" { 443 } else { 80 };
    let effective_port = explicit_port.unwrap_or(default_port);
    let origin = format_origin(scheme, &normalized_host, effective_port);

    Some(CanonicalTarget {
        scheme: scheme.to_owned(),
        origin,
        host: normalized_host,
        effective_port,
        had_idn_or_fullwidth,
        is_obfuscated_ip,
        embedded_ipv4,
    })
}

/// Normalizes a raw host string into lowercase ASCII while preventing UTS #46 / NFKC parser
/// differentials:
/// - Folds fullwidth ASCII (`０-９`, `Ａ-Ｚ`, `ａ-ｚ`, `－`) and IDNA dots (`。`, `．`, `｡`).
/// - Rejects percent-encoding, control/whitespace/bidi/UTS #46-ignored invisible chars, other
///   fullwidth/halfwidth punctuation (e.g. `：`, `／`, `＠`, `［`, `］`), and Unicode compatibility
///   decomposition blocks (math alphanumerics, enclosed/superscript digits, ligatures, small
///   variants, long `ſ`, etc.).
/// - Converts remaining legitimate IDN labels via punycode.
fn normalize_host_unicode_to_ascii(raw_host: &str) -> Option<(String, bool)> {
    if raw_host.is_empty() || raw_host.contains('%') || has_unsafe_host_char(raw_host) {
        return None;
    }

    let mut folded = String::with_capacity(raw_host.len());
    let mut had_idn_or_fullwidth = false;

    for c in raw_host.chars() {
        if let Some(mapped) = fold_fullwidth_host_char(c) {
            folded.push(mapped);
            had_idn_or_fullwidth = true;
        } else if c.is_ascii() {
            folded.push(c.to_ascii_lowercase());
        } else if is_disallowed_compat_or_confusable_host_char(c) {
            return None;
        } else {
            folded.push(c);
            had_idn_or_fullwidth = true;
        }
    }

    if folded.is_ascii() {
        let has_punycode = folded
            .split('.')
            .any(|label| label.starts_with("xn--"));
        return Some((folded, had_idn_or_fullwidth || has_punycode));
    }

    if folded.starts_with('[')
        || folded.ends_with(']')
        || folded
            .chars()
            .any(|c| matches!(c, ':' | '/' | '\\' | '?' | '#' | '@' | '[' | ']' | '%' | '*'))
    {
        return None;
    }

    let formatted = format_osc8_target(&format!("https://{folded}"));
    let converted = format!("{}{}", formatted.host_prefix, formatted.registrable);
    if converted.is_empty() || !converted.is_ascii() {
        return None;
    }
    Some((converted.to_ascii_lowercase(), true))
}

fn is_disallowed_compat_or_confusable_host_char(c: char) -> bool {
    matches!(
        c,
        // UTS #46 ignored / invisible format characters
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{1806}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{E0000}'..='\u{E01EF}'
            // Remaining Halfwidth & Fullwidth Forms (punctuation like `：`, `／`, `＠`, `［`, `］`, halfwidth kana)
            | '\u{FF00}'..='\u{FFEF}'
            // Dot/hyphen lookalikes & NFKC compatibility punctuation (e.g. `․`, `‥`, `…`, `﹒`, `﹕`, `﹣`)
            | '\u{2010}'..='\u{2027}'
            | '\u{FE10}'..='\u{FE1F}'
            | '\u{FE30}'..='\u{FE6F}'
            // Superscripts, ordinals, fractions, Latin NFKC compatibility chars (e.g. `ſ` -> `s`, `¹` -> `1`)
            | '\u{00A8}'
            | '\u{00AA}'
            | '\u{00AF}'
            | '\u{00B2}'..='\u{00B5}'
            | '\u{00B8}'..='\u{00BA}'
            | '\u{00BC}'..='\u{00BE}'
            | '\u{0130}'
            | '\u{0132}'..='\u{0133}'
            | '\u{0149}'
            | '\u{017F}'
            | '\u{01C4}'..='\u{01CC}'
            | '\u{01F0}'..='\u{01F3}'
            | '\u{02B0}'..='\u{02FF}'
            | '\u{1D2C}'..='\u{1D6A}'
            | '\u{1D78}'
            | '\u{1D9B}'..='\u{1DBF}'
            | '\u{1E9A}'..='\u{1E9B}'
            | '\u{2070}'..='\u{209F}'
            // Letterlike symbols, Roman numerals, number forms (e.g. `K` -> `k`, `ⅰ`/`ⅴ`/`ⅹ`)
            | '\u{2100}'..='\u{218F}'
            // Enclosed alphanumerics & CJK compatibility (e.g. `①`, `⒈` -> `1.`, `Ⓐ`, `㎐`)
            | '\u{2460}'..='\u{24FF}'
            | '\u{3200}'..='\u{33FF}'
            // CJK compatibility ideographs & presentation forms / Latin ligatures (`ﬁ`, `ﬂ`, etc.)
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FB00}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFE}'
            // Mathematical Alphanumeric Symbols (e.g. `𝟏𝟐𝟕.𝟎.𝟎.𝟏`, `𝐞𝐱𝐚𝐦𝐩𝐥𝐞.𝐜𝐨𝐦`)
            | '\u{1D400}'..='\u{1D7FF}'
            // Enclosed Alphanumeric / Ideographic Supplement (e.g. `🄀` -> `0.`, `🄰` -> `a`)
            | '\u{1F100}'..='\u{1F2FF}'
    )
}

fn split_authority_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &authority[..=end + 1];
        let tail = &authority[end + 2..];
        if tail.is_empty() {
            return Some((host, None));
        }
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    match authority.split_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() || port_str.is_empty() {
                return None;
            }
            let port = port_str.parse::<u16>().ok()?;
            Some((host, Some(port)))
        }
        None => (!authority.is_empty()).then_some((authority, None)),
    }
}

fn has_unsafe_host_char(host: &str) -> bool {
    host.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || is_bidi_control(c)
            || matches!(c, '\u{200B}'..='\u{200D}' | '\u{2060}')
    })
}

/// Strict canonical loopback dev hosts: `localhost`, valid `*.localhost`, canonical dotted-quad
/// `127.0.0.0/8` (refusing octal `0177.0.0.1`, hex `0x7f000001`, integer `2130706433`, shorthand
/// `127.1`), and canonical `[::1]` (refusing IPv4-mapped `[::ffff:127.0.0.1]` and zone IDs).
fn is_canonical_loopback_dev_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(prefix) = trimmed.strip_suffix(".localhost") {
        return !prefix.is_empty()
            && prefix.split('.').all(is_valid_dns_label);
    }
    is_strict_loopback_ip(trimmed)
}

fn parse_origin_rule(raw: &str) -> Result<ParsedOriginRule, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Origin rule cannot be empty.".to_owned());
    }
    if has_unsafe_host_char(trimmed) {
        return Err("Origin rule contains whitespace, control, or bidi characters.".to_owned());
    }
    if trimmed.contains('@') {
        return Err("Origin rule cannot contain embedded credentials.".to_owned());
    }

    if trimmed.contains("://") {
        let without_trailing_slash = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let Some((scheme, rest)) = without_trailing_slash.split_once("://") else {
            return Err("Invalid origin URL syntax.".to_owned());
        };
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err("Origin rule scheme must be http:// or https://.".to_owned());
        }
        if rest.contains(['/', '\\', '?', '#']) {
            return Err("Origin rule must not include a path, query, or fragment.".to_owned());
        }
        let target = canonicalize_http_target(without_trailing_slash)
            .ok_or_else(|| "Invalid host or port in origin rule.".to_owned())?;
        if target.is_obfuscated_ip && target.embedded_ipv4.is_none() {
            return Err(format!(
                "Non-canonical IPv4 host '{}' is not permitted in origin rule.",
                target.host
            ));
        }
        if !is_valid_rule_host(&target.host) {
            return Err(format!("Invalid host '{}' in origin rule.", target.host));
        }
        return Ok(ParsedOriginRule::ExactOrigin(target.origin));
    }

    if trimmed.contains(['/', '\\', '?', '#']) {
        return Err("Host rule cannot contain path, query, or fragment delimiters.".to_owned());
    }

    if let Some(rest) = trimmed.strip_prefix("*.") {
        if rest.contains('*') || rest.contains(':') {
            return Err("Wildcard rule must follow '*.example.com' syntax without ports.".to_owned());
        }
        let ascii = normalize_rule_host_to_ascii(rest)?;
        let domain = ascii.strip_suffix('.').unwrap_or(&ascii);
        let labels: Vec<&str> = domain.split('.').collect();
        if labels.len() < 2
            || !labels.iter().all(|l| is_valid_dns_label(l))
            || labels.last().is_some_and(|l| looks_like_ipv4_number(l))
        {
            return Err(
                "Wildcard rule requires a multi-label domain such as '*.example.com'.".to_owned(),
            );
        }
        return Ok(ParsedOriginRule::WildcardSubdomain(domain.to_owned()));
    }

    if trimmed.contains('*') {
        return Err("Wildcard '*' is only permitted as a leading '*.domain.tld' prefix.".to_owned());
    }

    // Bare bracketed IPv6 literal like `[::1]` or `[2001:db8::1]` (normalized to RFC 5952)
    if trimmed.starts_with('[') || trimmed.ends_with(']') {
        let inner = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(|| "Malformed bracketed IPv6 host rule.".to_owned())?;
        if inner.contains('%') {
            return Err("Invalid IPv6 address in host rule.".to_owned());
        }
        let ipv6 = inner
            .parse::<std::net::Ipv6Addr>()
            .map_err(|_| "Invalid IPv6 address in host rule.".to_owned())?;
        return Ok(ParsedOriginRule::ExactHost(format!("[{ipv6}]")));
    }

    if trimmed.contains(':') {
        return Err(
            "Port rules must include an explicit scheme such as 'http://127.0.0.1:3000'."
                .to_owned(),
        );
    }

    let ascii = normalize_rule_host_to_ascii(trimmed)?;
    let host = ascii.strip_suffix('.').unwrap_or(&ascii);
    if !is_valid_rule_host(host) {
        return Err(format!("Invalid host '{trimmed}' in origin rule."));
    }
    Ok(ParsedOriginRule::ExactHost(host.to_owned()))
}

fn normalize_rule_host_to_ascii(raw_host: &str) -> Result<String, String> {
    normalize_host_unicode_to_ascii(raw_host)
        .map(|(ascii, _)| ascii)
        .ok_or_else(|| format!("Failed to normalize host '{raw_host}'."))
}

fn is_valid_rule_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return !inner.contains('%') && inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host
        .parse::<std::net::Ipv4Addr>()
        .ok()
        .is_some_and(|v4| v4.to_string() == host)
    {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.last().is_some_and(|l| looks_like_ipv4_number(l)) {
        return false;
    }
    labels.len() >= 2 && labels.iter().all(|l| is_valid_dns_label(l))
}

fn find_matching_blocklist_rule(rules: &[String], target: &CanonicalTarget) -> Option<String> {
    if let Some(matched) = find_matching_rule(rules, &target.origin, &target.host, true) {
        return Some(matched);
    }
    if let Some(v4) = target.embedded_ipv4 {
        let v4_host = v4.to_string();
        let v4_origin = format_origin(&target.scheme, &v4_host, target.effective_port);
        return find_matching_rule(rules, &v4_origin, &v4_host, true);
    }
    None
}

fn find_matching_rule(
    rules: &[String],
    canonical_origin: &str,
    normalized_host: &str,
    allow_wildcards: bool,
) -> Option<String> {
    for raw in rules {
        if let Ok(parsed) = parse_origin_rule(raw)
            && (allow_wildcards || !matches!(parsed, ParsedOriginRule::WildcardSubdomain(_)))
            && parsed.matches(canonical_origin, normalized_host)
        {
            return Some(parsed.canonical_string());
        }
    }
    None
}

fn host_is_strict_subdomain(host: &str, base_domain: &str) -> bool {
    host.len() > base_domain.len() + 1
        && host.ends_with(base_domain)
        && host.as_bytes()[host.len() - base_domain.len() - 1] == b'.'
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain || host_is_strict_subdomain(host, domain)
}

fn build_display_warning(raw_url: &str, target: &CanonicalTarget) -> Option<String> {
    let osc8 = format_osc8_target(raw_url);
    let has_idn = osc8.has_idn || target.had_idn_or_fullwidth;
    let has_unsafe = osc8.had_unsafe_chars;
    match (has_idn, has_unsafe) {
        (true, true) => Some(format!(
            "IDN/Punycode host '{}' and hidden bidi/control characters detected (sanitized target: {}). Verify carefully against homoglyph spoofing.",
            target.host, osc8.url_display
        )),
        (true, false) => Some(format!(
            "IDN/Punycode host '{}' detected (sanitized target: {}). Verify carefully against homoglyph spoofing.",
            target.host, osc8.url_display
        )),
        (false, true) => Some(format!(
            "Hidden bidi, control, or zero-width characters detected in URL (sanitized target: {}).",
            osc8.url_display
        )),
        (false, false) => None,
    }
}

fn normalize_signal_host(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if let Some(folded) = fold_fullwidth_host_char(c) {
            out.push(folded);
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out.trim_end_matches('.').to_owned()
}

fn extract_url_host_and_path(raw_url: &str) -> (Option<String>, String) {
    let trimmed = raw_url.trim();
    let Some((_, rest)) = trimmed.split_once("://") else {
        return (None, String::new());
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = split_authority_host_port(host_port)
        .map(|(h, _)| normalize_signal_host(h))
        .filter(|h| !h.is_empty());

    let after_authority = &rest[authority_end..];
    let raw_path = after_authority
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else {
        raw_path.to_ascii_lowercase()
    };
    (host, path)
}

fn extract_origin_or_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        return extract_url_host_and_path(trimmed).0;
    }
    let host_port = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    split_authority_host_port(host_port)
        .map(|(h, _)| normalize_signal_host(h))
        .filter(|h| !h.is_empty())
}

fn path_has_segment_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('.'))
}

fn path_contains_segment_chain(path: &str, needle: &str) -> bool {
    let needle = needle.trim_end_matches('/');
    if needle.is_empty() {
        return false;
    }
    let mut search_from = 0;
    while let Some(pos) = path[search_from..].find(needle) {
        let abs = search_from + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || path.as_bytes()[abs] == b'/';
        let after_ok = end == path.len()
            || matches!(path.as_bytes()[end], b'/' | b'.');
        if before_ok && after_ok {
            return true;
        }
        search_from = abs + 1;
    }
    false
}
