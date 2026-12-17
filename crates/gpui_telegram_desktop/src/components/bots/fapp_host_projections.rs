#![forbid(unsafe_code)]

//! Contribution projections, `/slash` command dispatch, URI helpers, and XSS-safe
//! `fabushi.host.v1` JS bridge framing for [`DesktopFappHost`].

use std::collections::BTreeSet;

use chrono::Utc;
use fabushi_harness::apps::{
    AiToolContribution, AiToolExecutionMode, AppTrustTier, FABUSHI_APP_URI_SCHEME,
    FABUSHI_HOST_PROTOCOL_V1, FabushiAppManifestV1, HostBridgeRequest, InstalledAppRecord,
    InstalledAppStatus, InstallerError, parse_fabushi_app_uri,
};
use fabushi_harness::miniapp::{
    extract_canonical_origin, is_valid_tool_name, sanitize_untrusted_text,
};
use gpui_telegram_proto::miniapp_contracts::{
    FAMAP_MANIFEST_SCHEMA_VERSION, MiniAppApprovalPolicy, MiniAppCapabilityManifest,
    MiniAppEntry, MiniAppExecutionSurface, MiniAppRoutingPolicy, MiniAppToolAnnotations,
    MiniAppToolSpec, MiniAppUiMode, MiniAppUiSchema,
};
use serde_json::{Value, json};

use super::{DesktopFappHost, DesktopFappLaunchSpec};
use crate::views::app_shell::peer_avatar_color;
use crate::views::app_shell::shell_truth::derive_initials;
use crate::views::canonical_composer::BotSlashCommandItem;

/// Returns `true` when `uri` uses the canonical offline `fabushi-app://` scheme.
pub fn is_fabushi_app_uri(uri: &str) -> bool {
    let bytes = uri.trim().as_bytes();
    let scheme = FABUSHI_APP_URI_SCHEME.as_bytes();
    bytes.len() > scheme.len() + 3
        && bytes
            .get(..scheme.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
        && bytes
            .get(scheme.len()..scheme.len() + 3)
            .is_some_and(|sep| sep == b"://")
}

/// Validates and parses a `fabushi-app://<app_id>/<rel_path>` URI into `(app_id, rel_path)`,
/// rejecting path traversal (`..` / `%2e%2e`), backslashes, and control characters at the boundary.
pub fn parse_desktop_fapp_uri(uri: &str) -> Result<(String, String), String> {
    let (app_id, rel_path) = parse_fabushi_app_uri(uri)?;
    if rel_path.contains('\\')
        || rel_path.bytes().any(|b| b < 0x20 || b == 0x7f)
        || rel_path.to_ascii_lowercase().contains("%2e%2e")
        || rel_path
            .split('/')
            .any(|seg| seg == ".." || seg == ".")
    {
        return Err(format!("unsafe relative path `{rel_path}` in fabushi-app URI"));
    }
    Ok((app_id, rel_path))
}

/// Enforces `fabushi-app://` host pinning: fails closed unless this WebView is explicitly
/// pinned to an installed `.fapp` AND `request_url` targets that exact pinned `app_id`.
pub fn validate_fapp_scheme_pinning(
    request_url: &str,
    pinned_app_id: Option<&str>,
) -> Result<(String, String), String> {
    let pinned = pinned_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "fabushi-app:// access denied for unpinned WebView".to_string())?;
    let (req_app_id, rel_path) = parse_desktop_fapp_uri(request_url)?;
    if req_app_id != pinned {
        return Err(format!(
            "fabushi-app:// host pinning violation: requested `{req_app_id}` from WebView pinned to `{pinned}`"
        ));
    }
    Ok((req_app_id, rel_path))
}

/// Enforces main-frame + `fabushi-app://<pinned_app_id>/...` origin binding for inbound
/// `webkit.messageHandlers.fabushiHost` messages (blocks untrusted iframes and remote origins).
pub fn validate_fapp_bridge_frame_origin(
    is_main_frame: bool,
    frame_url: &str,
    pinned_app_id: Option<&str>,
) -> Result<String, String> {
    if !is_main_frame {
        return Err("fabushiHost bridge denied for non-main frame".to_string());
    }
    let (app_id, _) = validate_fapp_scheme_pinning(frame_url, pinned_app_id)?;
    Ok(app_id)
}

/// Builds the canonical `fabushi-app://<app_id>/` prefix cached per WebView for O(N) zero-alloc
/// origin validation on high-frequency `fabushiHost` RPC hot paths.
pub fn fapp_origin_prefix(app_id: &str) -> Option<String> {
    let clean = app_id.trim();
    if clean.is_empty() {
        return None;
    }
    Some(format!("{FABUSHI_APP_URI_SCHEME}://{clean}/"))
}

/// Fast-path main-frame origin validator using a precomputed `fabushi-app://<app_id>/` prefix,
/// falling back to [`validate_fapp_bridge_frame_origin`] for non-canonical scheme casing or edge cases.
pub fn validate_fapp_bridge_frame_origin_fast(
    is_main_frame: bool,
    frame_url: &str,
    pinned_app_id: Option<&str>,
    cached_prefix: Option<&str>,
) -> Result<(), String> {
    if !is_main_frame {
        return Err("fabushiHost bridge denied for non-main frame".to_string());
    }
    if let Some(prefix) = cached_prefix {
        if let Some(rest) = frame_url.strip_prefix(prefix) {
            if !rest.is_empty()
                && !rest.contains('\\')
                && !rest.contains("..")
                && !rest.contains("%2e")
                && !rest.contains("%2E")
                && !rest.bytes().any(|b| b < 0x20 || b == 0x7f)
            {
                return Ok(());
            }
        }
    }
    validate_fapp_bridge_frame_origin(is_main_frame, frame_url, pinned_app_id).map(|_| ())
}

#[derive(serde::Deserialize)]
struct FappRpcMethodPeek {
    #[serde(default)]
    method: Option<String>,
}

