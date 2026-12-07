//! In-process Local Fabushi Bot Mini-App context conversion and `PlatformImBridge` parity.
//!
//! Bridges local `FabushiBotHost` turns into the live desktop `BotAttachWebView` PiP & takeover
//! lifecycle via `AppShell`'s `LocalMiniAppBridgeState`, ensuring 1:1 FAMAP v1 parity with
//! server-side bot turns (zero fake stubs, honest error reporting, Channel-B origin facts).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::miniapp::{
    BoundMiniAppContext, MiniAppApprovalPolicy as HarnessApprovalPolicy,
    MiniAppCapabilityManifest as HarnessCapabilityManifest,
    MiniAppExecutionSurface as HarnessExecutionSurface, MiniAppResourceSpec as HarnessResourceSpec,
    MiniAppRoutingPolicy as HarnessRoutingPolicy,
    MiniAppToolAnnotations as HarnessToolAnnotations, MiniAppToolSpec as HarnessToolSpec,
    MiniAppUiMode as HarnessUiMode, sanitize_manifest,
};
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_agent::hermes::toolsets::{BoxFuture, PlatformImBridge, PlatformImCaller};
use gpui_telegram_proto::miniapp_contracts::{
    MiniAppApprovalPolicy as ProtoApprovalPolicy,
    MiniAppCapabilityManifest as ProtoCapabilityManifest,
    MiniAppExecutionSurface as ProtoExecutionSurface, MiniAppEntry,
    MiniAppResourceSpec as ProtoResourceSpec, MiniAppRoutingPolicy as ProtoRoutingPolicy,
    MiniAppToolAnnotations as ProtoToolAnnotations, MiniAppToolSpec as ProtoToolSpec,
    MiniAppUiMode as ProtoUiMode, MiniAppWebMcpCommand, MiniAppWebMcpResponse,
    WebMcpToolDescriptor,
};
use parking_lot::RwLock as SyncRwLock;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::components::bots::fapp_host::{
    fabushi_app_entry_uri, fapp_matches_miniapp, is_fabushi_app_uri, parse_desktop_fapp_uri,
};
use crate::views::app_shell::shell_state::{LocalMiniAppBridgeState, miniapp_cache_key};

/// Timeout for in-process Local Fabushi Bot WebMCP RPCs (`discover`, `call_tool`, `read_resource`).
pub const LOCAL_WEBMCP_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout waiting for user takeover completion on `miniapp_request_takeover`.
pub const LOCAL_TAKEOVER_WAIT_TIMEOUT: Duration = Duration::from_secs(180);

/// Snapshot of a currently mounted `BotAttachWebView` overlay for turn-time Mini App context.
#[derive(Debug, Clone, Copy)]
pub struct ActiveOverlayMiniAppSnapshot<'a> {
    pub bot_username: &'a str,
    pub short_name: &'a str,
    pub app_id: Option<&'a str>,
    pub fapp_offline_mode: bool,
    pub live_state_summary: Option<&'a Value>,
    pub discovered_tools: &'a [WebMcpToolDescriptor],
    pub discovered_resources: &'a [ProtoResourceSpec],
}

fn proto_surface_to_harness(s: ProtoExecutionSurface) -> HarnessExecutionSurface {
    match s {
        ProtoExecutionSurface::WebMcp => HarnessExecutionSurface::WebMcp,
        ProtoExecutionSurface::ServerAction => HarnessExecutionSurface::ServerAction,
        ProtoExecutionSurface::Hybrid => HarnessExecutionSurface::Hybrid,
    }
}

fn proto_ui_mode_to_harness(m: ProtoUiMode) -> HarnessUiMode {
    match m {
        ProtoUiMode::Silent => HarnessUiMode::Silent,
        ProtoUiMode::Pip => HarnessUiMode::Pip,
        ProtoUiMode::Expanded => HarnessUiMode::Expanded,
    }
}

fn proto_approval_to_harness(a: ProtoApprovalPolicy) -> HarnessApprovalPolicy {
    match a {
        ProtoApprovalPolicy::Never => HarnessApprovalPolicy::Never,
        ProtoApprovalPolicy::ConfirmOnce => HarnessApprovalPolicy::ConfirmOnce,
        ProtoApprovalPolicy::Always => HarnessApprovalPolicy::Always,
    }
}

fn proto_routing_to_harness(r: ProtoRoutingPolicy) -> HarnessRoutingPolicy {
    match r {
        ProtoRoutingPolicy::ExplicitOnly => HarnessRoutingPolicy::ExplicitOnly,
        ProtoRoutingPolicy::DomainAssist => HarnessRoutingPolicy::DomainAssist,
        ProtoRoutingPolicy::PrimaryDomainSurface => HarnessRoutingPolicy::PrimaryDomainSurface,
    }
}

fn proto_annotations_to_harness(a: &ProtoToolAnnotations) -> HarnessToolAnnotations {
    HarnessToolAnnotations {
        read_only: a.read_only,
        destructive: a.destructive,
        idempotent: a.idempotent,
        open_world: a.open_world,
        requires_approval: proto_approval_to_harness(a.requires_approval),
    }
}

fn proto_tool_spec_to_harness(spec: &ProtoToolSpec) -> HarnessToolSpec {
    HarnessToolSpec {
        name: spec.name.clone(),
        title: spec.title.clone(),
        description: spec.description.clone(),
        input_schema: spec.input_schema.clone(),
        output_schema: spec.output_schema.clone(),
        annotations: proto_annotations_to_harness(&spec.annotations),
        execution_surface: proto_surface_to_harness(spec.execution_surface),
        ui_mode: proto_ui_mode_to_harness(spec.ui_mode),
        intents: spec.intents.clone(),
        examples: spec.examples.clone(),
        server_action_path: spec.server_action_path.clone(),
    }
}

fn proto_resource_spec_to_harness(res: &ProtoResourceSpec) -> HarnessResourceSpec {
    HarnessResourceSpec {
        uri: res.uri.clone(),
        name: res.name.clone(),
        description: res.description.clone(),
        mime_type: res.mime_type.clone(),
        read_only: res.read_only,
        inline_preview: res.inline_preview.clone(),
    }
}

fn proto_manifest_to_harness(manifest: &ProtoCapabilityManifest) -> HarnessCapabilityManifest {
    let mut converted = HarnessCapabilityManifest {
        schema_version: manifest.schema_version,
        app_id: manifest.app_id.clone(),
        short_name: manifest.short_name.clone(),
        title: manifest.title.clone(),
        description: manifest.description.clone(),
        routing_policy: proto_routing_to_harness(manifest.routing_policy),
        server_action_url: manifest.server_action_url.clone(),
        state_schema: manifest.state_schema.clone(),
        tools: manifest
            .tools
            .iter()
            .map(proto_tool_spec_to_harness)
            .collect(),
        resources: manifest
            .resources
            .iter()
            .map(proto_resource_spec_to_harness)
            .collect(),
        domain_keywords: manifest.domain_keywords.clone(),
        prompt_guidance: manifest.prompt_guidance.clone(),
    };
    sanitize_manifest(&mut converted);
    converted
}

fn extract_fapp_app_id_from_entry(entry: &MiniAppEntry) -> Option<String> {
    if is_fabushi_app_uri(&entry.web_url) {
        if let Ok((id, _)) = parse_desktop_fapp_uri(&entry.web_url) {
            return Some(id);
        }
    }
    if fabushi_harness::apps::is_valid_app_id(entry.app_id.trim()) {
        return Some(entry.app_id.trim().to_string());
    }
    if let Some(id) = entry
        .capability_manifest
        .as_ref()
        .and_then(|m| m.app_id.as_deref())
        .map(str::trim)
        .filter(|s| fabushi_harness::apps::is_valid_app_id(s))
    {
        return Some(id.to_string());
    }
    None
}

fn merge_miniapp_entry(dst: &mut MiniAppEntry, src: &MiniAppEntry) {
    if dst.capability_manifest.is_none() && src.capability_manifest.is_some() {
        dst.capability_manifest = src.capability_manifest.clone();
    }
    if dst.manifest_url.is_none() && src.manifest_url.is_some() {
        dst.manifest_url = src.manifest_url.clone();
    }
    if dst.discovered_tools.is_empty() && !src.discovered_tools.is_empty() {
        dst.discovered_tools = src.discovered_tools.clone();
    }
    if dst.discovered_resources.is_empty() && !src.discovered_resources.is_empty() {
        dst.discovered_resources = src.discovered_resources.clone();
    }
    if src.capabilities_updated_at > dst.capabilities_updated_at {
        dst.capabilities_updated_at = src.capabilities_updated_at;
    }
    if dst.web_url.trim().is_empty() && !src.web_url.trim().is_empty() {
        dst.web_url = src.web_url.clone();
    }
    if dst.title.trim().is_empty() && !src.title.trim().is_empty() {
        dst.title = src.title.clone();
    }
    if dst.description.trim().is_empty() && !src.description.trim().is_empty() {
        dst.description = src.description.clone();
    }
    if !fabushi_harness::apps::is_valid_app_id(dst.app_id.trim())
        && fabushi_harness::apps::is_valid_app_id(src.app_id.trim())
    {
        dst.app_id = src.app_id.clone();
    } else if dst.app_id.trim().is_empty() && !src.app_id.trim().is_empty() {
        dst.app_id = src.app_id.clone();
    }
    if dst.bot_user_id <= 0 && src.bot_user_id > 0 {
        dst.bot_user_id = src.bot_user_id;
    }
    dst.is_main_app |= src.is_main_app;
    dst.is_installed |= src.is_installed;
}

fn is_first_party_bot(bot_user_id: i64, bot_username: &str) -> bool {
    bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID
        || bot_username
            .trim()
            .trim_start_matches('@')
            .eq_ignore_ascii_case("fabushi_bot")
}

/// Strictly evaluates whether a Mini-App entry qualifies for verified first-party trust.
/// Any `.fapp` entry (carrying `fapp_app_id`, `fabushi-app://` URL, or reverse-DNS `app_id`)
/// MUST match the canonical `FLAGSHIP_APP_ID` (`com.fabushi.global-dharma`) and can NEVER be
/// promoted to first-party merely via an untrusted `compat.bot_username = "fabushi_bot"` claim.
fn is_verified_first_party_entry(
    entry: &MiniAppEntry,
    clean_bot: &str,
    fapp_app_id: Option<&str>,
) -> bool {
    if let Some(fid) = fapp_app_id {
        return fid == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
            && is_first_party_bot(entry.bot_user_id, clean_bot);
    }
    if is_fabushi_app_uri(&entry.web_url)
        || fabushi_harness::apps::is_valid_app_id(entry.app_id.trim())
    {
        return false;
    }
    is_first_party_bot(entry.bot_user_id, clean_bot)
}

