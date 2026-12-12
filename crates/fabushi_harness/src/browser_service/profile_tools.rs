//! Canonical Bot/AI Fingerprint Browser Tool Specifications (`browser_profile_*`)
//! and `FabushiToolCatalog` registration helper.
//!
//! Kept outside `crates/fabushi_harness/src/tools/catalog.rs` (778/800 lines) to uphold
//! Guardrail H1 (strict <= 800 lines per file in `fabushi_harness`).

use serde_json::{Value, json};

use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

/// Canonical names of the 4 Bot/AI fingerprint browser profile tools.
pub const BROWSER_PROFILE_TOOL_NAMES: &[&str] = &[
    "browser_profile_list",
    "browser_profile_create",
    "browser_profile_manage",
    "browser_profile_audit",
];

/// Read-only fingerprint browser tools safe to expose inside sandboxed subagents.
pub const BROWSER_PROFILE_READONLY_TOOLS: &[&str] =
    &["browser_profile_list", "browser_profile_audit"];

/// Mutating fingerprint/proxy administration tools restricted to the main agent only
/// (NEVER exposed inside untrusted web-facing `BROWSER_SUBAGENT_ALLOWED_TOOLS`).
pub const BROWSER_PROFILE_MUTATING_TOOLS: &[&str] =
    &["browser_profile_create", "browser_profile_manage"];

/// Returns `true` if `name` is one of the 4 canonical `browser_profile_*` tools.
pub fn is_browser_profile_tool(name: &str) -> bool {
    BROWSER_PROFILE_TOOL_NAMES.contains(&name.trim())
}

/// Shared bilingual (EN + ZH) BM25 discovery tags for fingerprint browser profiles & proxies.
pub const BROWSER_PROFILE_BM25_TAGS: &[&str] = &[
    "browser",
    "fingerprint",
    "antidetect",
    "anti-detect",
    "profile",
    "profiles",
    "proxy",
    "socks5",
    "stealth",
    "multi-account",
    "isolation",
    "webrtc",
    "canvas",
    "webgl",
    "audit",
    "geo",
    "指纹",
    "指纹浏览器",
    "环境",
    "浏览器环境",
    "独立环境",
    "代理",
    "多账号",
    "防关联",
    "隔离",
    "自检",
];

/// Canonical schema descriptor shared between `FabushiToolCatalog` and `gpui_telegram_agent`.
#[derive(Debug, Clone)]
pub struct BrowserProfileToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tags: Vec<String>,
}

fn common_tags(extra: &[&str]) -> Vec<String> {
    let mut tags: Vec<String> = BROWSER_PROFILE_BM25_TAGS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for item in extra {
        if !tags.iter().any(|t| t == item) {
            tags.push((*item).to_string());
        }
    }
    tags
}