/// Returns `true` ONLY for pure-data `fabushi.host.v1` JSON-RPC methods (`net.udp.*`, `storage.*`,
/// `net.fetch`, `host.getContext`, `host.getCapabilities`, `host.ping`) that never mutate GPUI
/// chrome or trigger native auth/payment/AI modals and can therefore bypass GPUI entity wakeups.
pub fn is_pure_data_fapp_rpc_method(method: &str) -> bool {
    let m = method.trim();
    m.starts_with("net.udp.")
        || m.starts_with("storage.")
        || matches!(
            m,
            "net.fetch" | "host.getContext" | "host.getCapabilities" | "host.ping"
        )
}

/// Extracts the top-level `"method"` field from a `fabushi.host.v1` JSON-RPC envelope without
/// allocating or materializing the `params` subtree.
pub fn extract_fapp_rpc_method(raw_json: &str) -> Option<String> {
    let peek: FappRpcMethodPeek = serde_json::from_str(raw_json).ok()?;
    peek.method
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

/// Returns `true` when `raw_json` parses as a `fabushi.host.v1` request whose `"method"` is
/// eligible for the off-GPUI pure-data fast path.
pub fn try_parse_pure_data_fapp_rpc_method(raw_json: &str) -> bool {
    extract_fapp_rpc_method(raw_json)
        .as_deref()
        .is_some_and(is_pure_data_fapp_rpc_method)
}

/// Constructs the canonical `fabushi-app://<app_id>/<web_index>` launch URI.
pub fn fabushi_app_entry_uri(app_id: &str, web_index: Option<&str>) -> String {
    let rel = web_index
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ui/web/index.html")
        .trim_start_matches('/');
    format!("{FABUSHI_APP_URI_SCHEME}://{app_id}/{rel}")
}

/// Encodes an arbitrary string as a strictly escaped JavaScript string literal safe for
/// embedding inside `<script>` or `WKWebView.evaluateJavaScript` (zero raw interpolation XSS).
///
/// Escapes quotes, backslashes, control characters, Unicode line/paragraph separators
/// (`U+2028`, `U+2029`), and HTML-significant characters (`<`, `>`, `&`).
pub fn encode_js_string_literal(raw: &str) -> String {
    let json_lit = serde_json::to_string(raw).unwrap_or_else(|_| "\"\"".to_string());
    let mut out = String::with_capacity(json_lit.len() + 16);
    for ch in json_lit.chars() {
        match ch {
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            other => out.push(other),
        }
    }
    out
}

/// Builds an XSS-safe JS snippet that delivers a `fabushi.host.v1` JSON payload (response or event)
/// to any guest app using `@fabushi/app-sdk` (`window.__fabushiHostReceive`), flagship `host_shell.html`
/// (`window.__FABUSHI_HOST_ON_MESSAGE__`), DOM `CustomEvent('fabushi:hostMessage')`, or `MessageEvent`.
pub fn build_fabushi_host_receive_js(payload_json: &str) -> String {
    let encoded = encode_js_string_literal(payload_json);
    format!(
        "(function(){{try{{var msg=JSON.parse({encoded});var handled=false;if(typeof window.__fabushiHostReceive==='function'){{window.__fabushiHostReceive(msg);handled=true;}}if(typeof window.__FABUSHI_HOST_ON_MESSAGE__==='function'){{window.__FABUSHI_HOST_ON_MESSAGE__(msg);handled=true;}}if(!handled&&typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostMessage',{{detail:msg}}));handled=true;}}catch(_e){{}}try{{if(typeof MessageEvent==='function'){{window.dispatchEvent(new MessageEvent('message',{{data:msg}}));}}}}catch(_e2){{}}}}}}catch(_){{}}}})();"
    )
}

/// Builds a single self-contained XSS-safe JS IIFE delivering a batch of `fabushi.host.v1` JSON
/// responses in FIFO order via the existing `window.__fabushiHostReceive` /
/// `window.__FABUSHI_HOST_ON_MESSAGE__` / `CustomEvent('fabushi:hostMessage')` hooks — collapsing
/// N concurrent RPC responses into ONE `WKWebView.evaluateJavaScript:` XPC call with zero guest SDK changes.
pub fn build_fabushi_host_receive_batch_js(responses: &[String]) -> String {
    if responses.is_empty() {
        return String::new();
    }
    if responses.len() == 1 {
        return build_fabushi_host_receive_js(&responses[0]);
    }
    let cap: usize = responses.iter().map(|r| r.len() + 12).sum();
    let mut items = String::with_capacity(cap);
    for (idx, payload_json) in responses.iter().enumerate() {
        if idx > 0 {
            items.push(',');
        }
        items.push_str(&encode_js_string_literal(payload_json));
    }
    format!(
        "(function(){{var list=[{items}];var r1=typeof window.__fabushiHostReceive==='function'?window.__fabushiHostReceive:null;var r2=typeof window.__FABUSHI_HOST_ON_MESSAGE__==='function'?window.__FABUSHI_HOST_ON_MESSAGE__:null;for(var i=0;i<list.length;i++){{try{{var msg=JSON.parse(list[i]);var handled=false;if(r1){{r1(msg);handled=true;}}if(r2){{r2(msg);handled=true;}}if(!handled&&typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostMessage',{{detail:msg}}));handled=true;}}catch(_e){{}}try{{if(typeof MessageEvent==='function'){{window.dispatchEvent(new MessageEvent('message',{{data:msg}}));}}}}catch(_e2){{}}}}}}catch(_){{}}}}}})();"
    )
}

/// Coalesced response batch queue pairing a `parking_lot::Mutex<Vec<String>>` with an atomic
/// `flush_scheduled` flag so concurrent off-GPUI RPC completions collapse into a single main-thread
/// `evaluateJavaScript:` batch without any lost-wakeup race.
#[derive(Default)]
pub struct FappResponseBatchQueue {
    pending: parking_lot::Mutex<Vec<String>>,
    flush_scheduled: std::sync::atomic::AtomicBool,
}

impl FappResponseBatchQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues `response_json` and returns `true` iff the caller must schedule a main-thread flush.
    pub fn push_and_should_schedule(&self, response_json: String) -> bool {
        let mut q = self.pending.lock();
        q.push(response_json);
        !self
            .flush_scheduled
            .swap(true, std::sync::atomic::Ordering::AcqRel)
    }

    /// Drains all queued responses atomically with respect to [`Self::push_and_should_schedule`],
    /// clearing `flush_scheduled` under the queue mutex so no concurrent enqueue can be missed.
    pub fn drain_all(&self) -> Vec<String> {
        let mut q = self.pending.lock();
        self.flush_scheduled
            .store(false, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut *q)
    }

    /// Discards all pending responses and resets the flush gate (used on session switch/destroy).
    pub fn clear(&self) {
        let mut q = self.pending.lock();
        q.clear();
        self.flush_scheduled
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Builds an XSS-safe JS snippet that emits a `fabushi.host.v1` host event into a running WebView.
pub fn build_fabushi_host_event_js(event: &str, payload: &Value) -> String {
    let envelope = json!({
        "protocol": FABUSHI_HOST_PROTOCOL_V1,
        "event": event,
        "payload": payload,
    });
    let payload_json = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string());
    build_fabushi_host_receive_js(&payload_json)
}

/// Builds an XSS-safe JS snippet that synchronizes Desktop host visibility & power-save state
/// (`window.__FABUSHI_HOST_STATE__`), emits the `fabushi.host.v1` `host.visibilityChanged` event,
/// and dispatches both `CustomEvent('fabushi:hostVisibility')` and legacy `CustomEvent('fabushi:host-visibility')`
/// for standard web Mini Apps.
pub fn build_fabushi_host_visibility_js(
    visible: bool,
    focused: bool,
    window_active: bool,
    occluded: bool,
    power_mode: &str,
) -> String {
    let payload = json!({
        "visible": visible,
        "focused": focused,
        "windowActive": window_active,
        "occluded": occluded,
        "powerMode": power_mode,
    });
    let envelope = json!({
        "protocol": FABUSHI_HOST_PROTOCOL_V1,
        "event": "host.visibilityChanged",
        "payload": payload,
    });
    let envelope_lit =
        encode_js_string_literal(&serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string()));
    format!(
        "(function(){{try{{var msg=JSON.parse({envelope_lit});var st=msg.payload||{{}};window.__FABUSHI_HOST_STATE__=Object.assign(window.__FABUSHI_HOST_STATE__||{{}},st);var handled=false;if(typeof window.__fabushiHostReceive==='function'){{window.__fabushiHostReceive(msg);handled=true;}}if(typeof window.__FABUSHI_HOST_ON_MESSAGE__==='function'){{window.__FABUSHI_HOST_ON_MESSAGE__(msg);handled=true;}}if(!handled&&typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostMessage',{{detail:msg}}));}}catch(_e){{}}}}if(typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostVisibility',{{detail:st}}));}}catch(_e2){{}}try{{window.dispatchEvent(new CustomEvent('fabushi:host-visibility',{{detail:st}}));}}catch(_e3){{}}}}}}catch(_){{}}}})();"
    )
}