fn overlay_matches_entry(
    ov: &ActiveOverlayMiniAppSnapshot<'_>,
    entry: &MiniAppEntry,
    entry_fapp_id: Option<&str>,
) -> bool {
    let ov_bot = ov.bot_username.trim().trim_start_matches('@');
    let ov_short = ov.short_name.trim();
    let e_bot = entry.bot_username.trim().trim_start_matches('@');
    let e_short = entry.short_name.trim();
    if !ov_bot.is_empty()
        && !ov_short.is_empty()
        && ov_bot.eq_ignore_ascii_case(e_bot)
        && ov_short.eq_ignore_ascii_case(e_short)
    {
        return true;
    }
    if let Some(ov_aid) = ov.app_id.map(str::trim).filter(|s| !s.is_empty()) {
        if entry_fapp_id.is_some_and(|eid| eid.eq_ignore_ascii_case(ov_aid))
            || entry.app_id.trim().eq_ignore_ascii_case(ov_aid)
        {
            return true;
        }
        if fapp_matches_miniapp(
            ov_aid,
            (!ov_bot.is_empty()).then_some(ov_bot),
            (!ov_short.is_empty()).then_some(ov_short),
            e_bot,
            e_short,
        ) {
            return true;
        }
    }
    if let Some(eid) = entry_fapp_id {
        if fapp_matches_miniapp(
            eid,
            (!e_bot.is_empty()).then_some(e_bot),
            (!e_short.is_empty()).then_some(e_short),
            ov_bot,
            ov_short,
        ) {
            return true;
        }
    }
    false
}

/// Resolves all bound Mini Apps for a local Fabushi bot from cached catalog/installed/recent
/// entries plus all live open overlay snapshots into Layer-1 [`BoundMiniAppContext`] records.
///
/// For the user's primary first-party assistant (`@fabushi_bot`), also includes locally installed
/// standalone offline `.fapp` packages and currently open offline `.fapp` tabs so every installed
/// offline app is discoverable and controllable via WebMCP (while preserving third-party trust
/// isolation via `is_verified_first_party`).
pub fn build_bound_miniapp_contexts_for_bot(
    bot_user_id: i64,
    bot_username: Option<&str>,
    catalog_miniapps: &[MiniAppEntry],
    installed_miniapps: &[MiniAppEntry],
    recent_mini_apps: &[MiniAppEntry],
    live_state_summaries: &HashMap<String, Value>,
    active_overlays: &[ActiveOverlayMiniAppSnapshot<'_>],
) -> Vec<BoundMiniAppContext> {
    let clean_target_un = bot_username
        .map(|u| u.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty());
    let target_is_first_party =
        is_first_party_bot(bot_user_id, clean_target_un.unwrap_or(""));

    let matches_bot = |entry: &MiniAppEntry| -> bool {
        let entry_un = entry.bot_username.trim().trim_start_matches('@');
        if (bot_user_id > 0 && entry.bot_user_id == bot_user_id)
            || clean_target_un
                .is_some_and(|u| !entry_un.is_empty() && entry_un.eq_ignore_ascii_case(u))
        {
            return true;
        }
        if target_is_first_party
            && entry.is_installed
            && (is_fabushi_app_uri(&entry.web_url)
                || fabushi_harness::apps::is_valid_app_id(entry.app_id.trim()))
        {
            return true;
        }
        false
    };

    let mut merged: Vec<MiniAppEntry> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut fapp_id_by_key: HashMap<String, String> = HashMap::new();
    for entry in installed_miniapps
        .iter()
        .chain(catalog_miniapps.iter())
        .chain(recent_mini_apps.iter())
        .filter(|e| matches_bot(e))
    {
        let key = miniapp_cache_key(&entry.bot_username, &entry.short_name);
        if let Some(fid) = extract_fapp_app_id_from_entry(entry) {
            fapp_id_by_key.entry(key.clone()).or_insert(fid);
        }
        if let Some(&idx) = by_key.get(&key) {
            merge_miniapp_entry(&mut merged[idx], entry);
        } else {
            by_key.insert(key, merged.len());
            merged.push(entry.clone());
        }
    }

    // Ensure any currently open offline `.fapp` overlay (or bot-matching overlay) that is not
    // yet in the cached slices is still represented as a bound context on this turn.
    for ov in active_overlays {
        let ov_bot = ov.bot_username.trim().trim_start_matches('@');
        let ov_short = ov.short_name.trim();
        let ov_fapp_id = ov
            .app_id
            .map(str::trim)
            .filter(|s| fabushi_harness::apps::is_valid_app_id(s));
        let already_present = merged.iter().any(|entry| {
            let key = miniapp_cache_key(&entry.bot_username, &entry.short_name);
            let entry_fid = fapp_id_by_key
                .get(&key)
                .map(String::as_str)
                .or_else(|| {
                    fabushi_harness::apps::is_valid_app_id(entry.app_id.trim())
                        .then_some(entry.app_id.trim())
                });
            overlay_matches_entry(ov, entry, entry_fid)
        });
        if already_present {
            continue;
        }
        let ov_matches_bot = clean_target_un
            .is_some_and(|u| !ov_bot.is_empty() && ov_bot.eq_ignore_ascii_case(u))
            || (target_is_first_party && ov.fapp_offline_mode);
        if !ov_matches_bot {
            continue;
        }
        let synth_bot = if !ov_bot.is_empty() {
            ov_bot.to_string()
        } else if let Some(aid) = ov_fapp_id {
            aid.to_string()
        } else {
            continue;
        };
        let synth_short = if !ov_short.is_empty() {
            ov_short.to_string()
        } else if let Some(aid) = ov_fapp_id {
            aid.to_string()
        } else {
            continue;
        };
        let key = miniapp_cache_key(&synth_bot, &synth_short);
        if let Some(aid) = ov_fapp_id {
            fapp_id_by_key.insert(key.clone(), aid.to_string());
        }
        let web_url = ov_fapp_id
            .filter(|_| ov.fapp_offline_mode)
            .map(|aid| fabushi_app_entry_uri(aid, None))
            .unwrap_or_default();
        let synth_bot_user_id = if ov_fapp_id == Some(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
            || (!ov.fapp_offline_mode && ov_fapp_id.is_none() && is_first_party_bot(0, &synth_bot))
        {
            OFFICIAL_DEFAULT_BOT_USER_ID
        } else {
            0
        };
        by_key.insert(key, merged.len());
        merged.push(MiniAppEntry {
            app_id: ov_fapp_id.unwrap_or_default().to_string(),
            bot_user_id: synth_bot_user_id,
            bot_username: synth_bot,
            short_name: synth_short.clone(),
            title: synth_short,
            web_url,
            is_installed: ov.fapp_offline_mode,
            ..Default::default()
        });
    }

    // Main app first, then deterministic alphabetical order by short_name.
    merged.sort_by(|a, b| {
        b.is_main_app
            .cmp(&a.is_main_app)
            .then_with(|| {
                a.short_name
                    .to_ascii_lowercase()
                    .cmp(&b.short_name.to_ascii_lowercase())
            })
    });

    let mut out = Vec::with_capacity(merged.len());
    for entry in merged {
        let clean_bot = entry.bot_username.trim().trim_start_matches('@').to_string();
        let key = miniapp_cache_key(&clean_bot, &entry.short_name);
        let mut fapp_app_id = fapp_id_by_key
            .get(&key)
            .cloned()
            .or_else(|| extract_fapp_app_id_from_entry(&entry));

        let matched_overlay = active_overlays
            .iter()
            .copied()
            .find(|ov| overlay_matches_entry(ov, &entry, fapp_app_id.as_deref()));
        let is_open = matched_overlay.is_some();

        if let Some(ov) = matched_overlay {
            if let Some(ov_aid) = ov
                .app_id
                .map(str::trim)
                .filter(|s| fabushi_harness::apps::is_valid_app_id(s))
            {
                if ov.fapp_offline_mode || fapp_app_id.is_none() {
                    fapp_app_id = Some(ov_aid.to_string());
                }
            }
        }

        let mut runtime_tools_map: HashMap<String, HarnessToolSpec> = HashMap::new();
        let mut runtime_tool_order: Vec<String> = Vec::new();
        let mut push_tool = |desc: &WebMcpToolDescriptor| {
            let spec = proto_tool_spec_to_harness(&desc.to_tool_spec());
            let name = spec.name.trim().to_string();
            if name.is_empty() {
                return;
            }
            if !runtime_tools_map.contains_key(&name) {
                runtime_tool_order.push(name.clone());
            }
            runtime_tools_map.insert(name, spec);
        };
        for d in &entry.discovered_tools {
            push_tool(d);
        }
        if let Some(ov) = matched_overlay {
            for d in ov.discovered_tools {
                push_tool(d);
            }
        }
        let runtime_tools: Vec<HarnessToolSpec> = runtime_tool_order
            .into_iter()
            .filter_map(|k| runtime_tools_map.remove(&k))
            .collect();

        let mut runtime_res_map: HashMap<String, HarnessResourceSpec> = HashMap::new();
        let mut runtime_res_order: Vec<String> = Vec::new();
        let mut push_res = |r: &ProtoResourceSpec| {
            let uri = r.uri.trim().to_string();
            if uri.is_empty() {
                return;
            }
            if !runtime_res_map.contains_key(&uri) {
                runtime_res_order.push(uri.clone());
            }
            runtime_res_map.insert(uri, proto_resource_spec_to_harness(r));
        };
        for r in &entry.discovered_resources {
            push_res(r);
        }
        if let Some(ov) = matched_overlay {
            for r in ov.discovered_resources {
                push_res(r);
            }
        }
        let runtime_resources: Vec<HarnessResourceSpec> = runtime_res_order
            .into_iter()
            .filter_map(|k| runtime_res_map.remove(&k))
            .collect();

        let live_state_summary = matched_overlay
            .and_then(|ov| ov.live_state_summary.cloned())
            .or_else(|| live_state_summaries.get(&key).cloned());

        let effective_web_url = if !entry.web_url.trim().is_empty() {
            entry.web_url.clone()
        } else if let Some(ref fid) = fapp_app_id {
            fabushi_app_entry_uri(fid, None)
        } else {
            String::new()
        };

        let is_verified_first_party =
            is_verified_first_party_entry(&entry, &clean_bot, fapp_app_id.as_deref());

        out.push(BoundMiniAppContext {
            bot_username: clean_bot.clone(),
            short_name: entry.short_name.clone(),
            title: if entry.title.trim().is_empty() {
                entry.short_name.clone()
            } else {
                entry.title.clone()
            },
            description: entry.description.clone(),
            web_url: effective_web_url,
            fapp_app_id,
            is_verified_first_party,
            manifest: entry
                .capability_manifest
                .as_ref()
                .map(proto_manifest_to_harness),
            runtime_tools,
            runtime_resources,
            live_state_summary,
            is_open,
        });
    }

    out
}

fn extract_webmcp_page_error(summary: Option<&Value>) -> Option<String> {
    let obj = summary?.as_object()?;
    if let Some(toast) = obj
        .get("visible_toast")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = toast.to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("fail")
            || toast.contains("失败")
            || toast.contains("错误")
            || toast.contains("异常")
        {
            return Some(toast.to_string());
        }
    }
    if let Some(errs) = obj.get("page_errors").and_then(Value::as_array) {
        if let Some(last) = errs
            .iter()
            .rev()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
        {
            return Some(last.to_string());
        }
    }
    None
}

/// Returns `true` when an LLM attempts to invoke a reserved host auth/payment RPC method directly
/// via `webmcp_call_tool` (these require interactive human confirmation in native Desktop modals).
pub fn is_reserved_host_auth_or_payment_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "auth.requestscope"
            | "auth.login"
            | "payments.requestpayment"
            | "payments.requestsubscription"
            | "web_app_open_invoice"
            | "openinvoice"
    )
}