/// Returns the 4 canonical Bot/AI fingerprint browser tool specifications.
pub fn browser_profile_tool_specs() -> Vec<BrowserProfileToolSpec> {
    vec![
        BrowserProfileToolSpec {
            name: "browser_profile_list",
            short_summary: "List persistent fingerprint browser profiles (redacted) and curated real-device templates",
            description: "List existing persistent Fabushi Fingerprint Browser profiles (OS, template, redacted proxy summary, last audit score, bound bots/spaces — never returns raw proxy passwords) and optionally return the 13 curated real-device templates (`macos`, `windows`, `linux`, `android`, `ios`) for creating new isolated account environments.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "include_templates": {
                        "type": "boolean",
                        "default": false,
                        "description": "Include curated real-device fingerprint templates (macOS/Windows/Linux/Android/iOS)"
                    },
                    "os_family": {
                        "type": "string",
                        "enum": ["macos", "windows", "linux", "android", "ios"],
                        "description": "Optional OS family filter for profiles and templates"
                    },
                    "bot_id": {
                        "type": "string",
                        "description": "Optional filter returning only profiles bound to this bot_id"
                    },
                    "only_bot_accessible": {
                        "type": "boolean",
                        "default": true,
                        "description": "Filter to profiles permitting Bot/AI access (default true)"
                    }
                }
            }),
            read_only: true,
            concurrency_safe: true,
            tags: common_tags(&["list", "templates", "template", "模板", "列表"]),
        },
        BrowserProfileToolSpec {
            name: "browser_profile_create",
            short_summary: "Create a persistent isolated fingerprint browser profile with optional vault-sealed proxy",
            description: "Create a new persistent Fabushi Fingerprint Browser profile from a curated real-device template (or OS family) with an isolated cookie jar, deterministic 256-bit Canvas/WebGL/Audio noise seed, and optional write-only proxy configuration (HTTP/HTTPS/SOCKS5 with remote DNS and fail-closed isolation; credentials are sealed immediately in OS Keyring / CredentialVault and never echoed back). Returns the redacted profile and initial 0-100 consistency audit report.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Human-readable environment name (e.g. 'US Storefront Account A')"
                    },
                    "template_id": {
                        "type": "string",
                        "description": "Optional curated template ID from browser_profile_list(include_templates=true), e.g. 'macos_15_m3_pro' or 'win11_desktop_rtx4060'"
                    },
                    "os_family": {
                        "type": "string",
                        "enum": ["macos", "windows", "linux", "android", "ios"],
                        "description": "Optional target OS family when template_id is omitted"
                    },
                    "proxy": {
                        "type": "object",
                        "description": "Optional dedicated upstream proxy (write-only credentials sealed in Vault; private/loopback/IMDS endpoints blocked fail-closed)",
                        "properties": {
                            "protocol": {
                                "type": "string",
                                "enum": ["direct", "http", "https", "socks5", "loopback_tunnel"]
                            },
                            "host": { "type": "string" },
                            "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                            "username": { "type": "string", "description": "Write-only proxy username sealed in Vault" },
                            "password": { "type": "string", "description": "Write-only proxy password sealed in Vault (never returned)" },
                            "remote_dns": { "type": "boolean", "default": true },
                            "fail_closed": { "type": "boolean", "default": true },
                            "bypass_list": { "type": "array", "items": { "type": "string" } }
                        }
                    },
                    "auto_align_geo": {
                        "type": "boolean",
                        "default": true,
                        "description": "Auto-align timezone, locale, and geolocation to proxy exit IP when tested"
                    },
                    "probe_exit_ip": {
                        "type": "boolean",
                        "default": false,
                        "description": "Immediately probe the proxy exit IP & align geo during creation"
                    },
                    "timezone": { "type": "string", "description": "Optional explicit IANA timezone (e.g. 'America/New_York')" },
                    "locale": { "type": "string", "description": "Optional explicit BCP-47 locale (e.g. 'en-US')" },
                    "webrtc_mode": {
                        "type": "string",
                        "enum": ["disable_non_proxied_udp", "replace_public_ip", "disabled"],
                        "description": "WebRTC leak protection policy (default 'disable_non_proxied_udp')"
                    },
                    "notes": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "color_hue": { "type": "integer", "minimum": 0, "maximum": 359 },
                    "bot_accessible": { "type": "boolean", "default": true }
                },
                "required": ["name"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: common_tags(&["create", "new", "setup", "创建", "新建"]),
        },
        BrowserProfileToolSpec {
            name: "browser_profile_manage",
            short_summary: "Inspect, update, clone, rotate seed, configure/test proxy, bind to space/bot, or delete a fingerprint profile",
            description: "Manage an existing Fabushi Fingerprint Browser profile: `get`, `update` (name/timezone/locale/webrtc/noise/notes/tags), `delete` (stops proxy bridge & CEF host, deletes vault secret), `clone` (fresh noise seed), `regenerate_seed`, `set_proxy` (validates SSRF policy, seals write-only creds in Vault, updates live bridge), `test_proxy` (probes exit IP/country/latency and optionally auto-aligns timezone/locale/geo), `bind_space`/`unbind_space`, or `bind_bot`/`unbind_bot`. Never returns plaintext proxy passwords.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "get",
                            "update",
                            "delete",
                            "clone",
                            "regenerate_seed",
                            "set_proxy",
                            "test_proxy",
                            "bind_space",
                            "unbind_space",
                            "bind_bot",
                            "unbind_bot"
                        ],
                        "description": "Management operation to perform on profile_id"
                    },
                    "profile_id": {
                        "type": "string",
                        "description": "Target persistent profile identifier (e.g. 'fp_...')"
                    },
                    "name": { "type": "string" },
                    "notes": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "color_hue": { "type": "integer", "minimum": 0, "maximum": 359 },
                    "timezone": { "type": "string" },
                    "locale": { "type": "string" },
                    "webrtc_mode": {
                        "type": "string",
                        "enum": ["disable_non_proxied_udp", "replace_public_ip", "disabled"]
                    },
                    "canvas_mode": { "type": "string", "enum": ["consistent_noise", "off"] },
                    "audio_mode": { "type": "string", "enum": ["consistent_noise", "off"] },
                    "client_rects_mode": { "type": "string", "enum": ["consistent_noise", "off"] },
                    "font_measure_noise": { "type": "string", "enum": ["consistent_noise", "off"] },
                    "proxy": {
                        "type": "object",
                        "description": "Proxy configuration for set_proxy / update (write-only username/password sealed in Vault)",
                        "properties": {
                            "protocol": {
                                "type": "string",
                                "enum": ["direct", "http", "https", "socks5", "loopback_tunnel"]
                            },
                            "host": { "type": "string" },
                            "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                            "username": { "type": "string" },
                            "password": { "type": "string" },
                            "remote_dns": { "type": "boolean" },
                            "fail_closed": { "type": "boolean" },
                            "bypass_list": { "type": "array", "items": { "type": "string" } }
                        }
                    },
                    "protocol": {
                        "type": "string",
                        "enum": ["direct", "http", "https", "socks5", "loopback_tunnel"],
                        "description": "Shorthand proxy protocol for set_proxy"
                    },
                    "host": { "type": "string" },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "username": { "type": "string" },
                    "password": { "type": "string" },
                    "remote_dns": { "type": "boolean" },
                    "fail_closed": { "type": "boolean" },
                    "auto_align_geo": { "type": "boolean" },
                    "space_id": { "type": "string" },
                    "bot_id": { "type": "string" },
                    "remove_storage": { "type": "boolean", "default": false },
                    "copy_proxy_credentials": { "type": "boolean", "default": false },
                    "bot_accessible": { "type": "boolean" },
                    "timeout_ms": { "type": "integer", "minimum": 2000, "maximum": 30000 }
                },
                "required": ["action", "profile_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: common_tags(&["manage", "update", "proxy", "clone", "seed", "bind", "配置", "绑定"]),
        },
        BrowserProfileToolSpec {
            name: "browser_profile_audit",
            short_summary: "Audit a fingerprint browser profile for OS/UA/WebGL/screen/WebRTC/geo consistency (0-100 score)",
            description: "Run Layer 0 anti-detection consistency audit on a Fabushi Fingerprint Browser profile (optionally probing its live exit IP first) and return a 0-100 score, grade (`excellent`/`good`/`warning`/`critical`), exit geo comparison, and actionable remediation findings.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "profile_id": {
                        "type": "string",
                        "description": "Target persistent profile identifier (e.g. 'fp_...')"
                    },
                    "probe_exit_ip": {
                        "type": "boolean",
                        "default": false,
                        "description": "Probe live exit IP & timezone through the profile's proxy before auditing"
                    },
                    "auto_align_geo": {
                        "type": "boolean",
                        "default": false,
                        "description": "When probe_exit_ip=true, automatically align timezone/locale/geo to exit IP"
                    }
                },
                "required": ["profile_id"]
            }),
            read_only: true,
            concurrency_safe: true,
            tags: common_tags(&["audit", "check", "score", "consistency", "verify", "自检", "评分", "一致性"]),
        },
    ]
}

/// Registers all 4 `browser_profile_*` tools into a [`FabushiToolCatalog`] under scene `"browser"`.
pub fn register_browser_profile_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in browser_profile_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: ToolExposureTier::DirectScene {
                scene: "browser".to_string(),
            },
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}