/// Zero-bridge deep DOM blur snippet (blurs `document.activeElement`, open shadow DOM roots,
/// and same-origin iframes without touching any host bridge globals — safe for isolated
/// `hostedUrl` third-party websites and general browser tabs).
pub const fn build_dom_only_blur_js() -> &'static str {
    "(function(){try{var blurDoc=function(doc){try{var el=doc&&doc.activeElement;var depth=0;while(el&&depth<8){depth++;if(el.shadowRoot&&el.shadowRoot.activeElement){el=el.shadowRoot.activeElement;continue;}if(el.tagName==='IFRAME'&&el.contentDocument){blurDoc(el.contentDocument);}break;}if(el&&el!==doc.body&&el!==doc.documentElement&&typeof el.blur==='function'){el.blur();}}catch(_b){}};blurDoc(document);}catch(_){}})();"
}

/// Builds an XSS-safe JS snippet that notifies a Mini App of host keyboard focus changes
/// (`host.focusChanged` + `CustomEvent('fabushi:hostFocus')` + `window.__FABUSHI_HOST_STATE__.focused`).
///
/// When `focused == false`, synchronously blurs `document.activeElement` (including open shadow DOM
/// roots and same-origin iframes) so in-page input fields never retain stale DOM focus or trigger
/// programmatic `.focus()` steals while the user types in the Desktop chat composer.
pub fn build_fabushi_host_focus_js(focused: bool, reason: &str) -> String {
    let payload = json!({
        "focused": focused,
        "reason": reason,
    });
    let envelope = json!({
        "protocol": FABUSHI_HOST_PROTOCOL_V1,
        "event": "host.focusChanged",
        "payload": payload,
    });
    let envelope_lit =
        encode_js_string_literal(&serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string()));
    let blur_snippet = if focused {
        ""
    } else {
        "var blurDoc=function(doc){try{var el=doc&&doc.activeElement;var depth=0;while(el&&depth<8){depth++;if(el.shadowRoot&&el.shadowRoot.activeElement){el=el.shadowRoot.activeElement;continue;}if(el.tagName==='IFRAME'&&el.contentDocument){blurDoc(el.contentDocument);}break;}if(el&&el!==doc.body&&el!==doc.documentElement&&typeof el.blur==='function'){el.blur();}}catch(_b){}};blurDoc(document);"
    };
    format!(
        "(function(){{try{{var msg=JSON.parse({envelope_lit});var st=msg.payload||{{}};window.__FABUSHI_HOST_STATE__=Object.assign(window.__FABUSHI_HOST_STATE__||{{}},{{focused:!!st.focused}});{blur_snippet}var handled=false;if(typeof window.__fabushiHostReceive==='function'){{window.__fabushiHostReceive(msg);handled=true;}}if(typeof window.__FABUSHI_HOST_ON_MESSAGE__==='function'){{window.__FABUSHI_HOST_ON_MESSAGE__(msg);handled=true;}}if(!handled&&typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostMessage',{{detail:msg}}));}}catch(_e){{}}}}if(typeof window.dispatchEvent==='function'){{try{{window.dispatchEvent(new CustomEvent('fabushi:hostFocus',{{detail:st}}));}}catch(_e2){{}}}}}}catch(_){{}}}})();"
    )
}