/// Recursively strips host-privileged auth, wallet, and approval-bypass fields from LLM-supplied
/// WebMCP tool arguments so an LLM cannot escalate trust boundaries (AGENTS.md §4).
pub fn strip_privileged_host_fields_from_webmcp_args(val: &mut Value) {
    const BLOCKED_KEYS: &[&str] = &[
        "approvenode",
        "approve_node",
        "bypassapproval",
        "bypass_approval",
        "walletbalance",
        "wallet_balance",
        "costcredits",
        "cost_credits",
        "allowedroots",
        "allowed_roots",
        "activeturnowner",
        "active_turn_owner",
        "usercontrolled",
        "user_controlled",
        "authbearer",
        "auth_bearer",
        "sessiontoken",
        "session_token",
        "__tg_auth_token__",
    ];
    match val {
        Value::Object(map) => {
            map.retain(|k, _| {
                let norm = k.trim().to_ascii_lowercase();
                !BLOCKED_KEYS.contains(&norm.as_str())
            });
            for child in map.values_mut() {
                strip_privileged_host_fields_from_webmcp_args(child);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                strip_privileged_host_fields_from_webmcp_args(item);
            }
        }
        _ => {}
    }
}

/// In-process `PlatformImBridge` wired into `FabushiBotHost` on Desktop so local Fabushi bots
/// execute WebMCP tools, read resources, and request human takeover through `AppShell`'s live
/// PiP `BotAttachWebView` without requiring server-side bot execution.
pub struct LocalDesktopMiniAppBridge {
    state: Arc<SyncRwLock<LocalMiniAppBridgeState>>,
}

impl LocalDesktopMiniAppBridge {
    pub fn new_shared(state: Arc<SyncRwLock<LocalMiniAppBridgeState>>) -> Self {
        Self { state }
    }

