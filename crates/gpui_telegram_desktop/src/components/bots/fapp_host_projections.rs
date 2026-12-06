#![forbid(unsafe_code)]

//! Contribution projections, `/slash` command dispatch, URI helpers, and XSS-safe
//! `fabushi.host.v1` JS bridge framing for [`DesktopFappHost`].

use std::collections::BTreeSet;

use chrono::Utc;
use fabushi_harness::apps::{
    AiToolContribution, AppTrustTier, FABUSHI_APP_URI_SCHEME, FABUSHI_HOST_PROTOCOL_V1,
    FabushiAppManifestV1, HostBridgeRequest, InstalledAppRecord, InstalledAppStatus,
    InstallerError, parse_fabushi_app_uri,
};
use gpui_telegram_proto::miniapp_contracts::{MiniAppEntry, MiniAppUiSchema};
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

        snap.nav_rail
            .sort_by(|a, b| (a.order, &a.title, &a.app_id).cmp(&(b.order, &b.title, &b.app_id)));
        snap
    }

    /// Converts installed `.fapp` packages into catalog-compatible [`MiniAppEntry`] items
    /// with `is_installed: true` and canonical `fabushi-app://` entry URIs.
    pub fn installed_as_miniapp_entries(&self) -> Vec<MiniAppEntry> {
        self.installer()
            .list_installed()
            .into_iter()
            .map(|rec| {
                let entry_uri =
                    fabushi_app_entry_uri(&rec.app_id, rec.manifest.entry.web_index.as_deref());
                let ui_schema = self
                    .load_verified_ui_schema(&rec)
                    .unwrap_or_else(|_| synthesize_fallback_schema(&rec.manifest, None));
                let bot_username = rec
                    .manifest
                    .compat
                    .as_ref()
                    .and_then(|c| c.bot_username.clone())
                    .unwrap_or_else(|| rec.slug.clone());
                let short_name = rec
                    .manifest
                    .compat
                    .as_ref()
                    .and_then(|c| c.short_name.clone())
                    .unwrap_or_else(|| rec.slug.clone());
                MiniAppEntry {
                    app_id: rec.app_id.clone(),
                    bot_user_id: stable_app_color_seed(&rec.app_id) as i64,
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
                    updated_at: rec.updated_at_ms / 1000,
                    is_recent_used: false,
                    last_launched_at: 0,
                    privacy_policy_url: String::new(),
                    app_tos_accepted: true,
                    header_color: None,
                    background_color: None,
                    direct_chat_id: None,
                    ..Default::default()
                }
            })
            .collect()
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