/// NavRail projection item derived from an installed `.fapp`'s `contributions.navRail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedNavRailApp {
    pub app_id: String,
    pub slug: String,
    pub item_id: String,
    pub title: String,
    pub icon: String,
    pub order: i32,
    pub version: String,
    pub trust_tier: AppTrustTier,
    pub status: InstalledAppStatus,
    pub pinned: bool,
    pub offline_ready: bool,
}

/// Composer `/slash` command projection item derived from an installed `.fapp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedSlashCommand {
    pub app_id: String,
    pub app_name: String,
    pub slug: String,
    pub command: String,
    pub description: String,
    pub args_hint: Option<String>,
    pub handler: String,
    pub icon_initials: String,
    pub avatar_color: u32,
}

impl ProjectedSlashCommand {
    /// Converts this `.fapp` slash command into a [`BotSlashCommandItem`] for `CanonicalComposer`.
    pub fn to_composer_item(&self) -> BotSlashCommandItem {
        let cmd_clean = self.command.trim().trim_start_matches('/').to_string();
        let desc = match self
            .args_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(hint) => format!("{} {} · {}", hint, self.description, self.app_name),
            None => format!("{} · {}", self.description, self.app_name),
        };
        BotSlashCommandItem {
            command: cmd_clean,
            description: desc,
            bot_username: self.slug.clone(),
            avatar_initials: self.icon_initials.clone(),
            avatar_color: self.avatar_color,
        }
    }
}

/// Context Inspector `Apps` section projection with verified L1 `MiniAppUiSchema`.
#[derive(Debug, Clone)]
pub struct ProjectedContextInspectorSection {
    pub app_id: String,
    pub app_name: String,
    pub section_id: String,
    pub title: String,
    pub schema_path: Option<String>,
    pub ui_schema: MiniAppUiSchema,
}

/// Registered AI tool projection item synchronized with `FabushiToolCatalog`.
#[derive(Debug, Clone)]
pub struct ProjectedAiTool {
    pub app_id: String,
    pub app_slug: String,
    pub namespaced_name: String,
    pub tool: AiToolContribution,
}

/// Combined snapshot of all Desktop host extension points projected from active `.fapp` packages.
#[derive(Debug, Clone, Default)]
pub struct DesktopFappContributionsSnapshot {
    pub nav_rail: Vec<ProjectedNavRailApp>,
    pub slash_commands: Vec<ProjectedSlashCommand>,
    pub context_inspector: Vec<ProjectedContextInspectorSection>,
    pub ai_tools: Vec<ProjectedAiTool>,
}

/// Result of dispatching a `/slash` command owned by an installed `.fapp`.
#[derive(Debug, Clone)]
pub struct SlashCommandDispatchResult {
    pub app_id: String,
    pub command: String,
    pub args: String,
    pub handler: String,
    pub handled: bool,
    pub launch_app: bool,
    pub launch_spec: Option<DesktopFappLaunchSpec>,
    pub status_message: String,
    pub output_json: Value,
}

impl DesktopFappHost {
    /// Projects all active installed `.fapp` contributions for Desktop surfaces:
    /// NavRail, Composer `/slash`, Context Inspector L1 UI sections, and AI Tools.
    pub fn project_contributions(&self) -> DesktopFappContributionsSnapshot {
        let mut snap = DesktopFappContributionsSnapshot::default();
        let records = self.installer().list_installed();
        for rec in &records {
            let is_active = rec.status == InstalledAppStatus::Active;
            let offline_ready = rec.manifest.entry.web_index.is_some()
                || rec.manifest.entry.ui_schema.is_some();

            if rec.manifest.contributions.nav_rail.is_empty() && rec.pinned_nav_rail {
                snap.nav_rail.push(ProjectedNavRailApp {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    item_id: format!("fapp-nav-{}", rec.slug),
                    title: rec.name.clone(),
                    icon: rec
                        .manifest
                        .icon_emoji
                        .clone()
                        .unwrap_or_else(|| derive_initials(&rec.name)),
                    order: 100,
                    version: rec.version.clone(),
                    trust_tier: rec.trust_tier,
                    status: rec.status,
                    pinned: rec.pinned_nav_rail,
                    offline_ready,
                });
            } else {
                for item in &rec.manifest.contributions.nav_rail {
                    snap.nav_rail.push(ProjectedNavRailApp {
                        app_id: rec.app_id.clone(),
                        slug: rec.slug.clone(),
                        item_id: item.id.clone(),
                        title: item.title.clone(),
                        icon: item.icon.clone(),
                        order: item.order.unwrap_or(50),
                        version: rec.version.clone(),
                        trust_tier: rec.trust_tier,
                        status: rec.status,
                        pinned: rec.pinned_nav_rail,
                        offline_ready,
                    });
                }
            }

            if !is_active {
                continue;
            }

            let initials = rec
                .manifest
                .icon_emoji
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| derive_initials(&rec.name));
            let color_seed = stable_app_color_seed(&rec.app_id);

            for cmd in &rec.manifest.contributions.slash_commands {
                let normalized = format!("/{}", cmd.command.trim().trim_start_matches('/'));
                snap.slash_commands.push(ProjectedSlashCommand {
                    app_id: rec.app_id.clone(),
                    app_name: rec.name.clone(),
                    slug: rec.slug.clone(),
                    command: normalized,
                    description: cmd.description.clone(),
                    args_hint: cmd.args_hint.clone(),
                    handler: cmd.handler.clone(),
                    icon_initials: initials.clone(),
                    avatar_color: peer_avatar_color(color_seed),
                });
            }

            for sec in &rec.manifest.contributions.context_inspector {
                let schema = sec
                    .schema_path
                    .as_deref()
                    .and_then(|p| self.installer().resolve_verified_asset(&rec.app_id, p).ok())
                    .and_then(|a| serde_json::from_slice::<MiniAppUiSchema>(&a.bytes).ok())
                    .unwrap_or_else(|| synthesize_fallback_schema(&rec.manifest, Some(&sec.title)));
                snap.context_inspector
                    .push(ProjectedContextInspectorSection {
                        app_id: rec.app_id.clone(),
                        app_name: rec.name.clone(),
                        section_id: sec.id.clone(),
                        title: sec.title.clone(),
                        schema_path: sec.schema_path.clone(),
                        ui_schema: schema,
                    });
            }

            for tool in &rec.manifest.contributions.ai_tools {
                snap.ai_tools.push(ProjectedAiTool {
                    app_id: rec.app_id.clone(),
                    app_slug: rec.slug.clone(),
                    namespaced_name: format!("app.{}.{}", rec.slug, tool.name),
                    tool: tool.clone(),
                });
            }
        }