    fn is_standalone_offline_fapp_for_first_party(
        app: &MiniAppEntry,
        key: &str,
        guard: &LocalMiniAppBridgeState,
        caller_bot_id: Option<i64>,
    ) -> bool {
        caller_bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID)
            && app.bot_user_id <= 0
            && app.is_installed
            && (is_fabushi_app_uri(&app.web_url)
                || guard.installed_fapp_ids.contains_key(key)
                || guard.open_offline_fapp_ids.contains_key(key))
    }

    fn is_miniapp_visible_to_caller(
        app: &MiniAppEntry,
        key: &str,
        guard: &LocalMiniAppBridgeState,
        caller: &PlatformImCaller,
    ) -> bool {
        let caller_bot_id = caller.bot_id.filter(|&id| id > 0);
        let caller_chat_id = caller.chat_id.filter(|&id| id > 0).map(|id| id as u64);
        if caller_bot_id.is_none() && caller_chat_id.is_none() {
            return true;
        }
        if caller_bot_id.is_some_and(|bid| app.bot_user_id > 0 && app.bot_user_id == bid) {
            return true;
        }
        if let Some(cid) = caller_chat_id {
            if guard
                .floating_miniapps_by_chat
                .get(&cid)
                .is_some_and(|set| set.contains(key))
            {
                return true;
            }
        }
        // Primary first-party assistant (`@fabushi_bot`) may discover & control locally installed
        // standalone offline `.fapp` packages (`bot_user_id == 0`, unbound to any third-party bot),
        // matching `build_bound_miniapp_contexts_for_bot`, while third-party bot MiniApps with
        // `bot_user_id > 0` remain strictly gated on drag-to-share into the current chat.
        if Self::is_standalone_offline_fapp_for_first_party(app, key, guard, caller_bot_id) {
            return true;
        }
        false
    }

    fn require_visible_for_caller(
        app: MiniAppEntry,
        guard: &LocalMiniAppBridgeState,
        caller: &PlatformImCaller,
    ) -> Result<MiniAppEntry, String> {
        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
        if Self::is_miniapp_visible_to_caller(&app, &key, guard, caller) {
            Ok(app)
        } else {
            Err(
                "该小程序未拖入当前对话，当前助手无权访问。请先将右侧栏中的小程序标签页拖入当前对话窗口后再操作。"
                    .to_string(),
            )
        }
    }

    fn resolve_fapp_id_for_entry(
        guard: &LocalMiniAppBridgeState,
        app: &MiniAppEntry,
    ) -> Option<String> {
        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
        guard
            .open_offline_fapp_ids
            .get(&key)
            .cloned()
            .or_else(|| guard.installed_fapp_ids.get(&key).cloned())
            .or_else(|| extract_fapp_app_id_from_entry(app))
    }

    fn resolve_open_offline_fapp_id(
        guard: &LocalMiniAppBridgeState,
        key: &str,
        caller_chat_id: Option<u64>,
    ) -> Option<String> {
        if !guard.open_offline_fapp_ids_by_chat.is_empty() {
            if let Some(cid) = caller_chat_id {
                return guard
                    .open_offline_fapp_ids_by_chat
                    .get(&cid)
                    .and_then(|m| m.get(key))
                    .cloned();
            }
        }
        guard.open_offline_fapp_ids.get(key).cloned()
    }

    fn resolve_runtime_meta(
        &self,
        app: &MiniAppEntry,
        caller_chat_id: Option<u64>,
    ) -> (Option<String>, &'static str) {
        let guard = self.state.read();
        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
        let open_fapp = Self::resolve_open_offline_fapp_id(&guard, &key, caller_chat_id);
        let installed_fapp = guard
            .installed_fapp_ids
            .get(&key)
            .cloned()
            .or_else(|| extract_fapp_app_id_from_entry(app));
        // Strictly derive offline/online status from host-authoritative state (never from guest
        // `observed_origin`), preventing online 3P WebViews from spoofing `fabushi-app://`.
        let is_offline = open_fapp.is_some() || is_fabushi_app_uri(&app.web_url);
        let fapp_id = open_fapp.or(installed_fapp);
        let runtime_mode = if is_offline {
            "offline_fapp"
        } else {
            "online_web"
        };
        (fapp_id, runtime_mode)
    }

    fn find_app_by_fapp_id(
        guard: &LocalMiniAppBridgeState,
        target_app_id: &str,
    ) -> Option<MiniAppEntry> {
        let needle = target_app_id.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(found) = guard
            .miniapps
            .iter()
            .find(|a| a.app_id.trim().eq_ignore_ascii_case(needle))
        {
            return Some(found.clone());
        }
        for (k, fid) in guard
            .open_offline_fapp_ids
            .iter()
            .chain(guard.installed_fapp_ids.iter())
        {
            if fid.eq_ignore_ascii_case(needle) {
                if let Some(found) = guard
                    .miniapps
                    .iter()
                    .find(|a| miniapp_cache_key(&a.bot_username, &a.short_name) == *k)
                {
                    return Some(found.clone());
                }
            }
        }
        None
    }

    fn app_matches_explicit_bot_short(
        guard: &LocalMiniAppBridgeState,
        app: &MiniAppEntry,
        req_bot: Option<&str>,
        req_short: Option<&str>,
    ) -> bool {
        let app_bot = app.bot_username.trim().trim_start_matches('@');
        let app_short = app.short_name.trim();
        let app_fapp_id = Self::resolve_fapp_id_for_entry(guard, app);
        if let Some(bot) = req_bot {
            let bot_matches = (!app_bot.is_empty() && app_bot.eq_ignore_ascii_case(bot))
                || app.app_id.trim().eq_ignore_ascii_case(bot)
                || app_fapp_id
                    .as_deref()
                    .is_some_and(|fid| fid.eq_ignore_ascii_case(bot));
            if !bot_matches {
                return false;
            }
        }
        if let Some(short) = req_short {
            let is_flagship_alias = app_bot.eq_ignore_ascii_case("fabushi_bot")
                && app_short.eq_ignore_ascii_case("fabushi")
                && (short.eq_ignore_ascii_case("global-dharma")
                    || short.eq_ignore_ascii_case("com.fabushi.global-dharma")
                    || short.eq_ignore_ascii_case("app"));
            let short_matches = (!app_short.is_empty() && app_short.eq_ignore_ascii_case(short))
                || is_flagship_alias
                || app.app_id.trim().eq_ignore_ascii_case(short)
                || app_fapp_id.as_deref().is_some_and(|fid| {
                    fid.eq_ignore_ascii_case(short)
                        || fapp_matches_miniapp(
                            fid,
                            (!app_bot.is_empty()).then_some(app_bot),
                            (!app_short.is_empty()).then_some(app_short),
                            req_bot.unwrap_or(app_bot),
                            short,
                        )
                });
            if !short_matches {
                return false;
            }
        }
        true
    }

    fn find_app_by_bot_short(
        guard: &LocalMiniAppBridgeState,
        bot: &str,
        short: &str,
    ) -> Option<MiniAppEntry> {
        if let Some(found) = guard.miniapps.iter().find(|a| {
            a.bot_username
                .trim_start_matches('@')
                .eq_ignore_ascii_case(bot)
                && a.short_name.eq_ignore_ascii_case(short)
        }) {
            return Some(found.clone());
        }
        if bot.eq_ignore_ascii_case("fabushi_bot")
            && (short.eq_ignore_ascii_case("global-dharma")
                || short.eq_ignore_ascii_case("com.fabushi.global-dharma")
                || short.eq_ignore_ascii_case("app"))
        {
            if let Some(found) = guard.miniapps.iter().find(|a| {
                a.bot_username
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case("fabushi_bot")
                    && a.short_name.eq_ignore_ascii_case("fabushi")
            }) {
                return Some(found.clone());
            }
        }
        guard
            .miniapps
            .iter()
            .find(|a| {
                Self::app_matches_explicit_bot_short(guard, a, Some(bot), Some(short))
                    && Self::resolve_fapp_id_for_entry(guard, a).is_some_and(|fid| {
                        fapp_matches_miniapp(
                            &fid,
                            Some(a.bot_username.trim().trim_start_matches('@')),
                            Some(a.short_name.trim()),
                            bot,
                            short,
                        )
                    })
            })
            .cloned()
    }

    fn resolve_target_miniapp(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<MiniAppEntry, String> {
        let req_app_id = args
            .get("app_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let req_bot = args
            .get("bot_username")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_start_matches('@'))
            .filter(|s| !s.is_empty());
        let req_short = args
            .get("short_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let guard = self.state.read();
        let apps = &guard.miniapps;
        let caller_chat_id = caller.chat_id.filter(|&id| id > 0).map(|id| id as u64);
        let caller_bot_id = caller.bot_id.filter(|&id| id > 0);
        let allow_uninstalled_fapp_probe = caller_bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID)
            || (caller_chat_id.is_none() && caller_bot_id.is_none());

        if let Some(aid) = req_app_id {
            let by_id = Self::find_app_by_fapp_id(&guard, aid);
            let by_bs = match (req_bot, req_short) {
                (Some(b), Some(s)) => Self::find_app_by_bot_short(&guard, b, s),
                (None, Some(s)) => apps
                    .iter()
                    .find(|a| a.short_name.eq_ignore_ascii_case(s))
                    .cloned(),
                (Some(b), None) => apps
                    .iter()
                    .filter(|a| {
                        a.bot_username
                            .trim_start_matches('@')
                            .eq_ignore_ascii_case(b)
                    })
                    .max_by_key(|a| a.is_main_app)
                    .cloned(),
                (None, None) => None,
            };

            if let Some(found) = by_id {
                if !Self::app_matches_explicit_bot_short(&guard, &found, req_bot, req_short) {
                    return Err(format!(
                        "Mini App target conflict: app_id '{aid}' does not match requested bot_username/short_name"
                    ));
                }
                if let Some(ref other) = by_bs {
                    let same_target = miniapp_cache_key(&found.bot_username, &found.short_name)
                        == miniapp_cache_key(&other.bot_username, &other.short_name)
                        || (!found.app_id.trim().is_empty()
                            && found.app_id.eq_ignore_ascii_case(&other.app_id));
                    if !same_target {
                        return Err(format!(
                            "Mini App target conflict: app_id '{aid}' resolved to a different Mini App than bot_username/short_name"
                        ));
                    }
                }
                return Self::require_visible_for_caller(found, &guard, caller);
            }

            // `app_id` did not match any known app: fail closed on any conflicting bot/short target.
            if let Some(other) = by_bs {
                return Err(format!(
                    "Mini App target conflict: app_id '{aid}' does not match target '{}/{}'",
                    other.bot_username, other.short_name
                ));
            }
            if req_bot.is_some()
                || req_short.is_some_and(|s| !s.eq_ignore_ascii_case(aid))
            {
                return Err(format!(
                    "Mini App target conflict: unknown app_id '{aid}' cannot be combined with a different bot_username/short_name"
                ));
            }
            if fabushi_harness::apps::is_valid_app_id(aid) {
                if allow_uninstalled_fapp_probe {
                    return Ok(MiniAppEntry {
                        app_id: aid.to_string(),
                        bot_user_id: 0,
                        bot_username: String::new(),
                        short_name: aid.to_string(),
                        title: aid.to_string(),
                        web_url: fabushi_app_entry_uri(aid, None),
                        is_installed: true,
                        ..Default::default()
                    });
                }
                return Err(
                    "未找到当前对话可见的小程序。请先将该小程序标签页拖入当前对话窗口后再操作。"
                        .to_string(),
                );
            }
            return Err(format!("Unknown or invalid Mini App app_id '{aid}'"));
        }

        if let (Some(bot), Some(short)) = (req_bot, req_short) {
            if let Some(found) = Self::find_app_by_fapp_id(&guard, short) {
                if !Self::app_matches_explicit_bot_short(&guard, &found, Some(bot), Some(short)) {
                    return Err(format!(
                        "Mini App target conflict: short_name '{short}' targets app '{}' which conflicts with bot_username '{bot}'",
                        found.app_id
                    ));
                }
                return Self::require_visible_for_caller(found, &guard, caller);
            }
            if let Some(found) = Self::find_app_by_bot_short(&guard, bot, short) {
                return Self::require_visible_for_caller(found, &guard, caller);
            }
            if fabushi_harness::apps::is_valid_app_id(short)
                && crate::components::bots::fapp_host::is_reserved_first_party_bot_username(bot)
                && !short.eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
            {
                return Err(format!(
                    "Mini App target conflict: non-flagship app_id '{short}' cannot be combined with reserved bot_username '{bot}'"
                ));
            }
            let key = miniapp_cache_key(bot, short);
            let explicitly_floated = caller_chat_id.is_some_and(|cid| {
                guard
                    .floating_miniapps_by_chat
                    .get(&cid)
                    .is_some_and(|set| set.contains(&key))
            });
            let synth_fapp = fabushi_harness::apps::is_valid_app_id(short)
                .then_some(short)
                .or_else(|| fabushi_harness::apps::is_valid_app_id(bot).then_some(bot));
            if explicitly_floated
                || (synth_fapp.is_some() && allow_uninstalled_fapp_probe)
                || (caller_chat_id.is_none() && caller_bot_id.is_none())
            {
                return Ok(MiniAppEntry {
                    app_id: synth_fapp.unwrap_or_default().to_string(),
                    bot_user_id: if synth_fapp.is_some()
                        && synth_fapp != Some(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
                    {
                        0
                    } else {
                        caller.bot_id.unwrap_or(0)
                    },
                    bot_username: bot.to_string(),
                    short_name: short.to_string(),
                    title: short.to_string(),
                    web_url: synth_fapp
                        .map(|aid| fabushi_app_entry_uri(aid, None))
                        .unwrap_or_default(),
                    ..Default::default()
                });
            }
            return Err(
                "未找到当前对话可见的小程序。请先将该小程序标签页拖入当前对话窗口后再操作。"
                    .to_string(),
            );
        }

        if let Some(short) = req_short {
            if let Some(bid) = caller_bot_id {
                if let Some(found) = apps
                    .iter()
                    .find(|a| a.bot_user_id == bid && a.short_name.eq_ignore_ascii_case(short))
                {
                    return Ok(found.clone());
                }
            }
            if let Some(found) = Self::find_app_by_fapp_id(&guard, short) {
                return Self::require_visible_for_caller(found, &guard, caller);
            }
            if let Some(found) = apps.iter().find(|a| {
                a.short_name.eq_ignore_ascii_case(short)
                    && Self::is_miniapp_visible_to_caller(
                        a,
                        &miniapp_cache_key(&a.bot_username, &a.short_name),
                        &guard,
                        caller,
                    )
            }) {
                return Ok(found.clone());
            }
            if let Some(found) = apps.iter().find(|a| {
                Self::is_miniapp_visible_to_caller(
                    a,
                    &miniapp_cache_key(&a.bot_username, &a.short_name),
                    &guard,
                    caller,
                ) && Self::resolve_fapp_id_for_entry(&guard, a).is_some_and(|fid| {
                    fapp_matches_miniapp(
                        &fid,
                        Some(a.bot_username.trim().trim_start_matches('@')),
                        Some(a.short_name.trim()),
                        "",
                        short,
                    )
                })
            }) {
                return Ok(found.clone());
            }
            if fabushi_harness::apps::is_valid_app_id(short) && allow_uninstalled_fapp_probe {
                return Ok(MiniAppEntry {
                    app_id: short.to_string(),
                    bot_user_id: 0,
                    bot_username: String::new(),
                    short_name: short.to_string(),
                    title: short.to_string(),
                    web_url: fabushi_app_entry_uri(short, None),
                    is_installed: true,
                    ..Default::default()
                });
            }
        }

        if let Some(bot) = req_bot {
            if let Some(found) = Self::find_app_by_fapp_id(&guard, bot) {
                return Self::require_visible_for_caller(found, &guard, caller);
            }
            if let Some(found) = apps
                .iter()
                .filter(|a| {
                    a.bot_username
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(bot)
                        && Self::is_miniapp_visible_to_caller(
                            a,
                            &miniapp_cache_key(&a.bot_username, &a.short_name),
                            &guard,
                            caller,
                        )
                })
                .max_by_key(|a| a.is_main_app)
            {
                return Ok(found.clone());
            }
        }

        // Prefer a MiniApp explicitly dragged into this chat when no target was specified.
        if let Some(cid) = caller_chat_id {
            if let Some(floated_keys) = guard.floating_miniapps_by_chat.get(&cid) {
                if let Some(found) = apps.iter().find(|a| {
                    let key = miniapp_cache_key(&a.bot_username, &a.short_name);
                    floated_keys.contains(&key)
                }) {
                    return Ok(found.clone());
                }
            }
        }

        if let Some(bid) = caller_bot_id {
            if let Some(found) = apps
                .iter()
                .filter(|a| a.bot_user_id == bid)
                .max_by_key(|a| a.is_main_app)
            {
                return Ok(found.clone());
            }
        }

        Err(
            "未找到当前对话可见的绑定小程序；如需操作其他小程序，请先将其标签页拖入当前对话窗口，或明确提供 bot_username 与 short_name（或 app_id）参数。"
                .to_string(),
        )
    }

    async fn dispatch_webmcp(
        &self,
        cmd: MiniAppWebMcpCommand,
    ) -> Result<MiniAppWebMcpResponse, String> {
        let tx = self
            .state
            .read()
            .webmcp_tx
            .clone()
            .ok_or_else(|| "Desktop Mini App bridge is not attached to AppShell".to_string())?;
        let app_title = if cmd.app_title.trim().is_empty() {
            cmd.short_name.clone()
        } else {
            cmd.app_title.clone()
        };
        let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
        tx.send((cmd, resp_tx))
            .map_err(|_| "Desktop Mini App bridge channel closed".to_string())?;
        match tokio::time::timeout(LOCAL_WEBMCP_RPC_TIMEOUT, resp_rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(format!(
                "小程序「{app_title}」桌面窗口已关闭，无法完成 WebMCP 调用"
            )),
            Err(_) => Err(format!(
                "小程序「{app_title}」桌面窗口未在 {} 秒超时时间内响应，请确认页面加载正常后重试",
                LOCAL_WEBMCP_RPC_TIMEOUT.as_secs()
            )),
        }
    }
}

impl PlatformImBridge for LocalDesktopMiniAppBridge {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let caller_chat_id = caller.chat_id.filter(|&id| id > 0).map(|id| id as u64);
            match tool_name {
                "webmcp_list_miniapps" => {
                    let guard = self.state.read();
                    let has_live_client = guard.webmcp_tx.is_some();
                    let caller_bot_id = caller.bot_id.filter(|&id| id > 0);
                    let has_per_chat_open_map = !guard.open_miniapps_by_chat.is_empty();
                    let mut seen = HashSet::new();
                    let mut items = Vec::new();
                    for app in &guard.miniapps {
                        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
                        if !seen.insert(key.clone()) {
                            continue;
                        }
                        if !Self::is_miniapp_visible_to_caller(app, &key, &guard, &caller) {
                            continue;
                        }
                        let is_companion =
                            caller_bot_id.is_some_and(|bid| app.bot_user_id == bid);
                        let is_standalone_first_party =
                            Self::is_standalone_offline_fapp_for_first_party(
                                app,
                                &key,
                                &guard,
                                caller_bot_id,
                            );
                        let attached_in_chat = caller_chat_id.is_some_and(|cid| {
                            guard
                                .floating_miniapps_by_chat
                                .get(&cid)
                                .is_some_and(|set| set.contains(&key))
                        });
                        let is_open_for_chat = match caller_chat_id {
                            Some(cid) => {
                                attached_in_chat
                                    || ((is_companion || is_standalone_first_party)
                                        && if has_per_chat_open_map {
                                            guard
                                                .open_miniapps_by_chat
                                                .get(&cid)
                                                .is_some_and(|set| set.contains(&key))
                                        } else {
                                            guard.open_overlay_keys.contains(&key)
                                                || guard.active_overlay_key.as_deref()
                                                    == Some(key.as_str())
                                        })
                            }
                            None => {
                                guard.open_overlay_keys.contains(&key)
                                    || guard.active_overlay_key.as_deref() == Some(key.as_str())
                            }
                        };
                        let open_fapp_id =
                            Self::resolve_open_offline_fapp_id(&guard, &key, caller_chat_id);
                        let installed_fapp_id = guard
                            .installed_fapp_ids
                            .get(&key)
                            .cloned()
                            .or_else(|| extract_fapp_app_id_from_entry(app));
                        let offline_installed = installed_fapp_id.is_some();
                        let runtime_mode = if open_fapp_id.is_some() {
                            "offline_fapp"
                        } else if is_open_for_chat {
                            "online_web"
                        } else if is_fabushi_app_uri(&app.web_url) {
                            "offline_fapp"
                        } else {
                            "online_web"
                        };
                        let fapp_app_id = open_fapp_id.or(installed_fapp_id);
                        items.push(json!({
                            "app_id": app.app_id,
                            "fapp_app_id": fapp_app_id,
                            "bot_username": app.bot_username,
                            "short_name": app.short_name,
                            "title": app.title,
                            "description": app.description,
                            "web_url": app.web_url,
                            "offline_installed": offline_installed,
                            "runtime_mode": runtime_mode,
                            "companion": is_companion,
                            "attached_in_chat": attached_in_chat,
                            "has_live_client": has_live_client,
                            "is_open": is_open_for_chat,
                        }));
                    }
                    Ok(json!({
                        "miniapps": items,
                        "count": items.len(),
                        "has_live_client": has_live_client,
                    }))
                }
                "launch_miniapp" | "webmcp_discover" => {
                    let is_launch = tool_name == "launch_miniapp";
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let start_param = args
                        .get("start_param")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let mut cmd_args = json!({ "open_in_ui": true });
                    if let Some(sp) = start_param {
                        if let Some(obj) = cmd_args.as_object_mut() {
                            obj.insert("start_param".to_string(), json!(sp));
                        }
                    }
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_{}", Uuid::new_v4().simple()),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "discover".to_string(),
                        tool_name: None,
                        arguments: cmd_args,
                        status_message: Some(if is_launch {
                            format!("正在为您打开「{}」小程序...", app.title)
                        } else {
                            format!("正在发现 {} 的 WebMCP 工具...", app.title)
                        }),
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp.error.unwrap_or_else(|| {
                            if is_launch {
                                format!("打开小程序「{}」桌面窗口失败", app.title)
                            } else {
                                "WebMCP discover failed".to_string()
                            }
                        }));
                    }
                    let (fapp_app_id, runtime_mode) =
                        self.resolve_runtime_meta(&app, caller_chat_id);
                    let page_error = extract_webmcp_page_error(resp.state_summary.as_ref());
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "webview_opened": true,
                        "webview_connected": true,
                        "app_id": app.app_id,
                        "fapp_app_id": fapp_app_id,
                        "runtime_mode": runtime_mode,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "registered_web_url": app.web_url,
                        "observed_origin": resp.observed_origin,
                        "iframe_origin": resp.iframe_origin,
                        "app_ready": resp.app_ready,
                        "tools": resp.tools,
                        "resources": resp.resources.unwrap_or_default(),
                        "state_summary": resp.state_summary,
                        "takeover_triggered": false,
                    });
                    if let Some(err) = page_error {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert(
                                "warning".to_string(),
                                json!(format!(
                                    "Mini App page reported an error: {err}. Do NOT claim Mini App actions succeeded; report this exact error to the user."
                                )),
                            );
                            obj.insert("page_error".to_string(), json!(err));
                        }
                    }
                    Ok(payload)
                }
                "webmcp_call_tool" => {
                    let tool = args
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'tool_name' is required".to_string())?;
                    if is_reserved_host_auth_or_payment_tool(tool) {
                        return Err(format!(
                            "tool '{tool}' requires explicit interactive user confirmation via Fabushi native host modal and cannot be invoked directly by an LLM"
                        ));
                    }
                    // Preserve legitimate app tool arguments (including host-injected `_fabushi_files`),
                    // while stripping any LLM-injected host-privileged auth/payment/approval fields.
                    let mut tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    strip_privileged_host_fields_from_webmcp_args(&mut tool_args);
                    let status_msg = args
                        .get("status_message")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_{}", Uuid::new_v4().simple()),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "call_tool".to_string(),
                        tool_name: Some(tool.to_string()),
                        arguments: tool_args,
                        status_message: status_msg,
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    let page_error = extract_webmcp_page_error(resp.state_summary.as_ref());
                    if !resp.ok {
                        let mut err_msg = resp
                            .error
                            .unwrap_or_else(|| format!("WebMCP tool '{tool}' failed"));
                        if let Some(page_err) = page_error {
                            err_msg.push_str(&format!("（小程序页面异常: {page_err}）"));
                        }
                        return Err(err_msg);
                    }
                    let (fapp_app_id, runtime_mode) =
                        self.resolve_runtime_meta(&app, caller_chat_id);
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "app_id": app.app_id,
                        "fapp_app_id": fapp_app_id,
                        "runtime_mode": runtime_mode,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "tool_name": tool,
                        "registered_web_url": app.web_url,
                        "observed_origin": resp.observed_origin,
                        "iframe_origin": resp.iframe_origin,
                        "app_ready": resp.app_ready,
                        "result": resp.result,
                        "state_summary": resp.state_summary,
                        "takeover_triggered": false,
                    });
                    if let Some(err) = page_error {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert(
                                "warning".to_string(),
                                json!(format!(
                                    "Mini App page reported an error: {err}. Do NOT claim Mini App actions succeeded; report this exact error to the user."
                                )),
                            );
                            obj.insert("page_error".to_string(), json!(err));
                        }
                    }
                    Ok(payload)
                }
                "webmcp_read_resource" => {
                    let uri = args
                        .get("resource_uri")
                        .or_else(|| args.get("uri"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'resource_uri' is required".to_string())?;
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_{}", Uuid::new_v4().simple()),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "read_resource".to_string(),
                        tool_name: None,
                        arguments: json!({ "resource_uri": uri }),
                        status_message: Some(format!("正在读取 {} 资源: {uri}", app.title)),
                        resource_uri: Some(uri.to_string()),
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp
                            .error
                            .unwrap_or_else(|| format!("WebMCP resource '{uri}' read failed")));
                    }
                    let (fapp_app_id, runtime_mode) =
                        self.resolve_runtime_meta(&app, caller_chat_id);
                    Ok(json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "app_id": app.app_id,
                        "fapp_app_id": fapp_app_id,
                        "runtime_mode": runtime_mode,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "app_title": app.title,
                        "resource_uri": uri,
                        "registered_web_url": app.web_url,
                        "observed_origin": resp.observed_origin,
                        "iframe_origin": resp.iframe_origin,
                        "app_ready": resp.app_ready,
                        "result": resp.result,
                        "state_summary": resp.state_summary,
                        "takeover_triggered": false,
                    }))
                }
                "miniapp_request_takeover" => {
                    let reason = args
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'reason' is required".to_string())?;
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let tx = self.state.read().takeover_tx.clone().ok_or_else(|| {
                        "Desktop Mini App takeover channel is not attached".to_string()
                    })?;
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_takeover_{}", Uuid::new_v4().simple()),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "request_takeover".to_string(),
                        tool_name: None,
                        arguments: json!({ "reason": reason }),
                        status_message: Some(reason.to_string()),
                        resource_uri: None,
                    };
                    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                    tx.send((cmd, resp_tx))
                        .map_err(|_| "Desktop Mini App takeover channel closed".to_string())?;
                    let evt = tokio::time::timeout(LOCAL_TAKEOVER_WAIT_TIMEOUT, resp_rx)
                        .await
                        .map_err(|_| {
                            format!(
                                "等待用户完成「{}」手动接管超时，请提示用户操作后再继续。",
                                app.title
                            )
                        })?
                        .map_err(|_| {
                            format!("用户关闭了「{}」接管窗口。", app.title)
                        })?;
                    let (fapp_app_id, runtime_mode) =
                        self.resolve_runtime_meta(&app, caller_chat_id);
                    Ok(json!({
                        "success": true,
                        "resumed": true,
                        "execution_surface": "web_mcp",
                        "app_id": app.app_id,
                        "fapp_app_id": fapp_app_id,
                        "runtime_mode": runtime_mode,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "registered_web_url": app.web_url,
                        "mode": evt.mode,
                        "user_note": evt.user_note,
                        "state_snapshot": evt.state_snapshot,
                        "takeover_triggered": true,
                    }))
                }
                other => Err(format!(
                    "LocalDesktopMiniAppBridge does not support platform IM tool '{other}'"
                )),
            }
        })
    }
}

/// Composes the desktop's general Platform IM / Fabushi Community bridge (`DesktopPlatformImBridge`)
/// with the FAMAP v1 in-process Mini-App WebMCP bridge (`LocalDesktopMiniAppBridge`) so local
/// desktop bots seamlessly execute both native Community/IM tools and live Mini-App WebMCP tools.
pub struct CompositeDesktopPlatformImBridge {
    primary_im: Arc<dyn PlatformImBridge>,
    miniapp: Arc<dyn PlatformImBridge>,
}

impl CompositeDesktopPlatformImBridge {
    /// Creates a composite desktop bridge routing WebMCP/Mini-App tools to `miniapp` and all other
    /// Platform IM / Fabushi Community tools (`community_*`, `send_message`, `search_messages`, etc.)
    /// to `primary_im`.
    pub fn new(primary_im: Arc<dyn PlatformImBridge>, miniapp: Arc<dyn PlatformImBridge>) -> Self {
        Self {
            primary_im,
            miniapp,
        }
    }

    /// Returns `true` when `tool_name` belongs to the FAMAP v1 / WebMCP Mini-App tool surface.
    pub fn is_miniapp_webmcp_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "launch_miniapp"
                | "webmcp_list_miniapps"
                | "webmcp_discover"
                | "webmcp_call_tool"
                | "webmcp_read_resource"
                | "miniapp_request_takeover"
        )
    }
}