        for rec in self.hosted_installer().list_installed() {
            if rec.pinned_nav_rail && !snap.nav_rail.iter().any(|n| n.app_id == rec.app_id) {
                snap.nav_rail.push(ProjectedNavRailApp {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    item_id: format!("hosted-nav-{}", rec.slug),
                    title: rec.name.clone(),
                    icon: rec
                        .manifest
                        .icon_emoji
                        .clone()
                        .unwrap_or_else(|| "🌐".to_string()),
                    order: 120,
                    version: rec.version.clone(),
                    trust_tier: rec.manifest.trust_tier,
                    status: rec.status,
                    pinned: rec.pinned_nav_rail,
                    offline_ready: false,
                });
            }
        }

        snap.nav_rail
            .sort_by(|a, b| (a.order, &a.title, &a.app_id).cmp(&(b.order, &b.title, &b.app_id)));
        snap
    }

    /// Converts installed `.fapp` packages (with canonical `fabushi-app://` entry URIs and
    /// pre-hydrated FAMAP v1 `capability_manifest` metadata so offline `.fapp` tools project
    /// before WebView opens) and installed `hostedUrl` MiniApps into catalog-compatible
    /// [`MiniAppEntry`] items with `is_installed: true`.
    pub fn installed_as_miniapp_entries(&self) -> Vec<MiniAppEntry> {
        let mut entries: Vec<MiniAppEntry> = self
            .installer()
            .list_installed()
            .into_iter()
            .map(|rec| {
                let entry_uri =
                    fabushi_app_entry_uri(&rec.app_id, rec.manifest.entry.web_index.as_deref());
                let ui_schema = self
                    .load_verified_ui_schema(&rec)
                    .unwrap_or_else(|_| synthesize_fallback_schema(&rec.manifest, None));
                let (bot_username, short_name) =
                    super::sanitized_fapp_compat_bot_and_short(&rec);
                let capability_manifest = build_fapp_capability_manifest(
                    self.installer(),
                    &rec,
                    &bot_username,
                    &short_name,
                );
                let bot_user_id = if super::is_official_flagship_record(&rec) {
                    gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID
                } else {
                    0
                };
                let updated_at = rec.updated_at_ms / 1000;
                let capabilities_updated_at =
                    if capability_manifest.is_some() && rec.updated_at_ms > 0 {
                        updated_at.max(1)
                    } else {
                        0
                    };
                MiniAppEntry {
                    app_id: rec.app_id.clone(),
                    bot_user_id,
                    bot_username,
                    bot_display_name: rec.name.clone(),
                    short_name,
                    title: rec.name.clone(),
                    description: rec.manifest.description.clone(),
                    category: rec.manifest.category.clone(),
                    icon_emoji: rec
                        .manifest
                        .icon_emoji
                        .clone()
                        .unwrap_or_else(|| "📦".to_string()),
                    web_url: entry_uri,
                    is_main_app: true,
                    is_installed: rec.status == InstalledAppStatus::Active,
                    has_write_access: rec
                        .granted_capabilities
                        .iter()
                        .any(|c| c == "chat.sendMessage"),
                    peer_types: rec
                        .manifest
                        .compat
                        .as_ref()
                        .map(|c| c.peer_types.clone())
                        .unwrap_or_default(),
                    ui_schema,
                    install_count: 1,
                    mau_count: 1,
                    created_by_nl: false,
                    updated_at,
                    is_recent_used: false,
                    last_launched_at: 0,
                    privacy_policy_url: String::new(),
                    app_tos_accepted: true,
                    header_color: None,
                    background_color: None,
                    direct_chat_id: None,
                    capability_manifest,
                    capabilities_updated_at,
                    ..Default::default()
                }
            })
            .collect();

        for rec in self.hosted_installer().list_installed() {
            if entries.iter().any(|e| e.app_id == rec.app_id) {
                continue;
            }
            let theme_color = rec
                .manifest
                .hosted_web
                .as_ref()
                .and_then(|hw| hw.theme_color.clone());
            entries.push(MiniAppEntry {
                app_id: rec.app_id.clone(),
                bot_user_id: stable_app_color_seed(&rec.app_id) as i64,
                bot_username: String::new(),
                bot_display_name: rec.canonical_origin.clone(),
                short_name: rec.slug.clone(),
                title: rec.name.clone(),
                description: rec.manifest.description.clone(),
                category: rec.manifest.category.clone(),
                icon_emoji: rec
                    .manifest
                    .icon_emoji
                    .clone()
                    .unwrap_or_else(|| "🌐".to_string()),
                web_url: rec.launch_url.clone(),
                is_main_app: true,
                is_installed: rec.status == InstalledAppStatus::Active,
                has_write_access: false,
                peer_types: Vec::new(),
                ui_schema: synthesize_fallback_schema(&rec.manifest, None),
                install_count: 1,
                mau_count: 1,
                created_by_nl: false,
                updated_at: rec.updated_at_ms / 1000,
                is_recent_used: false,
                last_launched_at: 0,
                privacy_policy_url: String::new(),
                app_tos_accepted: true,
                header_color: theme_color,
                background_color: None,
                direct_chat_id: None,
                ..Default::default()
            });
        }

        entries
    }

    /// Dispatches a `/slash` command from `CanonicalComposer` if it matches any active
    /// installed `.fapp`'s `contributions.slashCommands` (e.g. `/dharma 心经 ALL`, `/zen start`).
    pub fn dispatch_slash_command(&self, raw_input: &str) -> Option<SlashCommandDispatchResult> {
        let trimmed = raw_input.trim();
        if !trimmed.starts_with('/') {
            return None;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let raw_cmd = parts.next()?.trim();
        let cmd_token = raw_cmd
            .split('@')
            .next()
            .unwrap_or(raw_cmd)
            .to_ascii_lowercase();
        let args = parts.next().map(str::trim).unwrap_or("").to_string();

        let contributions = self.project_contributions();
        let matched = contributions
            .slash_commands
            .into_iter()
            .find(|c| c.command.to_ascii_lowercase() == cmd_token)?;

        let rec = self.installer().get_installed(&matched.app_id)?;
        if rec.status != InstalledAppStatus::Active {
            return None;
        }

        let mut wasm_verified = false;
        if let Some(wasm_rel) = rec.manifest.entry.logic_wasm.as_deref() {
            if let Ok(asset) = self.installer().resolve_verified_asset(&rec.app_id, wasm_rel) {
                wasm_verified = self.dispatcher().wasm_runtime().validate(&asset.bytes).is_ok();
            }
        }

        let payload = json!({
            "command": matched.command,
            "args": args,
            "handler": matched.handler,
            "wasmVerified": wasm_verified,
            "invokedAtMs": Utc::now().timestamp_millis(),
        });

        let granted_set: BTreeSet<&str> = rec
            .granted_capabilities
            .iter()
            .map(String::as_str)
            .collect();
        if granted_set.contains("ai.tools") {
            let rpc = HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("slash-{}", Utc::now().timestamp_millis()),
                app_id: rec.app_id.clone(),
                method: "ai.emitState".to_string(),
                params: json!({ "state": { "lastSlashCommand": payload } }),
            };
            let _ = super::run_fapp_async(self.dispatcher().dispatch(&rpc));
        }

        let launch_spec = self.prepare_offline_launch(&rec.app_id).ok();
        let status_message = if args.is_empty() {
            format!("已触发 {} ({})", matched.command, matched.app_name)
        } else {
            format!("已触发 {} {} ({})", matched.command, args, matched.app_name)
        };

        Some(SlashCommandDispatchResult {
            app_id: rec.app_id,
            command: matched.command,
            args,
            handler: matched.handler,
            handled: true,
            launch_app: launch_spec.is_some(),
            launch_spec,
            status_message,
            output_json: payload,
        })
    }

    pub(super) fn load_verified_ui_schema(
        &self,
        rec: &InstalledAppRecord,
    ) -> Result<MiniAppUiSchema, InstallerError> {
        if let Some(schema_rel) = rec.manifest.entry.ui_schema.as_deref() {
            let asset = self
                .installer()
                .resolve_verified_asset(&rec.app_id, schema_rel)?;
            if let Ok(parsed) = serde_json::from_slice::<MiniAppUiSchema>(&asset.bytes) {
                return Ok(parsed);
            }
        }
        Ok(synthesize_fallback_schema(&rec.manifest, None))
    }
}