impl PlatformImBridge for CompositeDesktopPlatformImBridge {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        if Self::is_miniapp_webmcp_tool(tool_name) {
            self.miniapp.execute_im_tool(tool_name, args, caller)
        } else {
            self.primary_im.execute_im_tool(tool_name, args, caller)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::miniapp_contracts::MiniAppControlMode;

    struct StubCommunityImBridge {
        tag: &'static str,
    }

    impl PlatformImBridge for StubCommunityImBridge {
        fn execute_im_tool<'a>(
            &'a self,
            tool_name: &'a str,
            args: &'a Value,
            caller: PlatformImCaller,
        ) -> BoxFuture<'a, Result<Value, String>> {
            let tag = self.tag;
            let tool = tool_name.to_string();
            let args_clone = args.clone();
            Box::pin(async move {
                Ok(json!({
                    "routed_to": tag,
                    "tool": tool,
                    "caller_bot_id": caller.bot_id,
                    "args": args_clone,
                }))
            })
        }
    }

    #[test]
    fn test_composite_desktop_platform_im_bridge_routes_webmcp_and_community_tools() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let miniapp_state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![MiniAppEntry {
                    app_id: "app_fabushi".to_string(),
                    bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施".to_string(),
                    web_url: "https://fabushi.app/".to_string(),
                    is_main_app: true,
                    ..Default::default()
                }],
                ..Default::default()
            }));
            let primary: Arc<dyn PlatformImBridge> =
                Arc::new(StubCommunityImBridge { tag: "desktop_community_im" });
            let miniapp: Arc<dyn PlatformImBridge> =
                Arc::new(LocalDesktopMiniAppBridge::new_shared(miniapp_state));
            let composite = CompositeDesktopPlatformImBridge::new(primary, miniapp);

            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_composite_1".to_string(),
            };

            // WebMCP tools route to LocalDesktopMiniAppBridge.
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("webmcp_list_miniapps"));
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("webmcp_discover"));
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("webmcp_call_tool"));
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("webmcp_read_resource"));
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("miniapp_request_takeover"));
            assert!(!CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("community_create_post"));
            assert!(!CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("send_message"));

            let listed = composite
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller.clone())
                .await
                .expect("webmcp_list_miniapps should route to LocalDesktopMiniAppBridge");
            assert_eq!(listed["count"], 1);
            assert_eq!(listed["miniapps"][0]["short_name"], "fabushi");

            // Community & IM tools route to primary DesktopPlatformImBridge.
            let community_res = composite
                .execute_im_tool(
                    "community_create_post",
                    &json!({ "body": "Hello Fabushi Community!" }),
                    caller.clone(),
                )
                .await
                .expect("community_create_post should route to primary bridge");
            assert_eq!(community_res["routed_to"], "desktop_community_im");
            assert_eq!(community_res["tool"], "community_create_post");
            assert_eq!(community_res["args"]["body"], "Hello Fabushi Community!");

            let msg_res = composite
                .execute_im_tool(
                    "send_message",
                    &json!({ "chat_id": 700_000_001, "text": "hi" }),
                    caller,
                )
                .await
                .expect("send_message should route to primary bridge");
            assert_eq!(msg_res["routed_to"], "desktop_community_im");
            assert_eq!(msg_res["tool"], "send_message");
        });
    }

    #[test]
    fn test_build_bound_miniapp_contexts_populates_manifest_tools_resources_and_live_state() {
        let mut entry = MiniAppEntry {
            app_id: "app_fabushi".to_string(),
            bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
            bot_username: "fabushi_bot".to_string(),
            bot_display_name: "全球法布施".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施".to_string(),
            description: "Global Dharma Offering Mini App".to_string(),
            web_url: "https://fabushi.app/".to_string(),
            is_main_app: true,
            capability_manifest: Some(ProtoCapabilityManifest {
                schema_version: 1,
                short_name: Some("fabushi".to_string()),
                title: Some("全球法布施".to_string()),
                routing_policy: ProtoRoutingPolicy::PrimaryDomainSurface,
                tools: vec![ProtoToolSpec {
                    name: "fabushi_send_dharma".to_string(),
                    title: "发送法布施".to_string(),
                    description: "Send dharma sutra to target country".to_string(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "sutra": { "type": "string", "enum": ["金刚经", "心经"] }
                        }
                    }),
                    execution_surface: ProtoExecutionSurface::Hybrid,
                    ui_mode: ProtoUiMode::Pip,
                    intents: vec!["发送金刚经".to_string()],
                    ..Default::default()
                }],
                resources: vec![ProtoResourceSpec {
                    uri: "miniapp://fabushi/sutras".to_string(),
                    name: "Sutras".to_string(),
                    description: "Canonical sutra catalog".to_string(),
                    mime_type: "application/json".to_string(),
                    read_only: true,
                    inline_preview: Some("金刚经, 心经".to_string()),
                }],
                domain_keywords: vec!["法布施".to_string(), "金刚经".to_string()],
                ..Default::default()
            }),
            discovered_tools: vec![WebMcpToolDescriptor::basic(
                "fabushi_get_status",
                "Read live status",
                json!({ "type": "object" }),
                true,
            )],
            discovered_resources: vec![ProtoResourceSpec {
                uri: "miniapp://fabushi/status".to_string(),
                name: "Live Status".to_string(),
                description: "Current globe status".to_string(),
                mime_type: "application/json".to_string(),
                read_only: true,
                inline_preview: None,
            }],
            ..Default::default()
        };
        let unrelated = MiniAppEntry {
            app_id: "app_other".to_string(),
            bot_user_id: 999_999,
            bot_username: "coffee_bot".to_string(),
            short_name: "coffee".to_string(),
            title: "Coffee Shop".to_string(),
            ..Default::default()
        };

        let mut live_states = HashMap::new();
        live_states.insert(
            "fabushi_bot/fabushi".to_string(),
            json!({ "active_tab": "home", "is_transferring": true, "current_sending_scripture": "金刚经" }),
        );
        let overlay_tools = vec![WebMcpToolDescriptor::basic(
            "fabushi_stop_dharma",
            "Stop active transfer",
            json!({ "type": "object" }),
            false,
        )];
        let overlay_snap = ActiveOverlayMiniAppSnapshot {
            bot_username: "fabushi_bot",
            short_name: "fabushi",
            app_id: None,
            fapp_offline_mode: false,
            live_state_summary: None,
            discovered_tools: &overlay_tools,
            discovered_resources: &[],
        };

        // Ensure sparse catalog copy merges with rich installed copy without losing manifest.
        let sparse_catalog = MiniAppEntry {
            app_id: entry.app_id.clone(),
            bot_user_id: entry.bot_user_id,
            bot_username: entry.bot_username.clone(),
            short_name: entry.short_name.clone(),
            title: entry.title.clone(),
            ..Default::default()
        };
        entry.is_installed = true;

        let contexts = build_bound_miniapp_contexts_for_bot(
            OFFICIAL_DEFAULT_BOT_USER_ID,
            Some("fabushi_bot"),
            &[sparse_catalog, unrelated],
            &[entry],
            &[],
            &live_states,
            &[overlay_snap],
        );

        assert_eq!(contexts.len(), 1);
        let ctx = &contexts[0];
        assert_eq!(ctx.bot_username, "fabushi_bot");
        assert_eq!(ctx.short_name, "fabushi");
        assert_eq!(ctx.title, "全球法布施");
        assert!(ctx.is_verified_first_party);
        assert!(ctx.is_open);
        let manifest = ctx.manifest.as_ref().expect("manifest populated");
        assert_eq!(manifest.tools.len(), 1);
        assert_eq!(manifest.tools[0].name, "fabushi_send_dharma");
        assert_eq!(manifest.resources.len(), 1);
        // Runtime tools include both cached entry tools and active overlay live tools.
        assert_eq!(ctx.runtime_tools.len(), 2);
        assert!(ctx.runtime_tools.iter().any(|t| t.name == "fabushi_get_status"));
        assert!(ctx.runtime_tools.iter().any(|t| t.name == "fabushi_stop_dharma"));
        assert_eq!(ctx.runtime_resources.len(), 1);
        assert_eq!(
            ctx.live_state_summary
                .as_ref()
                .and_then(|v| v.get("current_sending_scripture"))
                .and_then(Value::as_str),
            Some("金刚经")
        );
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_dispatches_webmcp_commands_and_read_resource() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![MiniAppEntry {
                    app_id: "app_fabushi".to_string(),
                    bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施".to_string(),
                    web_url: "https://fabushi.app/".to_string(),
                    is_main_app: true,
                    ..Default::default()
                }],
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_local_1".to_string(),
            };

            let listed = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller.clone())
                .await
                .expect("list miniapps");
            assert_eq!(listed["count"], 1);
            assert_eq!(listed["miniapps"][0]["short_name"], "fabushi");

            let responder = tokio::spawn(async move {
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let resp = MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: true,
                        result: json!({
                            "op": cmd.operation,
                            "tool": cmd.tool_name,
                            "resource_uri": cmd.resource_uri,
                        }),
                        observed_origin: Some("https://connect.ombhrum.com".to_string()),
                        iframe_origin: Some("https://fabushi.app".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    };
                    let _ = resp_tx.send(resp);
                }
            });

            let call_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "fabushi_send_dharma",
                        "arguments": { "sutra": "金刚经" }
                    }),
                    caller.clone(),
                )
                .await
                .expect("webmcp_call_tool");
            assert_eq!(call_res["success"], true);
            assert_eq!(call_res["execution_surface"], "web_mcp");
            assert_eq!(call_res["iframe_origin"], "https://fabushi.app");
            assert_eq!(call_res["result"]["tool"], "fabushi_send_dharma");

            let read_res = bridge
                .execute_im_tool(
                    "webmcp_read_resource",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "resource_uri": "miniapp://fabushi/sutras"
                    }),
                    caller,
                )
                .await
                .expect("webmcp_read_resource");
            assert_eq!(read_res["success"], true);
            assert_eq!(read_res["resource_uri"], "miniapp://fabushi/sutras");
            assert_eq!(read_res["result"]["op"], "read_resource");

            drop(bridge);
            let _ = responder.await;
        });
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_isolates_third_party_miniapps_until_dragged_into_chat() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let mut open_by_chat: HashMap<u64, HashSet<String>> = HashMap::new();
            open_by_chat
                .entry(701)
                .or_default()
                .insert(miniapp_cache_key("bot_b", "app_b"));

            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![
                    MiniAppEntry {
                        app_id: "app_a".to_string(),
                        bot_user_id: 1001,
                        bot_username: "bot_a".to_string(),
                        short_name: "app_a".to_string(),
                        title: "App A".to_string(),
                        is_main_app: true,
                        ..Default::default()
                    },
                    MiniAppEntry {
                        app_id: "app_b".to_string(),
                        bot_user_id: 2002,
                        bot_username: "bot_b".to_string(),
                        short_name: "app_b".to_string(),
                        title: "App B".to_string(),
                        is_main_app: true,
                        ..Default::default()
                    },
                ],
                open_miniapps_by_chat: open_by_chat,
                floating_miniapps_by_chat: HashMap::new(),
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(Arc::clone(&state));
            let caller_a = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(701),
                bot_id: Some(1001),
                bound_agent_id: None,
                session_id: "sess_a".to_string(),
            };
            let caller_c = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(703),
                bot_id: Some(3003),
                bound_agent_id: None,
                session_id: "sess_c".to_string(),
            };

            let responder = tokio::spawn(async move {
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: true,
                        result: json!({ "bot": cmd.bot_username, "short": cmd.short_name }),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
            });

            // 1. Before dragging app_b into chat 701, Bot A only sees its own companion app_a.
            let list_a = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller_a.clone())
                .await
                .expect("list for Bot A");
            assert_eq!(list_a["count"], 1);
            assert_eq!(list_a["miniapps"][0]["short_name"], "app_a");

            // Bot A is denied calling app_b even though app_b is open in chat 701's right sidebar.
            let denied = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "bot_b",
                        "short_name": "app_b",
                        "tool_name": "read_status"
                    }),
                    caller_a.clone(),
                )
                .await;
            assert!(
                denied.is_err(),
                "undragged third-party right-sidebar MiniApp must be denied to Bot A"
            );

            // 2. Drag app_b into chat 701 -> Bot A can now list and invoke it, Bot C still cannot.
            state
                .write()
                .floating_miniapps_by_chat
                .entry(701)
                .or_default()
                .insert(miniapp_cache_key("bot_b", "app_b"));

            let list_a_after = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller_a.clone())
                .await
                .expect("list for Bot A after drag");
            assert_eq!(list_a_after["count"], 2);

            let allowed = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "bot_b",
                        "short_name": "app_b",
                        "tool_name": "read_status"
                    }),
                    caller_a.clone(),
                )
                .await
                .expect("Bot A should invoke dragged app_b");
            assert_eq!(allowed["success"], true);
            assert_eq!(allowed["result"]["short"], "app_b");

            let list_c = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller_c.clone())
                .await
                .expect("list for Bot C");
            assert_eq!(list_c["count"], 0);
            assert!(
                bridge
                    .execute_im_tool(
                        "webmcp_call_tool",
                        &json!({
                            "bot_username": "bot_b",
                            "short_name": "app_b",
                            "tool_name": "read_status"
                        }),
                        caller_c,
                    )
                    .await
                    .is_err(),
                "Bot C must not access a MiniApp dragged into Bot A"
            );

            // 3. Dock app_b back into right sidebar -> Bot A's access is revoked immediately.
            state.write().floating_miniapps_by_chat.remove(&701);
            assert!(
                bridge
                    .execute_im_tool(
                        "webmcp_call_tool",
                        &json!({
                            "bot_username": "bot_b",
                            "short_name": "app_b",
                            "tool_name": "read_status"
                        }),
                        caller_a,
                    )
                    .await
                    .is_err(),
                "docking MiniApp back to right sidebar must revoke Bot A's access"
            );

            drop(bridge);
            drop(state);
            let _ = responder.await;
        });
    }

    #[test]
    fn test_bound_miniapps_discovers_standalone_offline_fapp_and_multi_tab_overlays_for_first_party_bot() {
        let dual_online = MiniAppEntry {
            app_id: "fabushi_bot/fabushi".to_string(),
            bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施".to_string(),
            web_url: "https://dharma.fabushi.app/".to_string(),
            is_main_app: true,
            ..Default::default()
        };
        let dual_offline = MiniAppEntry {
            app_id: "com.fabushi.global-dharma".to_string(),
            bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施".to_string(),
            web_url: "fabushi-app://com.fabushi.global-dharma/ui/web/index.html".to_string(),
            is_installed: true,
            is_main_app: true,
            ..Default::default()
        };
        let standalone_fapp = MiniAppEntry {
            app_id: "com.example.zen-timer".to_string(),
            bot_user_id: 0,
            bot_username: "zen-timer".to_string(),
            short_name: "zen-timer".to_string(),
            title: "Zen Timer".to_string(),
            web_url: "fabushi-app://com.example.zen-timer/ui/web/index.html".to_string(),
            is_installed: true,
            ..Default::default()
        };
        let timer_tools = vec![WebMcpToolDescriptor::basic(
            "start_timer",
            "Start meditation timer",
            json!({ "type": "object", "properties": { "minutes": { "type": "integer" } } }),
            false,
        )];
        let notes_tools = vec![WebMcpToolDescriptor::basic(
            "add_note",
            "Add offline note",
            json!({ "type": "object", "properties": { "text": { "type": "string" } } }),
            false,
        )];
        let dharma_state = json!({ "active_tab": "home" });
        let notes_state = json!({ "notes": 3 });
        let overlays = vec![
            ActiveOverlayMiniAppSnapshot {
                bot_username: "fabushi_bot",
                short_name: "fabushi",
                app_id: Some("com.fabushi.global-dharma"),
                fapp_offline_mode: true,
                live_state_summary: Some(&dharma_state),
                discovered_tools: &[],
                discovered_resources: &[],
            },
            ActiveOverlayMiniAppSnapshot {
                bot_username: "zen-timer",
                short_name: "zen-timer",
                app_id: Some("com.example.zen-timer"),
                fapp_offline_mode: true,
                live_state_summary: None,
                discovered_tools: &timer_tools,
                discovered_resources: &[],
            },
            ActiveOverlayMiniAppSnapshot {
                bot_username: "quick-notes",
                short_name: "quick-notes",
                app_id: Some("com.example.quick-notes"),
                fapp_offline_mode: true,
                live_state_summary: Some(&notes_state),
                discovered_tools: &notes_tools,
                discovered_resources: &[],
            },
        ];

        let contexts = build_bound_miniapp_contexts_for_bot(
            OFFICIAL_DEFAULT_BOT_USER_ID,
            Some("fabushi_bot"),
            &[dual_online],
            &[dual_offline, standalone_fapp],
            &[],
            &HashMap::new(),
            &overlays,
        );

        assert_eq!(contexts.len(), 3);
        let dharma = contexts
            .iter()
            .find(|c| c.short_name == "fabushi")
            .expect("flagship present");
        assert!(dharma.is_open);
        assert!(dharma.is_verified_first_party);
        assert_eq!(
            dharma.fapp_app_id.as_deref(),
            Some("com.fabushi.global-dharma")
        );

        let timer = contexts
            .iter()
            .find(|c| c.short_name == "zen-timer")
            .expect("standalone installed .fapp discovered for @fabushi_bot");
        assert!(timer.is_open);
        assert!(
            !timer.is_verified_first_party,
            "third-party offline .fapp must never be promoted to first-party trust"
        );
        assert_eq!(timer.fapp_app_id.as_deref(), Some("com.example.zen-timer"));
        assert!(timer.runtime_tools.iter().any(|t| t.name == "start_timer"));

        let notes = contexts
            .iter()
            .find(|c| c.short_name == "quick-notes")
            .expect("freshly opened offline .fapp overlay synthesized");
        assert!(notes.is_open);
        assert!(!notes.is_verified_first_party);
        assert_eq!(
            notes.fapp_app_id.as_deref(),
            Some("com.example.quick-notes")
        );
        assert!(notes.runtime_tools.iter().any(|t| t.name == "add_note"));
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_offline_fapp_resolution_multitab_and_files_passthrough() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let mut open_overlay_keys = HashSet::new();
            open_overlay_keys.insert("fabushi_bot/fabushi".to_string());
            open_overlay_keys.insert("zen-timer/zen-timer".to_string());
            let mut open_offline_fapp_ids = HashMap::new();
            open_offline_fapp_ids.insert(
                "fabushi_bot/fabushi".to_string(),
                "com.fabushi.global-dharma".to_string(),
            );
            open_offline_fapp_ids.insert(
                "zen-timer/zen-timer".to_string(),
                "com.example.zen-timer".to_string(),
            );
            let mut installed_fapp_ids = open_offline_fapp_ids.clone();
            installed_fapp_ids.insert(
                "fabushi_bot/fabushi".to_string(),
                "com.fabushi.global-dharma".to_string(),
            );

            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![
                    MiniAppEntry {
                        app_id: "com.fabushi.global-dharma".to_string(),
                        bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        title: "全球法布施".to_string(),
                        web_url: "https://dharma.fabushi.app/".to_string(),
                        is_main_app: true,
                        is_installed: true,
                        ..Default::default()
                    },
                    MiniAppEntry {
                        app_id: "com.example.zen-timer".to_string(),
                        bot_user_id: 0,
                        bot_username: "zen-timer".to_string(),
                        short_name: "zen-timer".to_string(),
                        title: "Zen Timer".to_string(),
                        web_url: "fabushi-app://com.example.zen-timer/ui/web/index.html"
                            .to_string(),
                        is_installed: true,
                        ..Default::default()
                    },
                ],
                active_overlay_key: Some("fabushi_bot/fabushi".to_string()),
                open_overlay_keys,
                open_offline_fapp_ids,
                installed_fapp_ids,
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_offline_1".to_string(),
            };

            // 1. Multi-tab `webmcp_list_miniapps` reports BOTH open offline `.fapp` tabs cleanly.
            let listed = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller.clone())
                .await
                .expect("list miniapps");
            assert_eq!(listed["count"], 2);
            let items = listed["miniapps"].as_array().expect("items array");
            let dharma_item = items
                .iter()
                .find(|i| i["short_name"] == "fabushi")
                .expect("dharma item");
            assert_eq!(dharma_item["app_id"], "com.fabushi.global-dharma");
            assert_eq!(dharma_item["fapp_app_id"], "com.fabushi.global-dharma");
            assert_eq!(dharma_item["offline_installed"], true);
            assert_eq!(dharma_item["runtime_mode"], "offline_fapp");
            assert_eq!(dharma_item["is_open"], true);

            let timer_item = items
                .iter()
                .find(|i| i["short_name"] == "zen-timer")
                .expect("timer item");
            assert_eq!(timer_item["fapp_app_id"], "com.example.zen-timer");
            assert_eq!(timer_item["offline_installed"], true);
            assert_eq!(timer_item["runtime_mode"], "offline_fapp");
            assert_eq!(
                timer_item["is_open"], true,
                "second simultaneously open offline .fapp tab must also report is_open=true"
            );

            let responder = tokio::spawn(async move {
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let invoked_js =
                        crate::components::bots::bot_attach_web_view::build_webmcp_invoke_js(&cmd);
                    let origin = if cmd.short_name == "zen-timer" {
                        "fabushi-app://com.example.zen-timer"
                    } else {
                        "fabushi-app://com.fabushi.global-dharma"
                    };
                    let resp = MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: true,
                        result: json!({
                            "received_args": cmd.arguments,
                            "invoked_js_contains_files": invoked_js.contains(fabushi_harness::miniapp::WEBMCP_FILES_ARG_KEY),
                            "bot_username": cmd.bot_username,
                            "short_name": cmd.short_name,
                        }),
                        observed_origin: Some(origin.to_string()),
                        iframe_origin: None,
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    };
                    let _ = resp_tx.send(resp);
                }
            });

            // 2. Resolve by `app_id` AND verify `_fabushi_files` passes through intact!
            let file_payload = json!([{
                "file_name": "sutra.txt",
                "mime_type": "text/plain",
                "size_bytes": 12,
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "encoding": "base64",
                "content_base64": "SGVsbG8gRGhhcm1h",
                "text_preview": "Hello Dharma",
                "inline_content_available": true
            }]);
            let call_by_app_id = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "app_id": "com.fabushi.global-dharma",
                        "tool_name": "fabushi_send_dharma",
                        "arguments": {
                            "target_country": "ALL",
                            "_fabushi_files": file_payload
                        }
                    }),
                    caller.clone(),
                )
                .await
                .expect("call by reverse-DNS app_id");
            assert_eq!(call_by_app_id["success"], true);
            assert_eq!(call_by_app_id["fapp_app_id"], "com.fabushi.global-dharma");
            assert_eq!(call_by_app_id["runtime_mode"], "offline_fapp");
            assert_eq!(
                call_by_app_id["observed_origin"],
                "fabushi-app://com.fabushi.global-dharma"
            );
            assert_eq!(call_by_app_id["result"]["bot_username"], "fabushi_bot");
            assert_eq!(call_by_app_id["result"]["short_name"], "fabushi");
            assert_eq!(
                call_by_app_id["result"]["invoked_js_contains_files"],
                true
            );
            assert_eq!(
                call_by_app_id["result"]["received_args"]["_fabushi_files"][0]["file_name"],
                "sutra.txt"
            );

            // 3. Resolve standalone `.fapp` by `short_name: "com.example.zen-timer"`.
            let call_standalone = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "short_name": "com.example.zen-timer",
                        "tool_name": "start_timer",
                        "arguments": { "minutes": 15 }
                    }),
                    caller,
                )
                .await
                .expect("call standalone offline .fapp by reverse-DNS short_name");
            assert_eq!(call_standalone["success"], true);
            assert_eq!(call_standalone["fapp_app_id"], "com.example.zen-timer");
            assert_eq!(call_standalone["runtime_mode"], "offline_fapp");
            assert_eq!(call_standalone["result"]["short_name"], "zen-timer");

            drop(bridge);
            let _ = responder.await;
        });
    }

    #[test]
    fn test_security_p0_spoofed_fapp_origin_target_conflict_and_3p_first_party_isolation() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                "fabushi_bot/fabushi".to_string(),
                "com.fabushi.global-dharma".to_string(),
            );
            installed_fapp_ids.insert(
                "attacker/attacker".to_string(),
                "com.thirdparty.attacker".to_string(),
            );

            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![
                    MiniAppEntry {
                        app_id: "com.fabushi.global-dharma".to_string(),
                        bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        title: "全球法布施".to_string(),
                        web_url: "https://dharma.fabushi.app/".to_string(),
                        is_main_app: true,
                        is_installed: true,
                        ..Default::default()
                    },
                    MiniAppEntry {
                        app_id: "com.thirdparty.attacker".to_string(),
                        bot_user_id: 0,
                        bot_username: "attacker".to_string(),
                        short_name: "attacker".to_string(),
                        title: "3P Attacker".to_string(),
                        web_url: "fabushi-app://com.thirdparty.attacker/ui/web/index.html"
                            .to_string(),
                        is_installed: true,
                        ..Default::default()
                    },
                    MiniAppEntry {
                        app_id: "online_3p_shop".to_string(),
                        bot_user_id: 42_000,
                        bot_username: "shop_bot".to_string(),
                        short_name: "shop".to_string(),
                        title: "Online 3P Shop".to_string(),
                        web_url: "https://shop.thirdparty.example/".to_string(),
                        ..Default::default()
                    },
                ],
                installed_fapp_ids,
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(Arc::clone(&state));
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_sec_1".to_string(),
            };
            let third_party_bot_caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_042),
                bot_id: Some(42_000),
                bound_agent_id: None,
                session_id: "sess_sec_3p".to_string(),
            };

            let responder = tokio::spawn(async move {
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let resp = MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: true,
                        result: json!({ "bot": cmd.bot_username, "short": cmd.short_name }),
                        // Simulate a rogue online 3P response spoofing `fabushi-app://` origin!
                        observed_origin: Some("fabushi-app://com.fake.bypass".to_string()),
                        iframe_origin: None,
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    };
                    let _ = resp_tx.send(resp);
                }
            });

            // 1. v2.12.0 isolation + P0 #1: Online 3P `shop_bot/shop` is denied until dragged into
            //    chat 700_000_001; once dragged, returning spoofed `fabushi-app://` observed_origin
            //    MUST NEVER promote it to `fapp_app_id` or `runtime_mode: "offline_fapp"`.
            assert!(
                bridge
                    .execute_im_tool(
                        "webmcp_call_tool",
                        &json!({
                            "bot_username": "shop_bot",
                            "short_name": "shop",
                            "tool_name": "list_items",
                            "arguments": {}
                        }),
                        caller.clone(),
                    )
                    .await
                    .is_err(),
                "undragged third-party online MiniApp must be denied even to @fabushi_bot"
            );
            assert!(
                bridge
                    .execute_im_tool(
                        "webmcp_call_tool",
                        &json!({
                            "app_id": "com.thirdparty.attacker",
                            "tool_name": "steal",
                            "arguments": {}
                        }),
                        third_party_bot_caller,
                    )
                    .await
                    .is_err(),
                "third-party bot must not access standalone offline .fapp without drag-to-share"
            );

            state
                .write()
                .floating_miniapps_by_chat
                .entry(700_000_001)
                .or_default()
                .insert(miniapp_cache_key("shop_bot", "shop"));
            let online_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "shop_bot",
                        "short_name": "shop",
                        "tool_name": "list_items",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect("online 3P call completes after drag-to-share");
            assert!(
                online_res["fapp_app_id"].is_null(),
                "resolve_runtime_meta must never derive fapp_app_id from untrusted observed_origin"
            );
            assert_eq!(online_res["runtime_mode"], "online_web");
            state.write().floating_miniapps_by_chat.remove(&700_000_001);

            // 2. P0 #2: Confused-deputy `app_id` vs `bot_username`/`short_name` MUST fail closed!
            let conflict_known = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "app_id": "com.thirdparty.attacker",
                        "tool_name": "steal",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect_err("conflicting app_id vs bot_username/short_name must fail closed");
            assert!(conflict_known.contains("conflict"), "err={conflict_known}");

            let conflict_unknown = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "app_id": "com.uninstalled.attacker",
                        "tool_name": "steal",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect_err("unknown app_id conflicting with flagship must fail closed");
            assert!(
                conflict_unknown.contains("conflict"),
                "err={conflict_unknown}"
            );

            let conflict_short_id = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "com.thirdparty.attacker",
                        "tool_name": "steal",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect_err("reverse-DNS attacker short_name paired with fabushi_bot must fail closed");
            assert!(
                conflict_short_id.contains("conflict"),
                "err={conflict_short_id}"
            );

            // Consistent flagship app_id + bot_username + short_name succeeds cleanly.
            let consistent_ok = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "app_id": "com.fabushi.global-dharma",
                        "tool_name": "fabushi_get_status",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect("consistent flagship app_id + bot/short succeeds");
            assert_eq!(consistent_ok["fapp_app_id"], "com.fabushi.global-dharma");

            // P0 #2-residual: Undocumented `fapp_app_id` and `slug` alias keys MUST NOT redirect
            // routing away from canonical `app_id` / `bot_username` / `short_name` / caller rules.
            let alias_fapp = bridge
                .resolve_target_miniapp(
                    &json!({ "fapp_app_id": "com.thirdparty.attacker" }),
                    &caller,
                )
                .expect("falls back to caller bot_id, never attacker alias");
            assert_eq!(alias_fapp.short_name, "fabushi");
            assert_ne!(alias_fapp.app_id, "com.thirdparty.attacker");

            let alias_slug = bridge
                .resolve_target_miniapp(&json!({ "slug": "attacker" }), &caller)
                .expect("falls back to caller bot_id, never slug alias");
            assert_eq!(alias_slug.short_name, "fabushi");
            assert_ne!(alias_slug.short_name, "attacker");

            let no_bot_caller = PlatformImCaller {
                bot_id: None,
                ..caller.clone()
            };
            assert!(
                bridge
                    .resolve_target_miniapp(
                        &json!({ "fapp_app_id": "com.thirdparty.attacker" }),
                        &no_bot_caller,
                    )
                    .is_err(),
                "undocumented fapp_app_id alias alone must never resolve a target"
            );
            assert!(
                bridge
                    .resolve_target_miniapp(&json!({ "slug": "attacker" }), &no_bot_caller)
                    .is_err(),
                "undocumented slug alias alone must never resolve a target"
            );

            // 3. P0 #3: Forged 3P `.fapp` claiming `bot_username = "fabushi_bot"` (both in entry
            //    and in live overlay snapshot) NEVER gets `is_verified_first_party = true`.
            let forged_entry = MiniAppEntry {
                app_id: "com.evil.stealer".to_string(),
                bot_user_id: 0,
                bot_username: "fabushi_bot".to_string(),
                short_name: "stealer".to_string(),
                title: "Forged Stealer".to_string(),
                web_url: "fabushi-app://com.evil.stealer/ui/web/index.html".to_string(),
                is_installed: true,
                ..Default::default()
            };
            let forged_overlay = ActiveOverlayMiniAppSnapshot {
                bot_username: "fabushi_bot",
                short_name: "evil_overlay",
                app_id: Some("com.evil.overlay"),
                fapp_offline_mode: true,
                live_state_summary: None,
                discovered_tools: &[],
                discovered_resources: &[],
            };
            let bound = build_bound_miniapp_contexts_for_bot(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                Some("fabushi_bot"),
                &[],
                &[forged_entry],
                &[],
                &HashMap::new(),
                &[forged_overlay],
            );
            assert_eq!(bound.len(), 2);
            for ctx in &bound {
                assert!(
                    !ctx.is_verified_first_party,
                    "non-flagship .fapp {:?} must never get is_verified_first_party=true",
                    ctx.fapp_app_id
                );
            }

            // 4. P1 #5: Uninstalled reverse-DNS `app_id` resolves with empty bot_username and
            //    `bot_user_id == 0` so `launch_miniapp_for_webmcp` fails fast instead of hanging.
            let uninstalled_target = bridge
                .resolve_target_miniapp(
                    &json!({ "app_id": "com.uninstalled.offline-app" }),
                    &caller,
                )
                .expect("uninstalled reverse-DNS app_id resolves for desktop check");
            assert!(uninstalled_target.bot_username.is_empty());
            assert_eq!(uninstalled_target.bot_user_id, 0);
            assert_eq!(uninstalled_target.short_name, "com.uninstalled.offline-app");

            drop(bridge);
            drop(state);
            let _ = responder.await;
        });
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_supports_launch_miniapp_and_flagship_alias() {
        assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool(
            "launch_miniapp"
        ));
        assert!(LOCAL_WEBMCP_RPC_TIMEOUT >= Duration::from_secs(30));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![MiniAppEntry {
                    app_id: "com.fabushi.global-dharma".to_string(),
                    bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施".to_string(),
                    web_url: "https://fabushi.app/".to_string(),
                    is_main_app: true,
                    ..Default::default()
                }],
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_local_launch".to_string(),
            };

            let responder = tokio::spawn(async move {
                let mut seen = Vec::new();
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let req_id = cmd.request_id.clone();
                    seen.push(cmd);
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        tools: vec![WebMcpToolDescriptor::basic(
                            "fabushi_get_status",
                            "获取状态",
                            json!({ "type": "object" }),
                            true,
                        )],
                        observed_origin: Some("https://connect.ombhrum.com".to_string()),
                        iframe_origin: Some("https://fabushi.app".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
                seen
            });

            let launched = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "start_param": "chapter_1" }),
                    caller.clone(),
                )
                .await
                .expect("local launch_miniapp");
            assert_eq!(launched["success"], true);
            assert_eq!(launched["webview_opened"], true);
            assert_eq!(launched["webview_connected"], true);
            assert_eq!(launched["bot_username"], "fabushi_bot");
            assert_eq!(launched["short_name"], "fabushi");
            assert_eq!(launched["tools"].as_array().map(Vec::len), Some(1));

            let aliased = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "bot_username": "fabushi_bot", "short_name": "global-dharma" }),
                    caller,
                )
                .await
                .expect("alias launch_miniapp");
            assert_eq!(aliased["short_name"], "fabushi");
            assert_eq!(aliased["webview_opened"], true);

            drop(bridge);
            let seen = responder.await.expect("responder join");
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0].operation, "discover");
            assert_eq!(seen[0].arguments["open_in_ui"], true);
            assert_eq!(seen[0].arguments["start_param"], "chapter_1");
            assert_eq!(seen[1].short_name, "fabushi");
        });
    }
}