pub(super) fn stable_app_color_seed(app_id: &str) -> u64 {
    let mut hash: u64 = 14695981039346656037;
    for b in app_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash.max(1)
}

pub(super) fn synthesize_fallback_schema(
    manifest: &FabushiAppManifestV1,
    title_override: Option<&str>,
) -> MiniAppUiSchema {
    MiniAppUiSchema {
        title: title_override
            .map(str::to_string)
            .unwrap_or_else(|| manifest.name.clone()),
        subtitle: manifest.description.clone(),
        ..MiniAppUiSchema::default()
    }
}

fn is_flagship_dharma_fapp(rec: &InstalledAppRecord) -> bool {
    super::is_official_flagship_record(rec)
}

fn load_bundled_fapp_famap_manifest(
    installer: &fabushi_harness::apps::FabushiAppInstaller,
    rec: &InstalledAppRecord,
    short_name: &str,
) -> Option<MiniAppCapabilityManifest> {
    const CANDIDATE_PATHS: &[&str] = &[
        "ui/web/.well-known/fabushi-miniapp.json",
        "famap.json",
        ".well-known/fabushi-miniapp.json",
    ];
    for rel_path in CANDIDATE_PATHS {
        let Ok(asset) = installer.resolve_verified_asset(&rec.app_id, rel_path) else {
            continue;
        };
        let Ok(mut parsed) = serde_json::from_slice::<MiniAppCapabilityManifest>(&asset.bytes)
        else {
            continue;
        };
        if parsed.app_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
            parsed.app_id = Some(rec.app_id.clone());
        }
        if parsed
            .short_name
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            parsed.short_name = Some(short_name.to_string());
        }
        if parsed.title.as_deref().is_none_or(|s| s.trim().is_empty()) {
            let clean_title = sanitize_untrusted_text(&rec.name, 120);
            if !clean_title.is_empty() {
                parsed.title = Some(clean_title);
            }
        }
        if parsed
            .description
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            let clean_desc = sanitize_untrusted_text(&rec.manifest.description, 512);
            if !clean_desc.is_empty() {
                parsed.description = Some(clean_desc);
            }
        }
        if parsed.schema_version == 0 {
            parsed.schema_version = FAMAP_MANIFEST_SCHEMA_VERSION;
        }
        return Some(parsed);
    }
    None
}

fn build_fapp_capability_manifest(
    installer: &fabushi_harness::apps::FabushiAppInstaller,
    rec: &InstalledAppRecord,
    _bot_username: &str,
    short_name: &str,
) -> Option<MiniAppCapabilityManifest> {
    if is_flagship_dharma_fapp(rec) {
        let base_origin = rec
            .manifest
            .entry
            .fallback_web_url
            .as_deref()
            .and_then(|u| extract_canonical_origin(u).ok());
        let raw = fabushi_miniapp::fabushi_miniapp_capability_manifest(base_origin.as_deref());
        if let Ok(mut parsed) = serde_json::from_value::<MiniAppCapabilityManifest>(raw) {
            if parsed
                .short_name
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            {
                parsed.short_name = Some(short_name.to_string());
            }
            if parsed.app_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                parsed.app_id = Some(rec.app_id.clone());
            }
            return Some(parsed);
        }
    }

    if let Some(bundled) = load_bundled_fapp_famap_manifest(installer, rec, short_name) {
        return Some(bundled);
    }

    synthesize_fapp_capability_manifest(rec, short_name)
}

fn synthesize_fapp_capability_manifest(
    rec: &InstalledAppRecord,
    short_name: &str,
) -> Option<MiniAppCapabilityManifest> {
    if rec.manifest.contributions.ai_tools.is_empty() {
        return None;
    }
    let has_logic_wasm = rec
        .manifest
        .entry
        .logic_wasm
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_web_index = rec
        .manifest
        .entry
        .web_index
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let mut tools = Vec::with_capacity(rec.manifest.contributions.ai_tools.len());
    for ai_tool in &rec.manifest.contributions.ai_tools {
        let name = ai_tool.name.trim();
        if !is_valid_tool_name(name) {
            continue;
        }
        let risk = ai_tool.risk_level.trim().to_ascii_lowercase();
        let destructive = matches!(risk.as_str(), "high" | "critical" | "destructive");
        let read_only = !destructive
            && !ai_tool.requires_approval
            && (matches!(risk.as_str(), "read_only" | "readonly")
                || name.starts_with("get_")
                || name.starts_with("list_")
                || name.starts_with("read_"));
        let requires_approval = if destructive {
            MiniAppApprovalPolicy::Always
        } else if ai_tool.requires_approval || risk == "medium" {
            MiniAppApprovalPolicy::ConfirmOnce
        } else {
            MiniAppApprovalPolicy::Never
        };
        let requires_ui = ai_tool.requires_ui.unwrap_or(false);
        let exec_mode = ai_tool
            .execution_mode
            .unwrap_or(AiToolExecutionMode::Auto);
        let execution_surface = if !has_logic_wasm
            || requires_ui
            || exec_mode == AiToolExecutionMode::WebMcpOnly
        {
            MiniAppExecutionSurface::WebMcp
        } else if !has_web_index || exec_mode == AiToolExecutionMode::WasmOnly {
            MiniAppExecutionSurface::HeadlessWasm
        } else {
            MiniAppExecutionSurface::Hybrid
        };
        let ui_mode = if execution_surface == MiniAppExecutionSurface::HeadlessWasm
            || (execution_surface == MiniAppExecutionSurface::Hybrid && read_only)
        {
            MiniAppUiMode::Silent
        } else {
            MiniAppUiMode::Pip
        };
        let input_schema = if ai_tool.input_schema.is_object() {
            ai_tool.input_schema.clone()
        } else {
            json!({ "type": "object", "properties": {} })
        };
        let output_schema = ai_tool
            .output_schema
            .is_object()
            .then(|| ai_tool.output_schema.clone());
        let description = sanitize_untrusted_text(&ai_tool.description, 512);
        tools.push(MiniAppToolSpec {
            name: name.to_string(),
            title: name.to_string(),
            description,
            input_schema,
            output_schema,
            annotations: MiniAppToolAnnotations {
                read_only,
                destructive,
                idempotent: read_only,
                open_world: false,
                requires_approval,
            },
            execution_surface,
            ui_mode,
            intents: Vec::new(),
            examples: Vec::new(),
            server_action_path: None,
        });
    }
    if tools.is_empty() {
        return None;
    }

    let mut domain_keywords = Vec::new();
    let mut seen_kw = BTreeSet::new();
    let mut push_kw = |raw: &str| {
        let clean = sanitize_untrusted_text(raw, 64);
        if !clean.is_empty() && seen_kw.insert(clean.to_lowercase()) {
            domain_keywords.push(clean);
        }
    };
    push_kw(&rec.name);
    push_kw(&rec.slug);
    push_kw(short_name);
    push_kw(&rec.manifest.category);
    for cmd in &rec.manifest.contributions.slash_commands {
        push_kw(cmd.command.trim().trim_start_matches('/'));
    }

    let routing_policy = if rec.trust_tier == AppTrustTier::Official {
        MiniAppRoutingPolicy::PrimaryDomainSurface
    } else {
        MiniAppRoutingPolicy::DomainAssist
    };
    let clean_title = sanitize_untrusted_text(&rec.name, 120);
    let clean_desc = sanitize_untrusted_text(&rec.manifest.description, 512);

    Some(MiniAppCapabilityManifest {
        schema_version: FAMAP_MANIFEST_SCHEMA_VERSION,
        app_id: Some(rec.app_id.clone()),
        short_name: Some(short_name.to_string()),
        title: (!clean_title.is_empty()).then_some(clean_title),
        description: (!clean_desc.is_empty()).then_some(clean_desc),
        routing_policy,
        server_action_url: None,
        state_schema: None,
        tools,
        resources: Vec::new(),
        domain_keywords,
        prompt_guidance: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fapp_rpc_fast_path_classification_and_batch_js() {
        // 1. Pure-data allowlist vs strictly excluded UI/AI/auth/payments/chat/workflow methods.
        for allowed in [
            "net.udp.stagePayload",
            "net.udp.stageBegin",
            "net.udp.stageChunk",
            "net.udp.stageCommit",
            "net.udp.stageAbort",
            "net.udp.readStagedSlice",
            "net.udp.send",
            "net.udp.sendBatch",
            "net.udp.loopback",
            "net.udp.fieldBroadcast",
            "storage.get",
            "storage.set",
            "storage.remove",
            "storage.keys",
            "storage.sync.get",
            "net.fetch",
            "host.getContext",
            "host.getCapabilities",
            "host.ping",
        ] {
            assert!(
                is_pure_data_fapp_rpc_method(allowed),
                "expected `{allowed}` to qualify for off-GPUI fast path"
            );
            let env = format!(
                r#"{{"protocol":"fabushi.host.v1","id":"r1","method":"{allowed}","params":{{"big":"{}"}}}}"#,
                "x".repeat(2048)
            );
            assert_eq!(extract_fapp_rpc_method(&env).as_deref(), Some(allowed));
            assert!(try_parse_pure_data_fapp_rpc_method(&env));
        }

        for excluded in [
            "ai.emitState",
            "ai.registerTools",
            "ai.unregisterTools",
            "auth.login",
            "auth.requestScope",
            "payments.requestPayment",
            "payments.requestSubscription",
            "ui.showToast",
            "ui.setHeaderColor",
            "chat.sendCard",
            "workflow.trigger",
            "net.udp",
            "storage",
            "unknown.method",
            "",
        ] {
            assert!(
                !is_pure_data_fapp_rpc_method(excluded),
                "expected `{excluded}` to stay on GPUI path"
            );
            let env = format!(r#"{{"id":"r2","method":"{excluded}","params":{{}}}}"#);
            assert!(!try_parse_pure_data_fapp_rpc_method(&env));
        }
        assert!(!try_parse_pure_data_fapp_rpc_method("not-json"));
        assert!(!try_parse_pure_data_fapp_rpc_method(r#"{"id":"r3"}"#));

        // 2. Fast-path origin validation matches strict pinning and blocks traversal/non-main-frame.
        let prefix = fapp_origin_prefix("com.fabushi.global-dharma").expect("prefix");
        assert_eq!(prefix, "fabushi-app://com.fabushi.global-dharma/");
        assert!(
            validate_fapp_bridge_frame_origin_fast(
                true,
                "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
                Some("com.fabushi.global-dharma"),
                Some(&prefix),
            )
            .is_ok()
        );
        assert!(
            validate_fapp_bridge_frame_origin_fast(
                false,
                "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
                Some("com.fabushi.global-dharma"),
                Some(&prefix),
            )
            .is_err()
        );
        assert!(
            validate_fapp_bridge_frame_origin_fast(
                true,
                "fabushi-app://com.fabushi.other/ui/web/index.html",
                Some("com.fabushi.global-dharma"),
                Some(&prefix),
            )
            .is_err()
        );
        assert!(
            validate_fapp_bridge_frame_origin_fast(
                true,
                "fabushi-app://com.fabushi.global-dharma/../secret.json",
                Some("com.fabushi.global-dharma"),
                Some(&prefix),
            )
            .is_err()
        );
        assert!(
            validate_fapp_bridge_frame_origin_fast(
                true,
                "https://evil.example/index.html",
                Some("com.fabushi.global-dharma"),
                Some(&prefix),
            )
            .is_err()
        );

        // 3. Batch JS builder preserves FIFO order, single-IIFE delivery, and strict XSS escaping.
        assert!(build_fabushi_host_receive_batch_js(&[]).is_empty());
        let single = build_fabushi_host_receive_batch_js(&[r#"{"id":"1","ok":true}"#.to_string()]);
        assert_eq!(
            single,
            build_fabushi_host_receive_js(r#"{"id":"1","ok":true}"#)
        );

        let hostile_a = format!(
            r#"{{"id":"a","ok":true,"payload":"</script><img src=x>&{}{}"}}"#,
            '\u{2028}', '\u{2029}'
        );
        let normal_b = r#"{"id":"b","ok":true,"bytesSent":78800}"#.to_string();
        let batch_js = build_fabushi_host_receive_batch_js(&[hostile_a, normal_b]);
        assert!(batch_js.starts_with("(function(){var list=["));
        assert!(batch_js.contains("__fabushiHostReceive"));
        assert!(batch_js.contains("__FABUSHI_HOST_ON_MESSAGE__"));
        assert!(!batch_js.contains("</script>"));
        assert!(!batch_js.contains('\u{2028}'));
        assert!(!batch_js.contains('\u{2029}'));
        assert!(batch_js.contains("\\u003c/script\\u003e"));
        assert!(batch_js.contains("\\u2028"));
        assert!(batch_js.contains("\\u2029"));
        let pos_a = batch_js.find(r#"\"id\":\"a\""#).expect("a present");
        let pos_b = batch_js.find(r#"\"id\":\"b\""#).expect("b present");
        assert!(pos_a < pos_b, "batch JS must preserve FIFO ordering");

        // 4. FappResponseBatchQueue coalesces bursts into 1 schedule and cleanly re-arms on drain/clear.
        let q = FappResponseBatchQueue::new();
        assert!(q.push_and_should_schedule("r1".to_string()));
        assert!(!q.push_and_should_schedule("r2".to_string()));
        assert!(!q.push_and_should_schedule("r3".to_string()));
        assert_eq!(q.drain_all(), vec!["r1", "r2", "r3"]);
        assert!(q.drain_all().is_empty());
        assert!(q.push_and_should_schedule("r4".to_string()));
        q.clear();
        assert!(q.drain_all().is_empty());
        assert!(q.push_and_should_schedule("r5".to_string()));
        assert_eq!(q.drain_all(), vec!["r5"]);
    }
}

