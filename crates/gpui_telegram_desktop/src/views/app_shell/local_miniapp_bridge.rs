//! In-process Local Fabushi Bot Mini-App context conversion and `PlatformImBridge` parity.
//!
//! Bridges local `FabushiBotHost` turns into the live desktop `BotAttachWebView` PiP & takeover
//! lifecycle via `AppShell`'s `LocalMiniAppBridgeState`, ensuring 1:1 FAMAP v1 parity with
//! server-side bot turns (zero fake stubs, honest error reporting, Channel-B origin facts).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::apps::{
    HeadlessWasmExecutionResult, HeadlessWasmOp, HeadlessWasmOutcome, HeadlessWasmToolRequest,
    InstalledAppStatus,
};
use fabushi_harness::miniapp::{
    BUILTIN_DOM_FALLBACK_TOOLS, BoundMiniAppContext, DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
    HostFileLeaseRegistry, MiniAppApprovalPolicy as HarnessApprovalPolicy,
    MiniAppCapabilityManifest as HarnessCapabilityManifest,
    MiniAppExecutionSurface as HarnessExecutionSurface, MiniAppResourceSpec as HarnessResourceSpec,
    MiniAppRoutingPolicy as HarnessRoutingPolicy,
    MiniAppToolAnnotations as HarnessToolAnnotations, MiniAppToolSpec as HarnessToolSpec,
    MiniAppUiMode as HarnessUiMode, WEBMCP_FILES_ARG_KEY, WEBMCP_HOST_FILE_LEASES_ARG_KEY,
    global_host_file_lease_registry, sanitize_manifest, strip_oversized_inline_content,
};
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_agent::hermes::toolsets::{BoxFuture, PlatformImBridge, PlatformImCaller};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::miniapp_contracts::{
    MiniAppActionRequest, MiniAppApprovalPolicy as ProtoApprovalPolicy,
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

use crate::components::bots::bot_attach_web_view::{
    clear_pending_webmcp_native_upload_paths, register_pending_webmcp_native_upload_paths,
};
use crate::components::bots::fapp_host::{
    DesktopFappHost, fabushi_app_entry_uri, fapp_matches_miniapp, is_fabushi_app_uri,
    parse_desktop_fapp_uri,
};
use crate::views::app_shell::shell_state::{
    LocalFappStateInvalidation, LocalMiniAppBridgeState, miniapp_cache_key,
};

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
        ProtoExecutionSurface::HeadlessWasm => HarnessExecutionSurface::HeadlessWasm,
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

/// Recursively strips `_fabushi_host_file_leases` at any nesting depth inside JSON objects or
/// arrays, returning all extracted non-empty lease IDs so callers can revoke them immediately.
pub(crate) fn strip_host_file_leases_recursive(val: &mut Value) -> Vec<String> {
    fn walk(node: &mut Value, out: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                if let Some(removed) = map.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY) {
                    match removed {
                        Value::Array(arr) => {
                            for item in arr {
                                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    if !out.iter().any(|existing| existing == s) {
                                        out.push(s.to_string());
                                    }
                                }
                            }
                        }
                        Value::String(s) => {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed)
                            {
                                out.push(trimmed.to_string());
                            }
                        }
                        _ => {}
                    }
                }
                for child in map.values_mut() {
                    walk(child, out);
                }
            }
            Value::Array(items) => {
                for item in items.iter_mut() {
                    walk(item, out);
                }
            }
            _ => {}
        }
    }
    let mut extracted = Vec::new();
    walk(val, &mut extracted);
    extracted
}

/// Fails closed if any unstaged `_fabushi_files` attachment exceeds `browser_policy::MAX_UPLOAD_FILE_BYTES`
/// (25 MiB) before dispatching over Tier-2 WebMCP WebView. Attachments backed by zero-copy host
/// staging (`host_staged_available`) or armed native WebView file handles (`native_chooser_armed`)
/// support unlimited file sizes.
pub(crate) fn enforce_tier2_webmcp_file_size_limit(tool_args: &Value) -> Result<(), String> {
    let Some(files) = tool_args.get(WEBMCP_FILES_ARG_KEY).and_then(Value::as_array) else {
        return Ok(());
    };
    for item in files {
        let has_host_streaming = item
            .get("host_staged_available")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || item
                .get("native_chooser_armed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if has_host_streaming {
            continue;
        }
        let size = item.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
        if size > browser_policy::MAX_UPLOAD_FILE_BYTES {
            let name = item
                .get("file_name")
                .and_then(Value::as_str)
                .unwrap_or("attachment");
            return Err(format!(
                "文件「{name}」大小 ({size} bytes) 超过 WebMCP 浏览器传输上限 ({} bytes)，且当前小程序不支持无头 WASM 流式文件句柄",
                browser_policy::MAX_UPLOAD_FILE_BYTES
            ));
        }
    }
    Ok(())
}

/// Parsed offline/online launch routing intent derived from LLM tool arguments
/// (`launch_miniapp`, `webmcp_discover`, `webmcp_call_tool`, `webmcp_read_resource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MiniAppLaunchModeIntent {
    pub prefer_offline: bool,
    pub explicit_offline: bool,
    pub explicit_online: bool,
    pub launch_mode: &'static str,
    pub explicit_app_id: bool,
}

/// Returns `true` when a `start_param` string carries an explicit offline-mode token
/// (e.g. `offline=true`, `offlineMode=true`, `mode=offline`, `prefer_offline=true`).
pub(crate) fn start_param_requests_offline(raw: &str) -> bool {
    raw.split(['&', ';', ',', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            let lower = tok.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "offline"
                    | "offline=true"
                    | "offline=1"
                    | "offlinemode=true"
                    | "offlinemode=1"
                    | "offline_mode=true"
                    | "offline_mode=1"
                    | "mode=offline"
                    | "mode=offline_fapp"
                    | "mode=fapp"
                    | "prefer_offline=true"
                    | "prefer_offline=1"
            )
        })
}

/// Extracts the bare `<app_id>` authority from a `fabushi-app://<app_id>[/path][?query][#frag]`
/// URI (case-insensitive scheme), or returns `raw.trim()` unchanged if it is not a `fabushi-app://` URI.
pub(crate) fn strip_fabushi_app_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if is_fabushi_app_uri(trimmed) {
        let rest = trimmed.get("fabushi-app://".len()..).unwrap_or("");
        rest.split(['/', '?', '#']).next().unwrap_or("").trim()
    } else {
        trimmed
    }
}

/// Parses the shared offline/online wire contract from outer tool arguments.
pub(crate) fn parse_miniapp_launch_mode_intent(args: &Value) -> MiniAppLaunchModeIntent {
    let explicit_offline_bool = args
        .get("offline")
        .or_else(|| args.get("prefer_offline"))
        .and_then(Value::as_bool);
    let kind_raw = args
        .get("kind")
        .or_else(|| args.get("tab_kind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let kind_plugin = kind_raw.is_some_and(|k| {
        k.eq_ignore_ascii_case("plugin")
            || k.eq_ignore_ascii_case("plugins")
            || k.eq_ignore_ascii_case("fapp")
            || k.eq_ignore_ascii_case("offline")
            || k.eq_ignore_ascii_case("offline_plugin")
    });
    let kind_miniapp = kind_raw.is_some_and(|k| {
        k.eq_ignore_ascii_case("miniapp")
            || k.eq_ignore_ascii_case("miniapps")
            || k.eq_ignore_ascii_case("online")
            || k.eq_ignore_ascii_case("web")
            || k.eq_ignore_ascii_case("webapp")
    });
    let mode_raw = args
        .get("mode")
        .or_else(|| args.get("launch_mode"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode_offline = kind_plugin
        || mode_raw.is_some_and(|m| {
            m.eq_ignore_ascii_case("offline")
                || m.eq_ignore_ascii_case("offline_fapp")
                || m.eq_ignore_ascii_case("fapp")
                || m.eq_ignore_ascii_case("plugin")
        });
    let mode_online = kind_miniapp
        || mode_raw.is_some_and(|m| {
            m.eq_ignore_ascii_case("online")
                || m.eq_ignore_ascii_case("online_web")
                || m.eq_ignore_ascii_case("web")
                || m.eq_ignore_ascii_case("miniapp")
        });
    let raw_app_id = args
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let app_id_is_fapp_uri = raw_app_id.is_some_and(is_fabushi_app_uri);
    let explicit_app_id = raw_app_id
        .map(strip_fabushi_app_uri_prefix)
        .is_some_and(|aid| aid.contains('.') && fabushi_harness::apps::is_valid_app_id(aid));
    let short_is_fapp_uri = args
        .get("short_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(is_fabushi_app_uri);
    let sp_offline = args
        .get("start_param")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(start_param_requests_offline);

    let explicit_online = mode_online || explicit_offline_bool == Some(false);
    let explicit_offline = !explicit_online
        && (kind_plugin
            || explicit_offline_bool == Some(true)
            || mode_offline
            || short_is_fapp_uri
            || app_id_is_fapp_uri
            || sp_offline);
    let prefer_offline = !explicit_online && (explicit_offline || explicit_app_id);
    let launch_mode = if explicit_online {
        "online"
    } else if prefer_offline {
        "offline"
    } else {
        "auto"
    };

    MiniAppLaunchModeIntent {
        prefer_offline,
        explicit_offline,
        explicit_online,
        launch_mode,
        explicit_app_id,
    }
}

/// Parsed tab placement & kind intent from bot tool arguments (`open_in`, `tab_id`, `kind`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MiniAppTabIntent {
    pub open_in: Option<String>,
    pub target_tab_id: Option<String>,
    pub tab_kind: Option<String>,
}

impl MiniAppTabIntent {
    pub fn targets_explicit_ui_tab(&self) -> bool {
        self.target_tab_id.is_some() || self.open_in.is_some()
    }
}

pub(crate) fn parse_miniapp_tab_intent(args: &Value) -> MiniAppTabIntent {
    let open_in = args
        .get("open_in")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let target_tab_id = args
        .get("tab_id")
        .or_else(|| args.get("target_tab_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tab_kind = args
        .get("kind")
        .or_else(|| args.get("tab_kind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .filter(|k| k != "auto" && k != "all");
    MiniAppTabIntent {
        open_in,
        target_tab_id,
        tab_kind,
    }
}

/// Injects the shared offline/online launch routing wire fields into a `MiniAppWebMcpCommand`
/// arguments JSON object.
pub(crate) fn inject_webmcp_launch_mode_meta(
    cmd_args: &mut Value,
    intent: MiniAppLaunchModeIntent,
) {
    if let Some(obj) = cmd_args.as_object_mut() {
        obj.insert("prefer_offline".to_string(), json!(intent.prefer_offline));
        obj.insert(
            "explicit_offline".to_string(),
            json!(intent.explicit_offline),
        );
        obj.insert("launch_mode".to_string(), json!(intent.launch_mode));
        obj.insert("explicit_app_id".to_string(), json!(intent.explicit_app_id));
    }
}

/// Injects bot-chosen tab placement & kind metadata into a `MiniAppWebMcpCommand` arguments object.
pub(crate) fn inject_webmcp_tab_meta(cmd_args: &mut Value, tab_intent: &MiniAppTabIntent) {
    if let Some(obj) = cmd_args.as_object_mut() {
        if let Some(ref open_in) = tab_intent.open_in {
            obj.insert("open_in".to_string(), json!(open_in));
        }
        if let Some(ref tid) = tab_intent.target_tab_id {
            obj.insert("target_tab_id".to_string(), json!(tid));
        }
        if let Some(ref tk) = tab_intent.tab_kind {
            obj.insert("tab_kind".to_string(), json!(tk));
        }
    }
}

/// Strips Desktop/Server WebMCP routing-only metadata keys before forwarding `call_tool`
/// arguments to a MiniApp's JS handler or Headless WASM plugin (preserving any app-owned
/// parameters such as `mode`).
pub(crate) fn strip_webmcp_routing_meta_keys(val: &mut Value) {
    if let Some(obj) = val.as_object_mut() {
        obj.remove("prefer_offline");
        obj.remove("explicit_offline");
        obj.remove("launch_mode");
        obj.remove("explicit_app_id");
        obj.remove("open_in_ui");
        obj.remove("open_in");
        obj.remove("target_tab_id");
        obj.remove("tab_kind");
        obj.remove("explicit_launch");
        obj.remove("_fabushi_bound_tab_id");
        obj.remove("_fabushi_target_offline");
    }
}

/// In-process `PlatformImBridge` wired into `FabushiBotHost` on Desktop so local Fabushi bots
/// execute WebMCP tools, read resources, and request human takeover through `AppShell`'s live
/// PiP `BotAttachWebView` without requiring server-side bot execution.
pub struct LocalDesktopMiniAppBridge {
    state: Arc<SyncRwLock<LocalMiniAppBridgeState>>,
    client: Option<Arc<TelegramClient>>,
    active_takeovers: Arc<SyncRwLock<HashMap<String, Arc<tokio::sync::Notify>>>>,
}

struct LocalTakeoverScopeGuard {
    active_takeovers: Arc<SyncRwLock<HashMap<String, Arc<tokio::sync::Notify>>>>,
    key: String,
}

impl Drop for LocalTakeoverScopeGuard {
    fn drop(&mut self) {
        if let Some(notify) = self.active_takeovers.write().remove(&self.key) {
            notify.notify_waiters();
        }
    }
}

impl LocalDesktopMiniAppBridge {
    pub fn new_shared(state: Arc<SyncRwLock<LocalMiniAppBridgeState>>) -> Self {
        Self {
            state,
            client: None,
            active_takeovers: Arc::new(SyncRwLock::new(HashMap::new())),
        }
    }

    pub fn with_client(mut self, client: Arc<TelegramClient>) -> Self {
        self.client = Some(client);
        self
    }

    /// Marks manual user takeover active for `(bot_username, short_name)` so concurrent or
    /// follow-up local WebMCP calls pause cleanly until takeover ends.
    pub fn mark_takeover_active(&self, bot_username: &str, short_name: &str) {
        let key = miniapp_cache_key(bot_username, short_name);
        if key.trim().is_empty() || key == "/" {
            return;
        }
        self.active_takeovers
            .write()
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Notify::new()));
    }

    /// Clears active manual user takeover for `(bot_username, short_name)` and wakes any paused
    /// local WebMCP callers.
    pub fn mark_takeover_finished(&self, bot_username: &str, short_name: &str) {
        let key = miniapp_cache_key(bot_username, short_name);
        if let Some(notify) = self.active_takeovers.write().remove(&key) {
            notify.notify_waiters();
        }
    }

    /// Pauses local WebMCP dispatch while the user holds manual takeover on this Mini App.
    pub async fn wait_if_user_taking_over(
        &self,
        bot_username: &str,
        short_name: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let key = miniapp_cache_key(bot_username, short_name);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notify_opt = self.active_takeovers.read().get(&key).cloned();
            let Some(notify) = notify_opt else {
                return Ok(());
            };
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            // Re-check under read lock after eagerly registering the waiter to prevent lost wakeups.
            if !self.active_takeovers.read().contains_key(&key) {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "小程序「{bot_username}/{short_name}」正由用户手动接管中，等待接管结束超时（{}秒）",
                    timeout.as_secs()
                ));
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return Err(format!(
                    "小程序「{bot_username}/{short_name}」正由用户手动接管中，等待接管结束超时（{}秒）",
                    timeout.as_secs()
                ));
            }
        }
    }

    async fn try_server_action_fallback(
        &self,
        app: &MiniAppEntry,
        action_type: &str,
        widget_id: Option<String>,
        value: Option<Value>,
        data: Option<String>,
        query_id: Option<String>,
        chat_id: Option<i64>,
    ) -> Result<Value, String> {
        let client = self.client.as_ref().ok_or_else(|| {
            "Desktop HTTP MiniApp action client is not attached for server_action fallback"
                .to_string()
        })?;
        let (epoch, token) = client.snapshot_pinned_session().map_err(|e| {
            format!("Sign in required for server_action fallback on '{}': {e}", app.title)
        })?;
        let req = MiniAppActionRequest {
            action_type: action_type.to_string(),
            query_id,
            widget_id,
            value,
            data,
            prompt: None,
            chat_id,
        };
        let resp = client
            .send_mini_app_action_with_token(
                &token,
                epoch,
                app.bot_username.trim().trim_start_matches('@'),
                app.short_name.trim(),
                &req,
            )
            .await
            .map_err(|e| format!("MiniApp server action '{action_type}' failed: {e}"))?;
        Ok(json!({
            "success": resp.ok,
            "mode": "server_action",
            "execution_surface": "server_action",
            "app_id": app.app_id,
            "bot_username": app.bot_username,
            "short_name": app.short_name,
            "app_title": app.title,
            "action_type": action_type,
            "registered_web_url": app.web_url,
            "state": resp.state_json,
            "toast": resp.toast,
            "ai_reply": resp.ai_reply,
            "companion_bot_message": resp.companion_bot_message,
            "companion_chat_id": resp.companion_chat_id,
            "close_app": resp.close_app,
            "takeover_triggered": false,
        }))
    }

    fn is_verified_flagship_entry(
        app: &MiniAppEntry,
        key: &str,
        guard: &LocalMiniAppBridgeState,
    ) -> bool {
        let fapp_id = guard
            .open_offline_fapp_ids
            .get(key)
            .cloned()
            .or_else(|| guard.installed_fapp_ids.get(key).cloned())
            .or_else(|| extract_fapp_app_id_from_entry(app));
        if let Some(ref fid) = fapp_id {
            if !fid.eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID) {
                return false;
            }
            return true;
        }
        let clean_bot = app.bot_username.trim().trim_start_matches('@');
        let clean_short = app.short_name.trim();
        clean_bot.eq_ignore_ascii_case("fabushi_bot")
            && (clean_short.eq_ignore_ascii_case("fabushi")
                || clean_short.eq_ignore_ascii_case("global-dharma"))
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
        // The verified official flagship (`com.fabushi.global-dharma` / `@fabushi_bot/fabushi`)
        // is accessible to BOTH its server-assigned companion `@fabushi_bot` (`app.bot_user_id`)
        // AND the primary first-party assistant (`OFFICIAL_DEFAULT_BOT_USER_ID == 777_000`),
        // while ALL third-party / custom bots remain strictly isolated unless dragged into chat.
        if caller_bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID)
            && Self::is_verified_flagship_entry(app, key, guard)
        {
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
        // Primary first-party assistant (`OFFICIAL_DEFAULT_BOT_USER_ID`) may discover & control
        // locally installed standalone offline `.fapp` packages (`bot_user_id == 0`, unbound to
        // any third-party bot), matching `build_bound_miniapp_contexts_for_bot`, while third-party
        // bot MiniApps with `bot_user_id > 0` remain strictly gated on drag-to-share into the chat.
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
        let needle = strip_fabushi_app_uri_prefix(target_app_id);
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
        let norm_req_bot = req_bot.map(strip_fabushi_app_uri_prefix);
        if let Some(bot) = norm_req_bot {
            if bot.is_empty() {
                return false;
            }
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
            let short = strip_fabushi_app_uri_prefix(short);
            if short.is_empty() {
                return false;
            }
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
                            norm_req_bot.unwrap_or(app_bot),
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
        let short = strip_fabushi_app_uri_prefix(short);
        if short.is_empty() {
            return None;
        }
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
        let req_tab_id = args
            .get("tab_id")
            .or_else(|| args.get("target_tab_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let guard = self.state.read();
        let apps = &guard.miniapps;
        let caller_chat_id = caller.chat_id.filter(|&id| id > 0).map(|id| id as u64);
        let caller_bot_id = caller.bot_id.filter(|&id| id > 0);
        let allow_uninstalled_fapp_probe = caller_bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID)
            || (caller_chat_id.is_none() && caller_bot_id.is_none());

        // When the bot addresses an open tab solely by `tab_id` (e.g. `webmcp_call_tool(tab_id=...)`
        // or `webmcp_discover(tab_id=...)`), resolve strictly from this chat's open tab snapshot.
        if req_app_id.is_none() && req_bot.is_none() && req_short.is_none() {
            if let Some(tid) = req_tab_id {
                let scoped_tabs = match caller_chat_id {
                    Some(cid) => guard.open_tabs_by_chat.get(&cid),
                    None => guard
                        .open_tabs_by_chat
                        .get(&0)
                        .or_else(|| guard.open_tabs_by_chat.values().next()),
                };
                if let Some(tab) = scoped_tabs.and_then(|ts| {
                    ts.iter()
                        .find(|t| t.tab_id == tid || t.window_id.as_deref() == Some(tid))
                }) {
                    if let Some(aid) = tab.app_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        if let Some(found) = Self::find_app_by_fapp_id(&guard, aid) {
                            return Ok(found);
                        }
                    }
                    if !tab.bot_username.trim().is_empty() && !tab.short_name.trim().is_empty() {
                        if let Some(found) =
                            Self::find_app_by_bot_short(&guard, &tab.bot_username, &tab.short_name)
                        {
                            return Ok(found);
                        }
                    }
                    return Ok(MiniAppEntry {
                        app_id: tab.app_id.clone().unwrap_or_default(),
                        bot_user_id: caller.bot_id.unwrap_or(0),
                        bot_username: tab.bot_username.clone(),
                        short_name: tab.short_name.clone(),
                        title: tab.title.clone(),
                        web_url: tab.url.clone(),
                        is_installed: tab.kind == "plugin",
                        ..Default::default()
                    });
                }
                return Err(format!(
                    "未在当前会话找到标签页 '{tid}'；请先调用 webmcp_tabs(action=\"list\") 查看当前会话打开的标签页。"
                ));
            }
        }

        if let Some(aid) = req_app_id {
            let aid_norm = strip_fabushi_app_uri_prefix(aid);
            if aid_norm.is_empty() {
                return Err(format!("Unknown or invalid Mini App app_id '{aid}'"));
            }
            let by_id = Self::find_app_by_fapp_id(&guard, aid_norm);
            let by_bs = match (req_bot, req_short) {
                (Some(b), Some(s)) => Self::find_app_by_bot_short(&guard, b, s),
                (None, Some(s)) => {
                    let s_norm = strip_fabushi_app_uri_prefix(s);
                    (!s_norm.is_empty()).then(|| {
                        apps.iter()
                            .find(|a| {
                                a.short_name.eq_ignore_ascii_case(s_norm)
                                    || a.app_id.trim().eq_ignore_ascii_case(s_norm)
                            })
                            .cloned()
                    })
                    .flatten()
                }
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
                || req_short.is_some_and(|s| !strip_fabushi_app_uri_prefix(s).eq_ignore_ascii_case(aid_norm))
            {
                return Err(format!(
                    "Mini App target conflict: unknown app_id '{aid}' cannot be combined with a different bot_username/short_name"
                ));
            }
            if fabushi_harness::apps::is_valid_app_id(aid_norm) {
                if allow_uninstalled_fapp_probe {
                    return Ok(MiniAppEntry {
                        app_id: aid_norm.to_string(),
                        bot_user_id: 0,
                        bot_username: String::new(),
                        short_name: aid_norm.to_string(),
                        title: aid_norm.to_string(),
                        web_url: fabushi_app_entry_uri(aid_norm, None),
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
            let short_norm = strip_fabushi_app_uri_prefix(short);
            let bot_norm = strip_fabushi_app_uri_prefix(bot);
            if !short_norm.is_empty() {
                if let Some(found) = Self::find_app_by_fapp_id(&guard, short_norm) {
                    if !Self::app_matches_explicit_bot_short(&guard, &found, Some(bot), Some(short))
                    {
                        return Err(format!(
                            "Mini App target conflict: short_name '{short}' targets app '{}' which conflicts with bot_username '{bot}'",
                            found.app_id
                        ));
                    }
                    return Self::require_visible_for_caller(found, &guard, caller);
                }
            }
            if let Some(found) = Self::find_app_by_bot_short(&guard, bot, short_norm) {
                return Self::require_visible_for_caller(found, &guard, caller);
            }
            if fabushi_harness::apps::is_valid_app_id(short_norm)
                && crate::components::bots::fapp_host::is_reserved_first_party_bot_username(bot)
                && !short_norm.eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
            {
                return Err(format!(
                    "Mini App target conflict: non-flagship app_id '{short}' cannot be combined with reserved bot_username '{bot}'"
                ));
            }
            let eff_short = if short_norm.is_empty() {
                short
            } else {
                short_norm
            };
            let key = miniapp_cache_key(bot, eff_short);
            let explicitly_floated = caller_chat_id.is_some_and(|cid| {
                guard
                    .floating_miniapps_by_chat
                    .get(&cid)
                    .is_some_and(|set| set.contains(&key))
            });
            let synth_fapp = fabushi_harness::apps::is_valid_app_id(short_norm)
                .then_some(short_norm)
                .or_else(|| fabushi_harness::apps::is_valid_app_id(bot_norm).then_some(bot_norm));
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
                    short_name: eff_short.to_string(),
                    title: eff_short.to_string(),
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
            let short_norm = strip_fabushi_app_uri_prefix(short);
            if !short_norm.is_empty() {
                if let Some(bid) = caller_bot_id {
                    if let Some(found) = apps.iter().find(|a| {
                        a.bot_user_id == bid && a.short_name.eq_ignore_ascii_case(short_norm)
                    }) {
                        return Ok(found.clone());
                    }
                }
                if let Some(found) = Self::find_app_by_fapp_id(&guard, short_norm) {
                    return Self::require_visible_for_caller(found, &guard, caller);
                }
                if let Some(found) = apps.iter().find(|a| {
                    a.short_name.eq_ignore_ascii_case(short_norm)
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
                            short_norm,
                        )
                    })
                }) {
                    return Ok(found.clone());
                }
                if fabushi_harness::apps::is_valid_app_id(short_norm) && allow_uninstalled_fapp_probe
                {
                    return Ok(MiniAppEntry {
                        app_id: short_norm.to_string(),
                        bot_user_id: 0,
                        bot_username: String::new(),
                        short_name: short_norm.to_string(),
                        title: short_norm.to_string(),
                        web_url: fabushi_app_entry_uri(short_norm, None),
                        is_installed: true,
                        ..Default::default()
                    });
                }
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
            if bid == OFFICIAL_DEFAULT_BOT_USER_ID {
                if let Some(found) = apps.iter().find(|a| {
                    let key = miniapp_cache_key(&a.bot_username, &a.short_name);
                    Self::is_verified_flagship_entry(a, &key, &guard)
                }) {
                    return Ok(found.clone());
                }
            }
        }

        Err(
            "未找到当前对话可见的绑定小程序；如需操作其他小程序，请先将其标签页拖入当前对话窗口，或明确提供 bot_username 与 short_name（或 app_id）参数。"
                .to_string(),
        )
    }

    fn is_builtin_dom_fallback_tool(tool_name: &str) -> bool {
        let clean = tool_name.trim();
        BUILTIN_DOM_FALLBACK_TOOLS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(clean))
    }

    fn tool_explicitly_requires_ui(
        app: &MiniAppEntry,
        tool_name: &str,
        tool_args: &Value,
        outer_args: &Value,
    ) -> bool {
        if outer_args.get("open_in_ui").and_then(Value::as_bool) == Some(true)
            || tool_args.get("open_in_ui").and_then(Value::as_bool) == Some(true)
        {
            return true;
        }
        if Self::is_builtin_dom_fallback_tool(tool_name) {
            return true;
        }
        if let Some(manifest) = app.capability_manifest.as_ref() {
            if let Some(spec) = manifest.tools.iter().find(|t| t.name == tool_name) {
                if spec.execution_surface == ProtoExecutionSurface::WebMcp {
                    return true;
                }
            }
        }
        false
    }

    fn extract_all_lease_ids(outer_args: &Value, tool_args: &mut Value) -> Vec<String> {
        let mut lease_ids = HostFileLeaseRegistry::extract_and_strip_lease_ids(tool_args);
        // Defense-in-depth (Audit P2): recursively strip any deeply nested `_fabushi_host_file_leases`
        // keys inside sub-objects/arrays and revoke them immediately without granting file handles.
        let nested_forged = strip_host_file_leases_recursive(tool_args);
        if !nested_forged.is_empty() {
            global_host_file_lease_registry().revoke_leases(&nested_forged);
        }
        if let Some(outer_raw) = outer_args.get(WEBMCP_HOST_FILE_LEASES_ARG_KEY) {
            match outer_raw {
                Value::Array(outer_arr) => {
                    for item in outer_arr {
                        if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            if !lease_ids.iter().any(|existing| existing == id) {
                                lease_ids.push(id.to_string());
                            }
                        }
                    }
                }
                Value::String(s) => {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && !lease_ids.iter().any(|existing| existing == trimmed)
                    {
                        lease_ids.push(trimmed.to_string());
                    }
                }
                _ => {}
            }
        }
        lease_ids
    }

    fn enforce_tier2_file_size_limit(tool_args: &Value) -> Result<(), String> {
        enforce_tier2_webmcp_file_size_limit(tool_args)
    }

    fn resolve_headless_fapp_candidate(
        &self,
        app: &MiniAppEntry,
        caller_chat_id: Option<u64>,
        intent: MiniAppLaunchModeIntent,
    ) -> Option<(Arc<DesktopFappHost>, String)> {
        if intent.explicit_online {
            return None;
        }
        let guard = self.state.read();
        let host = guard.fapp_host.clone()?;
        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
        let open_fapp = Self::resolve_open_offline_fapp_id(&guard, &key, caller_chat_id);
        let has_per_chat_open_map = !guard.open_miniapps_by_chat.is_empty();
        let is_open_for_chat = match caller_chat_id {
            Some(cid) => {
                guard
                    .floating_miniapps_by_chat
                    .get(&cid)
                    .is_some_and(|set| set.contains(&key))
                    || if has_per_chat_open_map {
                        guard
                            .open_miniapps_by_chat
                            .get(&cid)
                            .is_some_and(|set| set.contains(&key))
                    } else {
                        guard.open_overlay_keys.contains(&key)
                            || guard.active_overlay_key.as_deref() == Some(key.as_str())
                    }
            }
            None => {
                guard.open_overlay_keys.contains(&key)
                    || guard.active_overlay_key.as_deref() == Some(key.as_str())
            }
        };
        // If the user explicitly has this Mini App open in online web mode for this chat,
        // keep routing to Tier-2 live WebMCP so the visible online WebView stays authoritative
        // UNLESS the caller explicitly requested offline execution (`offline: true` / `mode: "offline"`).
        if is_open_for_chat
            && open_fapp.is_none()
            && !is_fabushi_app_uri(&app.web_url)
            && !intent.explicit_offline
        {
            return None;
        }
        let fapp_id = open_fapp
            .or_else(|| guard.installed_fapp_ids.get(&key).cloned())
            .or_else(|| extract_fapp_app_id_from_entry(app))?;
        let rec = host.get_installed(&fapp_id)?;
        if rec.status != InstalledAppStatus::Active {
            return None;
        }
        let has_logic_wasm = rec
            .manifest
            .entry
            .logic_wasm
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        if !has_logic_wasm {
            return None;
        }
        Some((host, fapp_id))
    }

    fn resolve_runtime_meta_with_origin(
        &self,
        app: &MiniAppEntry,
        caller_chat_id: Option<u64>,
        observed_origin: Option<&str>,
    ) -> (Option<String>, &'static str) {
        let (fapp_app_id, mut runtime_mode) = self.resolve_runtime_meta(app, caller_chat_id);
        // Never invent or overwrite `fapp_app_id` from `observed_origin` (P0): an online 3P
        // WebView spoofing `fabushi-app://...` must never promote `fapp_app_id` or `runtime_mode`.
        // Only allow `observed_origin` to promote `runtime_mode` to `"offline_fapp"` when the host
        // already tracks that exact `app_id` as installed or open offline for this MiniApp entry.
        if runtime_mode != "offline_fapp" {
            if let Some(obs_fapp) = observed_origin
                .map(str::trim)
                .filter(|o| is_fabushi_app_uri(o))
                .map(strip_fabushi_app_uri_prefix)
                .filter(|id| !id.is_empty())
            {
                let guard = self.state.read();
                let key = miniapp_cache_key(&app.bot_username, &app.short_name);
                let host_known_fapp =
                    Self::resolve_open_offline_fapp_id(&guard, &key, caller_chat_id)
                        .or_else(|| guard.installed_fapp_ids.get(&key).cloned());
                if host_known_fapp
                    .as_deref()
                    .is_some_and(|hid| hid.eq_ignore_ascii_case(obs_fapp))
                    && fapp_app_id
                        .as_deref()
                        .is_some_and(|fid| fid.eq_ignore_ascii_case(obs_fapp))
                {
                    runtime_mode = "offline_fapp";
                }
            }
        }
        (fapp_app_id, runtime_mode)
    }

    fn emit_headless_state_invalidation(
        &self,
        app: &MiniAppEntry,
        fapp_id: &str,
        tool_name: &str,
        exec: &HeadlessWasmExecutionResult,
        revision: u64,
    ) {
        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
        if let Some(ref summary) = exec.state_summary {
            if !key.trim().is_empty() && key != "/" {
                self.state
                    .write()
                    .live_state_summaries
                    .insert(key, summary.clone());
            }
        }
        let should_notify = exec.state_mutated
            || exec
                .emitted_events
                .iter()
                .any(|e| e.kind == "state_invalidated" || e.kind == "ai.state");
        if !should_notify {
            return;
        }
        if let Some(tx) = self.state.read().state_invalidated_tx.clone() {
            let _ = tx.send(LocalFappStateInvalidation {
                app_id: fapp_id.to_string(),
                bot_username: app.bot_username.clone(),
                short_name: app.short_name.clone(),
                tool_name: tool_name.to_string(),
                mutated_keys: exec.mutated_keys.clone(),
                revision,
                state_summary: exec.state_summary.clone(),
            });
        }
    }

    async fn dispatch_webmcp(
        &self,
        cmd: MiniAppWebMcpCommand,
    ) -> Result<MiniAppWebMcpResponse, String> {
        self.dispatch_webmcp_with_timeout(cmd, LOCAL_WEBMCP_RPC_TIMEOUT)
            .await
    }

    async fn dispatch_webmcp_with_timeout(
        &self,
        cmd: MiniAppWebMcpCommand,
        timeout: Duration,
    ) -> Result<MiniAppWebMcpResponse, String> {
        self.wait_if_user_taking_over(&cmd.bot_username, &cmd.short_name, LOCAL_TAKEOVER_WAIT_TIMEOUT)
            .await?;
        let (tx, cancel_tx) = {
            let guard = self.state.read();
            let tx = guard
                .webmcp_tx
                .clone()
                .ok_or_else(|| "Desktop Mini App bridge is not attached to AppShell".to_string())?;
            (tx, guard.webmcp_cancel_tx.clone())
        };
        let req_id = cmd.request_id.clone();
        let app_title = if cmd.app_title.trim().is_empty() {
            cmd.short_name.clone()
        } else {
            cmd.app_title.clone()
        };
        let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
        tx.send((cmd, resp_tx))
            .map_err(|_| "Desktop Mini App bridge channel closed".to_string())?;
        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => {
                if let Some(cancel) = cancel_tx {
                    let _ = cancel.send(req_id);
                }
                Err(format!(
                    "小程序「{app_title}」桌面窗口已关闭，无法完成 WebMCP 调用"
                ))
            }
            Err(_) => {
                if let Some(cancel) = cancel_tx {
                    let _ = cancel.send(req_id);
                }
                Err(format!(
                    "小程序「{app_title}」桌面窗口未在 {} 秒超时时间内响应，请确认页面加载正常后重试",
                    timeout.as_secs()
                ))
            }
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
                "webmcp_tabs" => {
                    let action = args
                        .get("action")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "list".to_string());
                    let tab_id = args
                        .get("tab_id")
                        .or_else(|| args.get("target_tab_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let scoped_chat = args
                        .get("chat_id")
                        .and_then(Value::as_i64)
                        .filter(|&id| id > 0)
                        .map(|id| id as u64)
                        .or(caller_chat_id);
                    if action == "list" {
                        let guard = self.state.read();
                        let has_live_client = guard.webmcp_tx.is_some();
                        let cid = scoped_chat.unwrap_or(0);
                        let tabs = guard
                            .open_tabs_by_chat
                            .get(&cid)
                            .cloned()
                            .unwrap_or_default();
                        let active_tab_id = guard.active_tab_id_by_chat.get(&cid).cloned();
                        return Ok(json!({
                            "success": true,
                            "action": "list",
                            "chat_id": cid,
                            "active_tab_id": active_tab_id,
                            "count": tabs.len(),
                            "tabs": tabs,
                            "has_live_client": has_live_client,
                        }));
                    }
                    if let Some(ref tid) = tab_id {
                        let guard = self.state.read();
                        if !guard.open_tabs_by_chat.is_empty() {
                            let cid = scoped_chat.unwrap_or(0);
                            let owned = guard.open_tabs_by_chat.get(&cid).is_some_and(|ts| {
                                ts.iter().any(|t| {
                                    t.tab_id == *tid || t.window_id.as_deref() == Some(tid.as_str())
                                })
                            });
                            if !owned {
                                return Err(format!(
                                    "未在当前会话找到标签页 '{tid}'；请先调用 webmcp_tabs(action=\"list\") 查看当前会话打开的标签页。"
                                ));
                            }
                        }
                    }
                    let mut cmd_args = json!({ "action": action });
                    if let Some(ref tid) = tab_id {
                        if let Some(obj) = cmd_args.as_object_mut() {
                            obj.insert("tab_id".to_string(), json!(tid));
                        }
                    }
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_tabs_{}", Uuid::new_v4().simple()),
                        app_id: None,
                        bot_username: String::new(),
                        short_name: String::new(),
                        chat_id: scoped_chat.map(|id| id as i64).unwrap_or(0),
                        bot_user_id: caller.bot_id.unwrap_or(0),
                        app_title: String::new(),
                        operation: "manage_tabs".to_string(),
                        tool_name: None,
                        arguments: cmd_args,
                        status_message: None,
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp.error.unwrap_or_else(|| {
                            format!("webmcp_tabs action '{action}' failed")
                        }));
                    }
                    Ok(resp.result)
                }
                "webmcp_list_miniapps" => {
                    let guard = self.state.read();
                    let has_live_client = guard.webmcp_tx.is_some();
                    let caller_bot_id = caller.bot_id.filter(|&id| id > 0);
                    let has_per_chat_open_map = !guard.open_miniapps_by_chat.is_empty();
                    let query_filter = args
                        .get("query")
                        .or_else(|| args.get("q"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    let kind_filter = args
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty() && s != "all");
                    let chat_tabs: Vec<crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot> =
                        match caller_chat_id {
                            Some(cid) => guard
                                .open_tabs_by_chat
                                .get(&cid)
                                .cloned()
                                .unwrap_or_default(),
                            None => guard
                                .open_tabs_by_chat
                                .get(&0)
                                .cloned()
                                .unwrap_or_default(),
                        };
                    let active_tab_id = match caller_chat_id {
                        Some(cid) => guard.active_tab_id_by_chat.get(&cid).cloned(),
                        None => guard.active_tab_id_by_chat.get(&0).cloned(),
                    };
                    let mut seen = HashSet::new();
                    let mut items = Vec::new();
                    let mut plugins = Vec::new();
                    for app in &guard.miniapps {
                        let key = miniapp_cache_key(&app.bot_username, &app.short_name);
                        if !seen.insert(key.clone()) {
                            continue;
                        }
                        if !Self::is_miniapp_visible_to_caller(app, &key, &guard, &caller) {
                            continue;
                        }
                        let is_companion = caller_bot_id.is_some_and(|bid| {
                            (app.bot_user_id > 0 && app.bot_user_id == bid)
                                || (bid == OFFICIAL_DEFAULT_BOT_USER_ID
                                    && Self::is_verified_flagship_entry(app, &key, &guard))
                        });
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
                        let is_online_web = !app.web_url.trim().is_empty()
                            && !is_fabushi_app_uri(&app.web_url);
                        let primary_kind = if is_fabushi_app_uri(&app.web_url)
                            || (!is_online_web && offline_installed)
                        {
                            "plugin"
                        } else {
                            "miniapp"
                        };
                        let mut available_kinds: Vec<&'static str> = Vec::new();
                        if is_online_web || !app.bot_username.trim().is_empty() && !is_fabushi_app_uri(&app.web_url) {
                            available_kinds.push("miniapp");
                        }
                        if offline_installed {
                            available_kinds.push("plugin");
                        }
                        if available_kinds.is_empty() {
                            available_kinds.push(primary_kind);
                        }
                        if let Some(ref kf) = kind_filter {
                            if !available_kinds.iter().any(|k| k.eq_ignore_ascii_case(kf)) {
                                continue;
                            }
                        }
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
                        if let Some(ref q) = query_filter {
                            let matches_query = app.title.to_ascii_lowercase().contains(q)
                                || app.short_name.to_ascii_lowercase().contains(q)
                                || app.bot_username.to_ascii_lowercase().contains(q)
                                || app.app_id.to_ascii_lowercase().contains(q)
                                || app.description.to_ascii_lowercase().contains(q)
                                || fapp_app_id
                                    .as_deref()
                                    .is_some_and(|fid| fid.to_ascii_lowercase().contains(q));
                            if !matches_query {
                                continue;
                            }
                        }
                        let online_open_tabs: Vec<String> = chat_tabs
                            .iter()
                            .filter(|t| {
                                t.kind == "miniapp"
                                    && ((t.bot_username.eq_ignore_ascii_case(
                                        app.bot_username.trim().trim_start_matches('@'),
                                    ) && t.short_name.eq_ignore_ascii_case(app.short_name.trim()))
                                        || (!app.app_id.trim().is_empty()
                                            && t.app_id
                                                .as_deref()
                                                .is_some_and(|id| id.eq_ignore_ascii_case(&app.app_id))))
                            })
                            .map(|t| t.tab_id.clone())
                            .collect();
                        let plugin_open_tabs: Vec<String> = chat_tabs
                            .iter()
                            .filter(|t| {
                                t.kind == "plugin"
                                    && fapp_app_id.as_deref().is_some_and(|fid| {
                                        t.app_id
                                            .as_deref()
                                            .is_some_and(|id| id.eq_ignore_ascii_case(fid))
                                    })
                            })
                            .map(|t| t.tab_id.clone())
                            .collect();
                        let offline_uri = fapp_app_id
                            .as_deref()
                            .map(|fid| format!("fabushi-app://{fid}"));
                        let offline_launch_hint = fapp_app_id.as_deref().map(|fid| {
                            format!(
                                "调用 launch_miniapp({{ \"app_id\": \"{fid}\", \"kind\": \"plugin\", \"offline\": true }}) 可在独立插件标签页中打开本地离线 .fapp（不会覆盖已打开的在线小程序）；传 open_in=\"new_tab\" 可强制新开标签页"
                            )
                        });
                        let item_val = json!({
                            "app_id": app.app_id,
                            "fapp_app_id": fapp_app_id,
                            "bot_username": app.bot_username,
                            "short_name": app.short_name,
                            "title": app.title,
                            "description": app.description,
                            "web_url": app.web_url,
                            "kind": primary_kind,
                            "available_kinds": available_kinds,
                            "offline_installed": offline_installed,
                            "offline_uri": offline_uri,
                            "offline_launch_hint": offline_launch_hint,
                            "runtime_mode": runtime_mode,
                            "companion": is_companion,
                            "attached_in_chat": attached_in_chat,
                            "has_live_client": has_live_client,
                            "is_open": is_open_for_chat,
                            "online_open_tabs": online_open_tabs,
                            "plugin_open_tabs": plugin_open_tabs,
                        });
                        if offline_installed {
                            plugins.push(item_val.clone());
                        }
                        items.push(item_val);
                    }
                    Ok(json!({
                        "miniapps": items,
                        "plugins": plugins,
                        "open_tabs": chat_tabs,
                        "active_tab_id": active_tab_id,
                        "count": items.len(),
                        "has_live_client": has_live_client,
                    }))
                }
                "launch_miniapp" | "webmcp_discover" => {
                    let is_launch = tool_name == "launch_miniapp";
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let intent = parse_miniapp_launch_mode_intent(args);
                    let tab_intent = parse_miniapp_tab_intent(args);
                    let open_in_ui = is_launch
                        || tab_intent.targets_explicit_ui_tab()
                        || args.get("open_in_ui").and_then(Value::as_bool) == Some(true);

                    // `launch_miniapp` ALWAYS opens/focuses the live WebView UI (`v2.13.1`).
                    // `webmcp_discover` without `open_in_ui: true` or explicit `tab_id`/`open_in` tries Tier-1 Headless WASM first.
                    if !open_in_ui {
                        if let Some((host, fapp_id)) =
                            self.resolve_headless_fapp_candidate(&app, caller_chat_id, intent)
                        {
                            let fid_for_task = fapp_id.clone();
                            let outcome = tokio::task::spawn_blocking(move || {
                                host.list_headless_tools(&fid_for_task)
                            })
                            .await
                            .map_err(|e| format!("Headless WASM discover worker failed: {e}"))?;
                            if let HeadlessWasmOutcome::Executed(exec) = outcome {
                                let origin = format!("fabushi-app://{fapp_id}");
                                let tools_val = exec
                                    .result
                                    .get("tools")
                                    .cloned()
                                    .filter(Value::is_array)
                                    .unwrap_or_else(|| {
                                        if exec.result.is_array() {
                                            exec.result.clone()
                                        } else {
                                            json!([])
                                        }
                                    });
                                let resources_val = exec
                                    .result
                                    .get("resources")
                                    .cloned()
                                    .filter(Value::is_array)
                                    .unwrap_or_else(|| {
                                        app.capability_manifest
                                            .as_ref()
                                            .map(|m| json!(m.resources))
                                            .unwrap_or_else(|| json!([]))
                                    });
                                return Ok(json!({
                                    "success": true,
                                    "mode": "headless_wasm",
                                    "execution_surface": "headless_wasm",
                                    "webview_opened": false,
                                    "webview_connected": false,
                                    "kind": "plugin",
                                    "tab_id": Value::Null,
                                    "app_id": app.app_id,
                                    "fapp_app_id": fapp_id,
                                    "runtime_mode": "offline_fapp",
                                    "bot_username": app.bot_username,
                                    "short_name": app.short_name,
                                    "app_title": app.title,
                                    "registered_web_url": app.web_url,
                                    "observed_origin": origin,
                                    "iframe_origin": origin,
                                    "app_ready": true,
                                    "fuel_consumed": exec.fuel_consumed,
                                    "tools": tools_val,
                                    "resources": resources_val,
                                    "state_summary": exec.state_summary,
                                    "takeover_triggered": false,
                                }));
                            }
                        }
                    }

                    let start_param = args
                        .get("start_param")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let mut cmd_args = json!({
                        "open_in_ui": true,
                        "explicit_launch": is_launch,
                    });
                    inject_webmcp_launch_mode_meta(&mut cmd_args, intent);
                    inject_webmcp_tab_meta(&mut cmd_args, &tab_intent);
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
                            if intent.prefer_offline {
                                format!("正在为您打开「{}」插件...", app.title)
                            } else {
                                format!("正在为您打开「{}」小程序...", app.title)
                            }
                        } else {
                            format!("正在发现 {} 的 WebMCP 工具...", app.title)
                        }),
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp.error.unwrap_or_else(|| {
                            if is_launch {
                                format!("打开「{}」桌面窗口失败", app.title)
                            } else {
                                "WebMCP discover failed".to_string()
                            }
                        }));
                    }
                    let (fapp_app_id, runtime_mode) = self.resolve_runtime_meta_with_origin(
                        &app,
                        caller_chat_id,
                        resp.observed_origin.as_deref(),
                    );
                    let resolved_kind = if runtime_mode == "offline_fapp" {
                        "plugin"
                    } else {
                        "miniapp"
                    };
                    let open_tabs_snapshot = {
                        let guard = self.state.read();
                        let cid = caller_chat_id.unwrap_or(0);
                        guard.open_tabs_by_chat.get(&cid).cloned().unwrap_or_default()
                    };
                    let page_error = extract_webmcp_page_error(resp.state_summary.as_ref());
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "webview_opened": true,
                        "webview_connected": true,
                        "kind": resolved_kind,
                        "tab_id": resp.tab_id,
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
                        "open_tabs": open_tabs_snapshot,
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
                    let intent = parse_miniapp_launch_mode_intent(args);
                    let tab_intent = parse_miniapp_tab_intent(args);
                    // Preserve legitimate app tool arguments (including host-injected `_fabushi_files`),
                    // while ALWAYS extracting & stripping internal `_fabushi_host_file_leases` and
                    // stripping any LLM-injected host-privileged auth/payment/approval fields first.
                    let mut tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let lease_ids = Self::extract_all_lease_ids(args, &mut tool_args);
                    strip_privileged_host_fields_from_webmcp_args(&mut tool_args);
                    if is_reserved_host_auth_or_payment_tool(tool) {
                        if !lease_ids.is_empty() {
                            global_host_file_lease_registry().revoke_leases(&lease_ids);
                        }
                        return Err(format!(
                            "tool '{tool}' requires explicit interactive user confirmation via Fabushi native host modal and cannot be invoked directly by an LLM"
                        ));
                    }
                    let status_msg = args
                        .get("status_message")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let app = match self.resolve_target_miniapp(args, &caller) {
                        Ok(found) => found,
                        Err(err) => {
                            if !lease_ids.is_empty() {
                                global_host_file_lease_registry().revoke_leases(&lease_ids);
                            }
                            return Err(err);
                        }
                    };
                    let mut staged_files = if lease_ids.is_empty() {
                        Vec::new()
                    } else {
                        global_host_file_lease_registry().take_leases(&lease_ids)
                    };

                    // Tier 1: Headless WASM Direct Invocation (zero WebView launch, zero focus steal,
                    // <5ms, zero-copy streaming file handles with no 4 MiB base64 ceiling).
                    // Skip Tier 1 when caller explicitly targeted a UI tab via `tab_id` or `open_in`.
                    if !tab_intent.targets_explicit_ui_tab()
                        && !Self::tool_explicitly_requires_ui(&app, tool, &tool_args, args)
                    {
                        if let Some((host, fapp_id)) =
                            self.resolve_headless_fapp_candidate(&app, caller_chat_id, intent)
                        {
                            if host.can_invoke_headless_wasm(&fapp_id, tool) {
                                let tier2_fallback_files: Vec<_> = staged_files
                                    .iter()
                                    .filter_map(|f| f.try_clone_handle())
                                    .collect();
                                let req = HeadlessWasmToolRequest {
                                    app_id: fapp_id.clone(),
                                    op: HeadlessWasmOp::AiTool,
                                    tool_name: tool.to_string(),
                                    args: tool_args.clone(),
                                    staged_files: std::mem::take(&mut staged_files),
                                    limits: None,
                                };
                                let (outcome, rev) = tokio::task::spawn_blocking(move || {
                                    let out = host.try_invoke_headless_wasm(req);
                                    let rev = host.current_state_revision();
                                    (out, rev)
                                })
                                .await
                                .map_err(|e| format!("Headless WASM worker task failed: {e}"))?;
                                match outcome {
                                    HeadlessWasmOutcome::Executed(exec) => {
                                        self.emit_headless_state_invalidation(
                                            &app, &fapp_id, tool, &exec, rev,
                                        );
                                        let origin = format!("fabushi-app://{fapp_id}");
                                        return Ok(json!({
                                            "success": true,
                                            "mode": "headless_wasm",
                                            "execution_surface": "headless_wasm",
                                            "webview_opened": false,
                                            "kind": "plugin",
                                            "tab_id": Value::Null,
                                            "app_id": app.app_id,
                                            "fapp_app_id": fapp_id,
                                            "runtime_mode": "offline_fapp",
                                            "bot_username": app.bot_username,
                                            "short_name": app.short_name,
                                            "app_title": app.title,
                                            "tool_name": tool,
                                            "registered_web_url": app.web_url,
                                            "observed_origin": origin,
                                            "iframe_origin": origin,
                                            "app_ready": true,
                                            "fuel_consumed": exec.fuel_consumed,
                                            "bytes_read_from_files": exec.bytes_read_from_files,
                                            "state_mutated": exec.state_mutated,
                                            "mutated_keys": exec.mutated_keys,
                                            "result": exec.result,
                                            "state_summary": exec.state_summary,
                                            "takeover_triggered": false,
                                        }));
                                    }
                                    HeadlessWasmOutcome::ToolError(err)
                                    | HeadlessWasmOutcome::SandboxFault(err) => {
                                        return Err(err);
                                    }
                                    HeadlessWasmOutcome::FallbackToWebMcp { .. } => {
                                        // Restore zero-TOCTOU duplicated handles for Tier-2 staging.
                                        staged_files = tier2_fallback_files;
                                    }
                                }
                            }
                        }
                    }

                    // Tier 2 Fallback: dispatch over live WebMCP WebView (or HTTP server_action
                    // fallback for ServerAction / Hybrid / unavailable WebView).
                    let declared_tool_spec = app
                        .capability_manifest
                        .as_ref()
                        .and_then(|m| {
                            m.tools
                                .iter()
                                .find(|t| t.name.eq_ignore_ascii_case(tool))
                        });
                    let declared_surface = declared_tool_spec.map(|t| t.execution_surface);
                    let has_server_action_url = app
                        .capability_manifest
                        .as_ref()
                        .and_then(|m| m.server_action_url.as_deref())
                        .is_some_and(|u| !u.trim().is_empty())
                        || declared_tool_spec
                            .and_then(|t| t.server_action_path.as_deref())
                            .is_some_and(|p| !p.trim().is_empty());

                    if declared_surface == Some(ProtoExecutionSurface::ServerAction)
                        && !tab_intent.targets_explicit_ui_tab()
                        && !Self::tool_explicitly_requires_ui(&app, tool, &tool_args, args)
                        && self.client.is_some()
                    {
                        if let Ok(val) = self
                            .try_server_action_fallback(
                                &app,
                                tool,
                                tool_args
                                    .get("widget_id")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string),
                                Some(tool_args.clone()),
                                tool_args
                                    .get("data")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string),
                                args.get("query_id")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string),
                                caller.chat_id,
                            )
                            .await
                        {
                            return Ok(val);
                        }
                    }

                    // Defense-in-depth: clear any untrusted host-transport hints before binding
                    // authoritative zero-copy `.fapp` host handles or native chooser paths.
                    if let Some(arr) = tool_args
                        .get_mut(WEBMCP_FILES_ARG_KEY)
                        .and_then(Value::as_array_mut)
                    {
                        for item in arr.iter_mut() {
                            if let Some(obj) = item.as_object_mut() {
                                obj.remove("host_payload_ref");
                                obj.remove("host_staged_available");
                                obj.remove("native_chooser_armed");
                            }
                        }
                    }

                    let verified_host_paths: Vec<PathBuf> = staged_files
                        .iter()
                        .filter_map(|f| f.host_canonical_path().map(PathBuf::from))
                        .collect();

                    // Zero-copy Tier-2 staging for offline `.fapp` plugins: move verified OS file
                    // descriptors straight into `HostBridgeDispatcher`'s app-isolated payload store
                    // so files of unlimited size stream without base64 bloat or disk copies.
                    if !staged_files.is_empty() {
                        if let Some((host, fapp_id)) =
                            self.resolve_headless_fapp_candidate(&app, caller_chat_id, intent)
                        {
                            let dispatcher = host.dispatcher();
                            let staged_infos: Vec<_> = staged_files
                                .into_iter()
                                .map(|sf| dispatcher.stage_host_file_for_app(&fapp_id, sf))
                                .collect();
                            if let Some(arr) = tool_args
                                .get_mut(WEBMCP_FILES_ARG_KEY)
                                .and_then(Value::as_array_mut)
                            {
                                for (idx, info) in staged_infos.into_iter().enumerate() {
                                    if let Some(obj) =
                                        arr.get_mut(idx).and_then(Value::as_object_mut)
                                    {
                                        obj.insert(
                                            "host_payload_ref".to_string(),
                                            Value::String(info.payload_ref),
                                        );
                                        obj.insert(
                                            "host_staged_available".to_string(),
                                            Value::Bool(true),
                                        );
                                        let inline_ok = obj
                                            .get("inline_content_available")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        if !inline_ok {
                                            obj.insert(
                                                "encoding".to_string(),
                                                Value::String("host_staged".to_string()),
                                            );
                                        }
                                    }
                                }
                            }
                        } else {
                            drop(staged_files);
                        }
                    }

                    let request_id = format!("local_wmcp_{}", Uuid::new_v4().simple());
                    let mut armed_native_upload = false;
                    if cfg!(target_os = "macos") && !verified_host_paths.is_empty() {
                        let is_page_upload = tool.eq_ignore_ascii_case("page_upload_file");
                        let needs_native_chooser = tool_args
                            .get(WEBMCP_FILES_ARG_KEY)
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter().any(|item| {
                                    let inline_ok = item
                                        .get("inline_content_available")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    let host_staged_ok = item
                                        .get("host_staged_available")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    !inline_ok && (is_page_upload || !host_staged_ok)
                                })
                            });
                        if needs_native_chooser {
                            register_pending_webmcp_native_upload_paths(
                                &request_id,
                                verified_host_paths,
                            );
                            armed_native_upload = true;
                            if let Some(arr) = tool_args
                                .get_mut(WEBMCP_FILES_ARG_KEY)
                                .and_then(Value::as_array_mut)
                            {
                                for item in arr.iter_mut() {
                                    if let Some(obj) = item.as_object_mut() {
                                        obj.insert(
                                            "native_chooser_armed".to_string(),
                                            Value::Bool(true),
                                        );
                                        let inline_ok = obj
                                            .get("inline_content_available")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        let host_staged_ok = obj
                                            .get("host_staged_available")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        if !inline_ok && !host_staged_ok {
                                            obj.insert(
                                                "encoding".to_string(),
                                                Value::String("host_native_chooser".to_string()),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Err(err) = Self::enforce_tier2_file_size_limit(&tool_args) {
                        if armed_native_upload {
                            clear_pending_webmcp_native_upload_paths(&request_id);
                        }
                        return Err(err);
                    }
                    let mut tier2_args = strip_oversized_inline_content(
                        &tool_args,
                        DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
                    );
                    if !tier2_args.is_object() {
                        tier2_args = json!({});
                    }
                    inject_webmcp_launch_mode_meta(&mut tier2_args, intent);
                    inject_webmcp_tab_meta(&mut tier2_args, &tab_intent);
                    let cmd = MiniAppWebMcpCommand {
                        request_id: request_id.clone(),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "call_tool".to_string(),
                        tool_name: Some(tool.to_string()),
                        arguments: tier2_args,
                        status_message: status_msg,
                        resource_uri: None,
                    };
                    let dispatch_res = self.dispatch_webmcp(cmd).await;
                    if armed_native_upload {
                        clear_pending_webmcp_native_upload_paths(&request_id);
                    }
                    let allow_http_fallback = self.client.is_some()
                        && !tab_intent.targets_explicit_ui_tab()
                        && (has_server_action_url
                            || matches!(
                                declared_surface,
                                Some(ProtoExecutionSurface::ServerAction | ProtoExecutionSurface::Hybrid)
                            ));
                    let resp = match dispatch_res {
                        Ok(r) if !r.ok => {
                            let is_webview_unavailable = r
                                .result
                                .get("reason")
                                .and_then(Value::as_str)
                                .is_some_and(|s| s == "desktop_webview_unavailable")
                                || r.error
                                    .as_deref()
                                    .is_some_and(|e| e.contains("desktop_webview_unavailable"));
                            if self.client.is_some()
                                && !tab_intent.targets_explicit_ui_tab()
                                && (is_webview_unavailable || allow_http_fallback)
                            {
                                if let Ok(val) = self
                                    .try_server_action_fallback(
                                        &app,
                                        tool,
                                        tool_args
                                            .get("widget_id")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        Some(tool_args.clone()),
                                        tool_args
                                            .get("data")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        args.get("query_id")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        caller.chat_id,
                                    )
                                    .await
                                {
                                    return Ok(val);
                                }
                            }
                            r
                        }
                        Ok(r) => r,
                        Err(err) => {
                            if allow_http_fallback {
                                if let Ok(val) = self
                                    .try_server_action_fallback(
                                        &app,
                                        tool,
                                        tool_args
                                            .get("widget_id")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        Some(tool_args.clone()),
                                        tool_args
                                            .get("data")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        args.get("query_id")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        caller.chat_id,
                                    )
                                    .await
                                {
                                    return Ok(val);
                                }
                            }
                            return Err(err);
                        }
                    };
                    let page_error = extract_webmcp_page_error(resp.state_summary.as_ref());
                    if !resp.ok {
                        let mut err_msg = resp
                            .error
                            .unwrap_or_else(|| format!("WebMCP tool '{tool}' failed"));
                        if let Some(page_err) = page_error {
                            err_msg.push_str(&format!("（页面异常: {page_err}）"));
                        }
                        return Err(err_msg);
                    }
                    let (fapp_app_id, runtime_mode) = self.resolve_runtime_meta_with_origin(
                        &app,
                        caller_chat_id,
                        resp.observed_origin.as_deref(),
                    );
                    let resolved_kind = if runtime_mode == "offline_fapp" {
                        "plugin"
                    } else {
                        "miniapp"
                    };
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "kind": resolved_kind,
                        "tab_id": resp.tab_id,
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
                "invoke_miniapp_action" => {
                    let action_type = args
                        .get("action_type")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "'action_type' is required".to_string())?;
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let widget_id = args
                        .get("widget_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let value = args.get("value").filter(|v| !v.is_null()).cloned();
                    let data = args
                        .get("data")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let query_id = args
                        .get("query_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let target_chat = args
                        .get("chat_id")
                        .and_then(Value::as_i64)
                        .or(caller.chat_id)
                        .filter(|&id| id > 0);

                    if self.client.is_some() {
                        match self
                            .try_server_action_fallback(
                                &app,
                                action_type,
                                widget_id.clone(),
                                value.clone(),
                                data.clone(),
                                query_id,
                                target_chat,
                            )
                            .await
                        {
                            Ok(val) => return Ok(val),
                            Err(http_err) => {
                                // Fall back to live WebView WebMCP if HTTP action failed and channel exists.
                                if self.state.read().webmcp_tx.is_none() {
                                    return Err(http_err);
                                }
                            }
                        }
                    }

                    let mut call_args = serde_json::Map::new();
                    if let Some(wid) = widget_id {
                        call_args.insert("widget_id".to_string(), json!(wid));
                    }
                    if let Some(v) = value {
                        call_args.insert("value".to_string(), v);
                    }
                    if let Some(d) = data {
                        call_args.insert("data".to_string(), json!(d));
                    }
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_action_{}", Uuid::new_v4().simple()),
                        app_id: (!app.app_id.trim().is_empty()).then(|| app.app_id.clone()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: target_chat.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "call_tool".to_string(),
                        tool_name: Some(action_type.to_string()),
                        arguments: Value::Object(call_args),
                        status_message: Some(format!("正在执行 {} 动作: {action_type}", app.title)),
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp.error.unwrap_or_else(|| {
                            format!("MiniApp action '{action_type}' failed")
                        }));
                    }
                    Ok(json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "tab_id": resp.tab_id,
                        "app_id": app.app_id,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "action_type": action_type,
                        "result": resp.result,
                        "state": resp.state_summary,
                    }))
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
                    let intent = parse_miniapp_launch_mode_intent(args);
                    let tab_intent = parse_miniapp_tab_intent(args);
                    let open_in_ui = tab_intent.targets_explicit_ui_tab()
                        || args.get("open_in_ui").and_then(Value::as_bool) == Some(true);
                    if !open_in_ui {
                        if let Some((host, fapp_id)) =
                            self.resolve_headless_fapp_candidate(&app, caller_chat_id, intent)
                        {
                            let fid_for_task = fapp_id.clone();
                            let uri_for_task = uri.to_string();
                            let outcome = tokio::task::spawn_blocking(move || {
                                host.read_headless_resource(&fid_for_task, &uri_for_task)
                            })
                            .await
                            .map_err(|e| format!("Headless WASM resource worker failed: {e}"))?;
                            match outcome {
                                HeadlessWasmOutcome::Executed(exec) => {
                                    let origin = format!("fabushi-app://{fapp_id}");
                                    return Ok(json!({
                                        "success": true,
                                        "mode": "headless_wasm",
                                        "execution_surface": "headless_wasm",
                                        "webview_opened": false,
                                        "kind": "plugin",
                                        "tab_id": Value::Null,
                                        "app_id": app.app_id,
                                        "fapp_app_id": fapp_id,
                                        "runtime_mode": "offline_fapp",
                                        "bot_username": app.bot_username,
                                        "short_name": app.short_name,
                                        "app_title": app.title,
                                        "resource_uri": uri,
                                        "registered_web_url": app.web_url,
                                        "observed_origin": origin,
                                        "iframe_origin": origin,
                                        "app_ready": true,
                                        "fuel_consumed": exec.fuel_consumed,
                                        "result": exec.result,
                                        "state_summary": exec.state_summary,
                                        "takeover_triggered": false,
                                    }));
                                }
                                HeadlessWasmOutcome::ToolError(err)
                                | HeadlessWasmOutcome::SandboxFault(err) => {
                                    return Err(err);
                                }
                                HeadlessWasmOutcome::FallbackToWebMcp { .. } => {}
                            }
                        }
                    }

                    let mut cmd_args = json!({ "resource_uri": uri });
                    inject_webmcp_launch_mode_meta(&mut cmd_args, intent);
                    inject_webmcp_tab_meta(&mut cmd_args, &tab_intent);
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
                        arguments: cmd_args,
                        status_message: Some(format!("正在读取 {} 资源: {uri}", app.title)),
                        resource_uri: Some(uri.to_string()),
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp
                            .error
                            .unwrap_or_else(|| format!("WebMCP resource '{uri}' read failed")));
                    }
                    let (fapp_app_id, runtime_mode) = self.resolve_runtime_meta_with_origin(
                        &app,
                        caller_chat_id,
                        resp.observed_origin.as_deref(),
                    );
                    let resolved_kind = if runtime_mode == "offline_fapp" {
                        "plugin"
                    } else {
                        "miniapp"
                    };
                    Ok(json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "kind": resolved_kind,
                        "tab_id": resp.tab_id,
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
                    let intent = parse_miniapp_launch_mode_intent(args);
                    let tab_intent = parse_miniapp_tab_intent(args);
                    let tx = self.state.read().takeover_tx.clone().ok_or_else(|| {
                        "Desktop Mini App takeover channel is not attached".to_string()
                    })?;
                    let mut cmd_args = json!({ "reason": reason });
                    inject_webmcp_launch_mode_meta(&mut cmd_args, intent);
                    inject_webmcp_tab_meta(&mut cmd_args, &tab_intent);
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
                        arguments: cmd_args,
                        status_message: Some(reason.to_string()),
                        resource_uri: None,
                    };
                    self.mark_takeover_active(&app.bot_username, &app.short_name);
                    let _takeover_guard = LocalTakeoverScopeGuard {
                        active_takeovers: Arc::clone(&self.active_takeovers),
                        key: miniapp_cache_key(&app.bot_username, &app.short_name),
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
                    drop(_takeover_guard);
                    let (fapp_app_id, runtime_mode) =
                        self.resolve_runtime_meta(&app, caller_chat_id);
                    Ok(json!({
                        "success": true,
                        "resumed": true,
                        "execution_surface": "web_mcp",
                        "kind": if runtime_mode == "offline_fapp" { "plugin" } else { "miniapp" },
                        "tab_id": tab_intent.target_tab_id,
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

    /// Returns `true` when `tool_name` belongs to the FAMAP v1 / WebMCP Mini-App & Plugin tool surface.
    pub fn is_miniapp_webmcp_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "launch_miniapp"
                | "invoke_miniapp_action"
                | "webmcp_list_miniapps"
                | "webmcp_tabs"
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

    fn create_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.primary_im.create_shop_goods(args, caller)
    }

    fn update_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.primary_im.update_shop_goods(args, caller)
    }

    fn list_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.primary_im.list_shop_goods(args, caller)
    }

    fn delete_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.primary_im.delete_shop_goods(args, caller)
    }

    fn publish_code_scene<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        self.primary_im.publish_code_scene(args, caller)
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

    #[test]
    fn test_local_desktop_miniapp_bridge_tier1_headless_wasm_zero_webview_and_streaming_large_file()
    {
        use fabushi_harness::miniapp::{
            DEFAULT_HEADLESS_MAX_FILE_BYTES, WebMcpFileResolutionPolicy,
            resolve_webmcp_file_arguments_staged,
        };
        use tempfile::TempDir;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let tmp = TempDir::new().expect("tempdir");
            let host = Arc::new(
                DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop")
                    .expect("open DesktopFappHost"),
            );
            host.ensure_flagship_installed()
                .expect("install bundled flagship .fapp");
            let flagship_entries = host.installed_as_miniapp_entries();

            let (webmcp_tx, mut webmcp_rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let (state_inv_tx, mut state_inv_rx) =
                tokio::sync::mpsc::unbounded_channel::<LocalFappStateInvalidation>();

            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );

            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: flagship_entries,
                installed_fapp_ids,
                fapp_host: Some(Arc::clone(&host)),
                webmcp_tx: Some(webmcp_tx),
                state_invalidated_tx: Some(state_inv_tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_tier1_wasm".to_string(),
            };

            // Stage a > 4 MiB (5 MiB) local UTF-8 text file via Layer-1 streaming handle leases.
            let ws_dir = tmp.path().join("workspace");
            std::fs::create_dir_all(&ws_dir).expect("create workspace");
            let big_file = ws_dir.join("dharma_5mb.txt");
            let chunk = "观自在菩萨行深般若波罗蜜多时照见五蕴皆空度一切苦厄。\n";
            let target_bytes = 5 * 1024 * 1024;
            let mut content = String::with_capacity(target_bytes + chunk.len());
            while content.len() < target_bytes {
                content.push_str(chunk);
            }
            let expected_size = content.len() as u64;
            std::fs::write(&big_file, &content).expect("write 5 MiB file");

            let mut policy = WebMcpFileResolutionPolicy::for_workspace(&ws_dir);
            policy.max_file_bytes = DEFAULT_HEADLESS_MAX_FILE_BYTES;
            let staged = resolve_webmcp_file_arguments_staged(
                &json!({
                    "file_path": "dharma_5mb.txt",
                    "target_country": "JP",
                    "looping": true
                }),
                &policy,
            )
            .expect("stage 5 MiB file");
            assert_eq!(staged.attachments.len(), 1);
            assert!(
                staged.attachments[0].content_base64.is_none(),
                ">4 MiB file must NOT be base64-encoded"
            );
            let lease_ids = global_host_file_lease_registry().mint_leases(staged.staged_files);
            assert_eq!(lease_ids.len(), 1);

            let mut call_args = staged.sanitized_args;
            call_args
                .as_object_mut()
                .expect("args obj")
                .insert(WEBMCP_HOST_FILE_LEASES_ARG_KEY.to_string(), json!(lease_ids));

            let res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "dedicate_merit",
                        "arguments": call_args
                    }),
                    caller.clone(),
                )
                .await
                .expect("Tier-1 headless WASM dedicate_merit with 5 MiB file");

            assert_eq!(res["success"], true);
            assert_eq!(res["mode"], "headless_wasm");
            assert_eq!(res["execution_surface"], "headless_wasm");
            assert_eq!(res["webview_opened"], false);
            assert_eq!(res["runtime_mode"], "offline_fapp");
            assert_eq!(res["fapp_app_id"], "com.fabushi.global-dharma");
            assert_eq!(res["observed_origin"], "fabushi-app://com.fabushi.global-dharma");
            assert_eq!(res["iframe_origin"], "fabushi-app://com.fabushi.global-dharma");
            assert_eq!(res["result"]["staged"], true);
            assert_eq!(res["result"]["dispatched"], false);
            assert_eq!(res["result"]["fileName"], "dharma_5mb.txt");
            assert_eq!(res["result"]["fileSizeBytes"], expected_size);

            // ZERO WebView commands must have been dispatched!
            assert!(
                webmcp_rx.try_recv().is_err(),
                "Tier-1 Headless WASM must NOT launch or dispatch to WebView"
            );

            // Tier-1 state mutation must emit a lightweight `LocalFappStateInvalidation`.
            if res["state_mutated"] == true {
                let inv = state_inv_rx
                    .try_recv()
                    .expect("state invalidation emitted on Tier-1 mutation");
                assert_eq!(inv.app_id, "com.fabushi.global-dharma");
                assert_eq!(inv.tool_name, "dedicate_merit");
                assert!(inv.revision >= 1);
            }

            // Read-only discover without `open_in_ui` also runs via Tier-1 Headless WASM!
            let disc = bridge
                .execute_im_tool(
                    "webmcp_discover",
                    &json!({ "bot_username": "fabushi_bot", "short_name": "fabushi" }),
                    caller.clone(),
                )
                .await
                .expect("Tier-1 headless discover");
            assert_eq!(disc["mode"], "headless_wasm");
            assert_eq!(disc["execution_surface"], "headless_wasm");
            assert_eq!(disc["webview_opened"], false);
            assert!(webmcp_rx.try_recv().is_err());

            // Read resource `miniapp://fabushi/sutras` runs via Tier-1 Headless WASM!
            let sutras_res = bridge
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
                .expect("Tier-1 headless read_resource");
            assert_eq!(sutras_res["mode"], "headless_wasm");
            assert_eq!(sutras_res["execution_surface"], "headless_wasm");
            assert_eq!(sutras_res["webview_opened"], false);
            assert!(webmcp_rx.try_recv().is_err());
        });
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_tier2_fallback_for_ui_tools_dom_builtins_online_open_and_launch()
    {
        use fabushi_harness::apps::{
            AppAuthorSpec, AppCapabilitiesSpec, AppContributions, AppDistributionKind,
            AppEntrypointsSpec, AppNetworkPolicy, AppPlatform, AppTrustTier, FABUSHI_APP_SCHEMA_V1,
            FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, FappPackageBuilder,
            generate_ed25519_keypair,
        };
        use tempfile::TempDir;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let tmp = TempDir::new().expect("tempdir");
            let host = Arc::new(
                DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop")
                    .expect("open DesktopFappHost"),
            );
            host.ensure_flagship_installed().expect("install flagship");

            // Install a pure HTML/JS 3P `.fapp` with NO `logic_wasm`.
            let (sk, vk) = generate_ed25519_keypair().expect("keypair");
            let pub_hex: String = vk.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
            host.add_trusted_public_key("pure-html-key", &pub_hex)
                .expect("trust key");
            let html_manifest = FabushiAppManifestV1 {
                schema: FABUSHI_APP_SCHEMA_V1.to_string(),
                id: "com.example.pure-html".to_string(),
                slug: "pure-html".to_string(),
                name: "Pure HTML App".to_string(),
                version: "1.0.0".to_string(),
                description: "Pure HTML/JS 3P app without logic.wasm".to_string(),
                author: AppAuthorSpec {
                    name: "Dev".to_string(),
                    url: None,
                    public_key_id: Some("pure-html-key".to_string()),
                    creator_bot_user_id: None,
                },
                license: Some("Apache-2.0".to_string()),
                icon: None,
                icon_emoji: Some("🧪".to_string()),
                category: "utilities".to_string(),
                trust_tier: AppTrustTier::Verified,
                min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
                target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
                platforms: vec![AppPlatform::Desktop],
                i18n: Default::default(),
                entry: AppEntrypointsSpec {
                    logic_wasm: None,
                    ui_schema: Some("ui/schema.json".to_string()),
                    web_dir: Some("ui/web".to_string()),
                    web_index: Some("ui/web/index.html".to_string()),
                    fallback_web_url: None,
                },
                capabilities: AppCapabilitiesSpec {
                    required: vec!["ai.tools".to_string()],
                    optional: vec![],
                },
                network: AppNetworkPolicy::default(),
                contributions: AppContributions::default(),
                compat: None,
                distribution_kind: AppDistributionKind::FappBundle,
                hosted_web: None,
                listing: None,
                source_policy: None,
                monetization: None,
                interactive: None,
            };
            let mut b = FappPackageBuilder::new(html_manifest).expect("builder");
            b.add_file("ui/web/index.html", b"<!doctype html><html><body>OK</body></html>".to_vec())
                .expect("index");
            b.add_file("ui/schema.json", br#"{"title":"Pure HTML","widgets":[]}"#.to_vec())
                .expect("schema");
            let pkg = b.build_signed(&sk, "pure-html-key").expect("sign");
            host.install_package_with_gate(&pkg, false)
                .expect("install pure-html");

            let entries = host.installed_as_miniapp_entries();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();

            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            installed_fapp_ids.insert(
                miniapp_cache_key("pure-html", "pure-html"),
                "com.example.pure-html".to_string(),
            );

            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: entries,
                installed_fapp_ids,
                fapp_host: Some(Arc::clone(&host)),
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(Arc::clone(&state));
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_tier2_fallback".to_string(),
            };

            let responder = tokio::spawn(async move {
                let mut seen = Vec::new();
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    // Leases MUST NEVER leak into Tier-2 WebMCP commands!
                    assert!(
                        cmd.arguments.get(WEBMCP_HOST_FILE_LEASES_ARG_KEY).is_none(),
                        "_fabushi_host_file_leases must be stripped before Tier-2 WebView dispatch"
                    );
                    let req_id = cmd.request_id.clone();
                    seen.push(cmd);
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        result: json!({ "handled_by": "tier2_webmcp" }),
                        observed_origin: Some("fabushi-app://com.fabushi.global-dharma".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
                seen
            });

            // 1. `launch_miniapp` ALWAYS opens Tier-2 WebView (`v2.13.1` preserved).
            let launch_res = bridge
                .execute_im_tool("launch_miniapp", &json!({}), caller.clone())
                .await
                .expect("launch_miniapp Tier 2");
            assert_eq!(launch_res["execution_surface"], "web_mcp");
            assert_eq!(launch_res["webview_opened"], true);

            // 2. DOM builtin `page_inspect` ALWAYS falls back to Tier-2 WebMCP.
            let dom_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "page_inspect",
                        "arguments": {
                            "_fabushi_host_file_leases": ["fh_fake_must_strip"]
                        }
                    }),
                    caller.clone(),
                )
                .await
                .expect("page_inspect Tier 2");
            assert_eq!(dom_res["execution_surface"], "web_mcp");

            // 3. UI-only tool `fabushi_switch_tab` (`execution_surface: WebMcp`) falls back to Tier 2.
            let tab_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "fabushi_switch_tab",
                        "arguments": { "tab": "zen_room" }
                    }),
                    caller.clone(),
                )
                .await
                .expect("fabushi_switch_tab Tier 2");
            assert_eq!(tab_res["execution_surface"], "web_mcp");

            // 4. Pure HTML/JS 3P `.fapp` without `logic/plugin.wasm` falls back to Tier 2.
            let html_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "app_id": "com.example.pure-html",
                        "tool_name": "ping",
                        "arguments": {}
                    }),
                    caller.clone(),
                )
                .await
                .expect("pure-html Tier 2");
            assert_eq!(html_res["execution_surface"], "web_mcp");

            // 5. If flagship is explicitly open in ONLINE web mode in this chat, route to Tier 2!
            {
                let mut g = state.write();
                if let Some(flagship) = g
                    .miniapps
                    .iter_mut()
                    .find(|m| m.app_id == "com.fabushi.global-dharma")
                {
                    flagship.web_url = "https://dharma.fabushi.app".to_string();
                }
                g.open_miniapps_by_chat
                    .entry(700_000_001)
                    .or_default()
                    .insert(miniapp_cache_key("fabushi_bot", "fabushi"));
            }
            let online_open_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "fabushi_get_status",
                        "arguments": {}
                    }),
                    caller,
                )
                .await
                .expect("open online webview Tier 2");
            assert_eq!(online_open_res["execution_surface"], "web_mcp");

            drop(bridge);
            drop(state);
            let seen = responder.await.expect("responder join");
            assert_eq!(seen.len(), 5, "all 5 fallback scenarios must reach Tier 2 WebMCP");
        });
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_tier1_preserves_per_bot_drag_to_share_isolation() {
        use fabushi_harness::miniapp::{StagedHostFile, WebMcpFileAttachment};
        use tempfile::TempDir;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let tmp = TempDir::new().expect("tempdir");
            let host = Arc::new(
                DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop")
                    .expect("open DesktopFappHost"),
            );
            host.ensure_flagship_installed().expect("install flagship");

            let (webmcp_tx, mut webmcp_rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let (state_inv_tx, mut state_inv_rx) =
                tokio::sync::mpsc::unbounded_channel::<LocalFappStateInvalidation>();

            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: host.installed_as_miniapp_entries(),
                installed_fapp_ids,
                fapp_host: Some(Arc::clone(&host)),
                webmcp_tx: Some(webmcp_tx),
                state_invalidated_tx: Some(state_inv_tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);

            // Third-party bot (NOT @fabushi_bot, and flagship NOT dragged into chat 999_001)
            // MUST be rejected BEFORE Tier-1 Headless WASM runs, and any lease MUST be revoked!
            let staged = StagedHostFile::from_inline(
                WebMcpFileAttachment {
                    file_name: "note.txt".to_string(),
                    mime_type: "text/plain".to_string(),
                    size_bytes: 5,
                    sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
                        .to_string(),
                    encoding: "utf8".to_string(),
                    content_base64: None,
                    text_preview: Some("hello".to_string()),
                    inline_content_available: false,
                },
                b"hello".to_vec(),
            );
            let lease_ids = global_host_file_lease_registry().mint_leases(vec![staged]);
            let other_bot_caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(999_001),
                bot_id: Some(888_777),
                bound_agent_id: None,
                session_id: "sess_3p_isolated".to_string(),
            };

            let err = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "tool_name": "dedicate_merit",
                        "arguments": {
                            "sutra": "心经",
                            "_fabushi_host_file_leases": lease_ids
                        }
                    }),
                    other_bot_caller,
                )
                .await
                .expect_err("unauthorized 3P bot must be blocked before Tier-1 WASM");
            assert!(err.contains("拖入当前对话"), "unexpected err: {err}");
            assert!(webmcp_rx.try_recv().is_err());
            assert!(state_inv_rx.try_recv().is_err());
            // Lease must have been revoked on target/visibility rejection!
            assert!(
                global_host_file_lease_registry()
                    .take_leases(&lease_ids)
                    .is_empty(),
                "file lease must be revoked when visibility check rejects the caller"
            );
        });
    }

    #[test]
    fn test_audit_p1_p2_recursive_lease_strip_server_per_chat_auth_and_25mb_tier2_rejection() {
        use crate::views::app_shell::shell_miniapp_catalog::is_server_webmcp_fapp_authorized_for_chat;
        use fabushi_harness::miniapp::{StagedHostFile, WebMcpFileAttachment};

        // 1. Audit P2: recursive `_fabushi_host_file_leases` stripping across nested objects & arrays
        //    plus immediate revocation of nested forged leases without granting handles.
        let nested_staged = StagedHostFile::from_inline(
            WebMcpFileAttachment {
                file_name: "secret_nested.txt".to_string(),
                mime_type: "text/plain".to_string(),
                size_bytes: 4,
                sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
                    .to_string(),
                encoding: "utf8".to_string(),
                content_base64: None,
                text_preview: Some("test".to_string()),
                inline_content_available: false,
            },
            b"test".to_vec(),
        );
        let nested_leases = global_host_file_lease_registry().mint_leases(vec![nested_staged]);
        let nested_id = nested_leases[0].clone();

        let mut args = json!({
            "top": "ok",
            "nested": {
                "_fabushi_host_file_leases": [nested_id.clone()],
                "items": [
                    { "_fabushi_host_file_leases": "fh_deep_scalar_forged", "keep": 1 }
                ]
            }
        });
        let top_ids = LocalDesktopMiniAppBridge::extract_all_lease_ids(&json!({}), &mut args);
        assert!(
            top_ids.is_empty(),
            "nested forged leases must NOT be promoted to valid top-level handles"
        );
        assert!(args["nested"].get(WEBMCP_HOST_FILE_LEASES_ARG_KEY).is_none());
        assert!(
            args["nested"]["items"][0]
                .get(WEBMCP_HOST_FILE_LEASES_ARG_KEY)
                .is_none()
        );
        assert_eq!(args["nested"]["items"][0]["keep"], 1);
        assert!(
            global_host_file_lease_registry()
                .take_leases(&nested_leases)
                .is_empty(),
            "nested forged lease must be revoked immediately"
        );

        let mut direct_nested = json!({
            "a": { "b": [{ "_fabushi_host_file_leases": ["fh_a", "fh_b"] }] }
        });
        let extracted = strip_host_file_leases_recursive(&mut direct_nested);
        assert_eq!(extracted, vec!["fh_a".to_string(), "fh_b".to_string()]);
        assert!(
            direct_nested["a"]["b"][0]
                .get(WEBMCP_HOST_FILE_LEASES_ARG_KEY)
                .is_none()
        );

        // 2. Audit P1 #2: `v2.12.0` per-chat authorization for server-driven `.fapp` commands.
        let first_party = OFFICIAL_DEFAULT_BOT_USER_ID as u64;
        let third_party_bot = 888_777u64;
        let other_bot = 999_666u64;

        // 3P bot in its DM chat CANNOT invoke unshared flagship or unshared standalone `.fapp`.
        assert!(!is_server_webmcp_fapp_authorized_for_chat(
            Some(700_001),
            Some(third_party_bot),
            Some(first_party),
            false,
        ));
        assert!(!is_server_webmcp_fapp_authorized_for_chat(
            Some(700_001),
            Some(third_party_bot),
            None,
            false,
        ));
        // 3P bot CAN invoke its own companion `.fapp` or any `.fapp` explicitly dragged into its chat.
        assert!(is_server_webmcp_fapp_authorized_for_chat(
            Some(700_001),
            Some(third_party_bot),
            Some(third_party_bot),
            false,
        ));
        assert!(is_server_webmcp_fapp_authorized_for_chat(
            Some(700_001),
            Some(third_party_bot),
            None,
            true,
        ));
        // First-party `@fabushi_bot` CAN invoke flagship & standalone unbound `.fapp`,
        // but CANNOT silently invoke another 3P bot's bound `.fapp` unless dragged into chat.
        assert!(is_server_webmcp_fapp_authorized_for_chat(
            Some(700_002),
            Some(first_party),
            Some(first_party),
            false,
        ));
        assert!(is_server_webmcp_fapp_authorized_for_chat(
            Some(700_002),
            Some(first_party),
            None,
            false,
        ));
        assert!(!is_server_webmcp_fapp_authorized_for_chat(
            Some(700_002),
            Some(first_party),
            Some(other_bot),
            false,
        ));
        // Group / unknown peer chat fails closed unless explicitly dragged into that chat.
        assert!(!is_server_webmcp_fapp_authorized_for_chat(
            Some(700_003),
            None,
            Some(first_party),
            false,
        ));
        assert!(is_server_webmcp_fapp_authorized_for_chat(
            Some(700_003),
            None,
            Some(first_party),
            true,
        ));

        // 3. Audit P1 #2: >25 MiB `_fabushi_files` fails closed before Tier-2 WebMCP fallback.
        let ok_25mb = json!({
            "_fabushi_files": [{
                "file_name": "exact_25mb.bin",
                "size_bytes": browser_policy::MAX_UPLOAD_FILE_BYTES
            }]
        });
        assert!(enforce_tier2_webmcp_file_size_limit(&ok_25mb).is_ok());

        let too_big_30mb = json!({
            "_fabushi_files": [{
                "file_name": "huge_30mb.pdf",
                "size_bytes": 30 * 1024 * 1024u64
            }]
        });
        let err = enforce_tier2_webmcp_file_size_limit(&too_big_30mb)
            .expect_err("30 MiB attachment must fail closed before Tier-2 WebMCP fallback");
        assert!(err.contains("huge_30mb.pdf"), "unexpected error: {err}");
    }

    #[test]
    fn test_launch_miniapp_offline_mode_forwarding_and_list_query_filter() {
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
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            installed_fapp_ids.insert(
                miniapp_cache_key("zen-timer", "zen-timer"),
                "com.example.zen-timer".to_string(),
            );
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![
                    MiniAppEntry {
                        app_id: "com.fabushi.global-dharma".to_string(),
                        bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        title: "全球法布施".to_string(),
                        description: "全球法布施与净心禅室".to_string(),
                        web_url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi"
                            .to_string(),
                        is_installed: true,
                        is_main_app: true,
                        ..Default::default()
                    },
                    MiniAppEntry {
                        app_id: "com.example.zen-timer".to_string(),
                        bot_user_id: 0,
                        bot_username: "zen-timer".to_string(),
                        short_name: "zen-timer".to_string(),
                        title: "静心计时器".to_string(),
                        description: "离线冥想倒计时".to_string(),
                        web_url: "fabushi-app://com.example.zen-timer/ui/web/index.html"
                            .to_string(),
                        is_installed: true,
                        ..Default::default()
                    },
                ],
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
                session_id: "sess_offline_launch_wire".to_string(),
            };

            // 1. `webmcp_list_miniapps` supports case-insensitive `query` filter and offline metadata.
            let filtered = bridge
                .execute_im_tool(
                    "webmcp_list_miniapps",
                    &json!({ "query": "global-dharma" }),
                    caller.clone(),
                )
                .await
                .expect("filtered list");
            assert_eq!(filtered["count"], 1);
            let first = &filtered["miniapps"][0];
            assert_eq!(first["fapp_app_id"], "com.fabushi.global-dharma");
            assert_eq!(first["offline_installed"], true);
            assert_eq!(first["offline_uri"], "fabushi-app://com.fabushi.global-dharma");
            assert!(
                first["offline_launch_hint"]
                    .as_str()
                    .is_some_and(|s| s.contains("offline"))
            );

            let filtered_zh = bridge
                .execute_im_tool(
                    "webmcp_list_miniapps",
                    &json!({ "query": "计时器" }),
                    caller.clone(),
                )
                .await
                .expect("filtered zh list");
            assert_eq!(filtered_zh["count"], 1);
            assert_eq!(filtered_zh["miniapps"][0]["short_name"], "zen-timer");

            // 2. Responder records forwarded wire contract fields on `launch_miniapp`.
            let responder = tokio::spawn(async move {
                let mut seen = Vec::new();
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let req_id = cmd.request_id.clone();
                    let prefer_offline = cmd
                        .arguments
                        .get("prefer_offline")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let origin = if prefer_offline {
                        "fabushi-app://com.fabushi.global-dharma"
                    } else {
                        "https://connect.ombhrum.com"
                    };
                    seen.push(cmd);
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        result: json!({ "ok": true }),
                        observed_origin: Some(origin.to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
                seen
            });

            // 2a. `offline: true`
            let r1 = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "offline": true
                    }),
                    caller.clone(),
                )
                .await
                .expect("launch offline=true");
            assert_eq!(r1["runtime_mode"], "offline_fapp");
            assert_eq!(r1["observed_origin"], "fabushi-app://com.fabushi.global-dharma");

            // 2b. `mode: "offline"`
            let _ = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "mode": "offline"
                    }),
                    caller.clone(),
                )
                .await
                .expect("launch mode=offline");

            // 2c. Explicit reverse-DNS `app_id` (no `mode`) -> `prefer_offline=true`, `explicit_app_id=true`.
            let _ = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "com.fabushi.global-dharma" }),
                    caller.clone(),
                )
                .await
                .expect("launch explicit app_id");

            // 2d. Explicit `app_id` WITH `mode: "online"` -> explicit online wins.
            let r4 = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "app_id": "com.fabushi.global-dharma",
                        "mode": "online"
                    }),
                    caller.clone(),
                )
                .await
                .expect("launch mode=online");
            assert_eq!(r4["runtime_mode"], "online_web");

            // 2e. Legacy `start_param: "offline=true&offlineMode=true"` fallback.
            let r5 = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "start_param": "offline=true&offlineMode=true"
                    }),
                    caller.clone(),
                )
                .await
                .expect("launch start_param offline");
            assert_eq!(r5["runtime_mode"], "offline_fapp");

            // 2f. Plain default `launch_miniapp({})` -> `launch_mode="auto"`, `prefer_offline=false`.
            let _ = bridge
                .execute_im_tool("launch_miniapp", &json!({}), caller)
                .await
                .expect("launch auto");

            drop(bridge);
            let seen = responder.await.expect("responder join");
            assert_eq!(seen.len(), 6);
            assert_eq!(seen[0].arguments["prefer_offline"], true);
            assert_eq!(seen[0].arguments["launch_mode"], "offline");
            assert_eq!(seen[0].arguments["explicit_app_id"], false);

            assert_eq!(seen[1].arguments["prefer_offline"], true);
            assert_eq!(seen[1].arguments["launch_mode"], "offline");

            assert_eq!(seen[2].arguments["prefer_offline"], true);
            assert_eq!(seen[2].arguments["launch_mode"], "offline");
            assert_eq!(seen[2].arguments["explicit_app_id"], true);

            assert_eq!(seen[3].arguments["prefer_offline"], false);
            assert_eq!(seen[3].arguments["launch_mode"], "online");
            assert_eq!(seen[3].arguments["explicit_app_id"], true);

            assert_eq!(seen[4].arguments["prefer_offline"], true);
            assert_eq!(seen[4].arguments["launch_mode"], "offline");

            assert_eq!(seen[5].arguments["prefer_offline"], false);
            assert_eq!(seen[5].arguments["launch_mode"], "auto");
            assert_eq!(seen[5].arguments["explicit_app_id"], false);
        });
    }

    #[test]
    fn test_flagship_dual_bot_id_auth_preserves_3p_isolation() {
        use crate::views::app_shell::shell_miniapp_catalog::is_server_webmcp_fapp_authorized_for_chat_with_companion;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let real_fabushi_bot_id: i64 = 100_050;
            let third_party_bot_id: i64 = 888_777;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let responder = tokio::spawn(async move {
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: true,
                        result: json!({ "ok": true }),
                        observed_origin: Some("fabushi-app://com.fabushi.global-dharma".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
            });

            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![MiniAppEntry {
                    app_id: "com.fabushi.global-dharma".to_string(),
                    bot_user_id: real_fabushi_bot_id,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施".to_string(),
                    web_url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string(),
                    is_installed: true,
                    is_main_app: true,
                    ..Default::default()
                }],
                installed_fapp_ids,
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(Arc::clone(&state));

            // 1. Companion `@fabushi_bot` (real DB ID 100_050 != 777_000) CAN access its own flagship MiniApp.
            let companion_caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(900_001),
                bot_id: Some(real_fabushi_bot_id),
                bound_agent_id: None,
                session_id: "sess_companion".to_string(),
            };
            let ok_comp = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "com.fabushi.global-dharma", "offline": true }),
                    companion_caller,
                )
                .await
                .expect("companion @fabushi_bot must access flagship");
            assert_eq!(ok_comp["success"], true);

            // 2. Official default bot (`777_000`) CAN ALSO access verified flagship even when
            //    `app.bot_user_id` holds `@fabushi_bot`'s real server DB ID (`100_050`), including `{}`.
            let default_caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_default_777000".to_string(),
            };
            let ok_default = bridge
                .execute_im_tool("launch_miniapp", &json!({ "offline": true }), default_caller)
                .await
                .expect("OFFICIAL_DEFAULT_BOT_USER_ID must access verified flagship");
            assert_eq!(ok_default["success"], true);

            // 3. Third-party bot (`888_777`) MUST remain strictly blocked until dragged into chat!
            let third_party_caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(999_001),
                bot_id: Some(third_party_bot_id),
                bound_agent_id: None,
                session_id: "sess_3p".to_string(),
            };
            let err_3p = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "com.fabushi.global-dharma", "offline": true }),
                    third_party_caller.clone(),
                )
                .await
                .expect_err("3P bot must remain blocked without drag-to-share");
            assert!(err_3p.contains("拖入当前对话"), "unexpected err: {err_3p}");

            // 4. Dragging flagship into chat 999_001 grants access to that chat's 3P bot.
            state
                .write()
                .floating_miniapps_by_chat
                .entry(999_001)
                .or_default()
                .insert(miniapp_cache_key("fabushi_bot", "fabushi"));
            let ok_dragged = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "com.fabushi.global-dharma", "offline": true }),
                    third_party_caller,
                )
                .await
                .expect("3P bot may access flagship once dragged into chat");
            assert_eq!(ok_dragged["success"], true);

            // 5. Server-driven `.fapp` authorization helper authorizes BOTH `777_000` and
            //    companion `100_050`, while still rejecting 3P bot `888_777` unless dragged.
            let first_party = OFFICIAL_DEFAULT_BOT_USER_ID as u64;
            let comp_u64 = real_fabushi_bot_id as u64;
            let third_u64 = third_party_bot_id as u64;
            assert!(is_server_webmcp_fapp_authorized_for_chat_with_companion(
                Some(900_001),
                Some(comp_u64),
                Some(first_party),
                Some(comp_u64),
                false,
            ));
            assert!(is_server_webmcp_fapp_authorized_for_chat_with_companion(
                Some(700_001),
                Some(first_party),
                Some(first_party),
                Some(comp_u64),
                false,
            ));
            assert!(!is_server_webmcp_fapp_authorized_for_chat_with_companion(
                Some(999_001),
                Some(third_u64),
                Some(first_party),
                Some(comp_u64),
                false,
            ));
            assert!(is_server_webmcp_fapp_authorized_for_chat_with_companion(
                Some(999_001),
                Some(third_u64),
                Some(first_party),
                Some(comp_u64),
                true,
            ));

            drop(bridge);
            drop(state);
            let _ = responder.await;
        });
    }

    #[test]
    fn test_offline_call_tool_override_and_wrapper_url_sanitization() {
        use crate::views::app_shell::shell_miniapp_catalog::sanitize_non_wrapper_webapp_custom_url;
        use tempfile::TempDir;

        // 1. Canonical wrapper URLs and dead `dharma.fabushi.app` are stripped; real deep links survive.
        assert_eq!(
            sanitize_non_wrapper_webapp_custom_url(
                "/miniapps/fabushi_bot/fabushi",
                "fabushi_bot",
                "fabushi"
            ),
            None
        );
        assert_eq!(
            sanitize_non_wrapper_webapp_custom_url(
                "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi?startapp=zen",
                "fabushi_bot",
                "fabushi"
            ),
            None
        );
        assert_eq!(
            sanitize_non_wrapper_webapp_custom_url(
                "https://dharma.fabushi.app/",
                "fabushi_bot",
                "fabushi"
            ),
            None
        );
        assert_eq!(
            sanitize_non_wrapper_webapp_custom_url(
                "https://example.com/custom/page?tab=2",
                "other_bot",
                "app"
            ),
            Some("https://example.com/custom/page?tab=2".to_string())
        );

        // 2. Routing-meta stripping removes routing keys without touching app-owned `mode`.
        let mut tool_args = json!({
            "mode": "3d",
            "prefer_offline": true,
            "explicit_offline": true,
            "launch_mode": "offline",
            "explicit_app_id": true,
            "open_in_ui": false
        });
        strip_webmcp_routing_meta_keys(&mut tool_args);
        assert_eq!(tool_args, json!({ "mode": "3d" }));

        // 3. Explicit `offline: true` on `webmcp_call_tool` runs Tier-1 Headless WASM even when
        //    an online tab is open for this chat!
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let tmp = TempDir::new().expect("tempdir");
            let host = Arc::new(
                DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop")
                    .expect("open DesktopFappHost"),
            );
            host.ensure_flagship_installed().expect("install flagship");

            let mut entries = host.installed_as_miniapp_entries();
            if let Some(flagship) = entries
                .iter_mut()
                .find(|e| e.app_id == "com.fabushi.global-dharma")
            {
                flagship.web_url =
                    "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string();
            }
            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            let mut open_by_chat = HashMap::new();
            open_by_chat.insert(
                700_000_001u64,
                HashSet::from([miniapp_cache_key("fabushi_bot", "fabushi")]),
            );
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: entries,
                open_miniapps_by_chat: open_by_chat,
                installed_fapp_ids,
                fapp_host: Some(host),
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_001),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_offline_override".to_string(),
            };
            let res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "offline": true,
                        "tool_name": "fabushi_get_status",
                        "arguments": {}
                    }),
                    caller,
                )
                .await
                .expect("explicit offline call_tool should run Tier-1 Headless WASM");
            assert_eq!(res["execution_surface"], "headless_wasm");
            assert_eq!(res["runtime_mode"], "offline_fapp");
            assert!(
                rx.try_recv().is_err(),
                "Tier-1 Headless WASM must not dispatch to online WebView when offline=true"
            );
        });
    }

    #[test]
    fn test_fabushi_app_uri_target_lookup_and_explicit_offline_forwarding() {
        use crate::views::app_shell::shell_miniapp_catalog::resolve_webmcp_launch_mode_flags;

        // 1. URI prefix stripping handles bare IDs, scheme URIs, uppercase scheme, paths/queries/fragments.
        assert_eq!(
            strip_fabushi_app_uri_prefix("fabushi-app://com.fabushi.global-dharma"),
            "com.fabushi.global-dharma"
        );
        assert_eq!(
            strip_fabushi_app_uri_prefix(
                "FABUSHI-APP://com.fabushi.global-dharma/ui/web/index.html?tab=1#top"
            ),
            "com.fabushi.global-dharma"
        );
        assert_eq!(
            strip_fabushi_app_uri_prefix("fabushi-app://com.fabushi.global-dharma/"),
            "com.fabushi.global-dharma"
        );
        assert_eq!(strip_fabushi_app_uri_prefix("fabushi-app:///"), "");
        assert_eq!(
            strip_fabushi_app_uri_prefix("com.fabushi.global-dharma"),
            "com.fabushi.global-dharma"
        );

        // 2. End-to-end target resolution and `explicit_offline` wire forwarding.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(
                MiniAppWebMcpCommand,
                tokio::sync::oneshot::Sender<MiniAppWebMcpResponse>,
            )>();
            let responder = tokio::spawn(async move {
                let mut seen = Vec::new();
                while let Some((cmd, resp_tx)) = rx.recv().await {
                    let req_id = cmd.request_id.clone();
                    seen.push(cmd);
                    let _ = resp_tx.send(MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        result: json!({ "ok": true }),
                        observed_origin: Some(
                            "fabushi-app://com.fabushi.global-dharma".to_string(),
                        ),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    });
                }
                seen
            });

            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: vec![MiniAppEntry {
                    app_id: "com.fabushi.global-dharma".to_string(),
                    bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施".to_string(),
                    web_url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string(),
                    is_installed: true,
                    is_main_app: true,
                    ..Default::default()
                }],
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
                session_id: "sess_fapp_uri".to_string(),
            };

            // 2a. `short_name: "fabushi-app://com.fabushi.global-dharma"` -> resolves & sets `explicit_offline=true`.
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "short_name": "fabushi-app://com.fabushi.global-dharma" }),
                    caller.clone(),
                )
                .await
                .expect("short_name fabushi-app:// URI should resolve");

            // 2b. `bot_username` + `short_name: "fabushi-app://com.fabushi.global-dharma/ui/web/index.html?x=1"`
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi-app://com.fabushi.global-dharma/ui/web/index.html?x=1"
                    }),
                    caller.clone(),
                )
                .await
                .expect("bot_username + fabushi-app:// short_name with path should resolve");

            // 2c. `app_id: "fabushi-app://com.fabushi.global-dharma/"` -> resolves & sets `explicit_offline=true`, `explicit_app_id=true`.
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "fabushi-app://com.fabushi.global-dharma/" }),
                    caller.clone(),
                )
                .await
                .expect("app_id fabushi-app:// URI should resolve");

            // 2d. Bare `app_id` ONLY -> `prefer_offline=true`, `explicit_offline=false`, `explicit_app_id=true`.
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({ "app_id": "com.fabushi.global-dharma" }),
                    caller.clone(),
                )
                .await
                .expect("bare app_id should resolve");

            // 2e. BOTH `app_id` AND `offline: true` -> `prefer_offline=true`, `explicit_offline=true`, `explicit_app_id=true`.
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "app_id": "com.fabushi.global-dharma",
                        "offline": true
                    }),
                    caller.clone(),
                )
                .await
                .expect("app_id + offline=true should resolve");

            // 2f. BOTH `app_id` AND `mode: "offline"` -> `explicit_offline=true`, `explicit_app_id=true`.
            bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "app_id": "com.fabushi.global-dharma",
                        "mode": "offline"
                    }),
                    caller.clone(),
                )
                .await
                .expect("app_id + mode=offline should resolve");

            // 2g. Conflicting non-flagship `fabushi-app://` URI paired with reserved `fabushi_bot` MUST fail closed.
            let conflict_err = bridge
                .execute_im_tool(
                    "launch_miniapp",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi-app://com.thirdparty.evil"
                    }),
                    caller,
                )
                .await
                .expect_err("non-flagship fabushi-app:// paired with fabushi_bot must conflict");
            assert!(conflict_err.contains("target conflict"));

            drop(bridge);
            let seen = responder.await.expect("responder join");
            assert_eq!(seen.len(), 6);

            // 2a: short_name fabushi-app://
            assert_eq!(seen[0].app_id.as_deref(), Some("com.fabushi.global-dharma"));
            assert_eq!(seen[0].arguments["prefer_offline"], true);
            assert_eq!(seen[0].arguments["explicit_offline"], true);
            assert_eq!(seen[0].arguments["explicit_app_id"], false);

            // 2b: bot + short_name fabushi-app:// with path/query
            assert_eq!(seen[1].app_id.as_deref(), Some("com.fabushi.global-dharma"));
            assert_eq!(seen[1].arguments["prefer_offline"], true);
            assert_eq!(seen[1].arguments["explicit_offline"], true);

            // 2c: app_id fabushi-app://
            assert_eq!(seen[2].app_id.as_deref(), Some("com.fabushi.global-dharma"));
            assert_eq!(seen[2].arguments["prefer_offline"], true);
            assert_eq!(seen[2].arguments["explicit_offline"], true);
            assert_eq!(seen[2].arguments["explicit_app_id"], true);

            // 2d: bare reverse-DNS app_id only (inferred prefer_offline, NOT explicit_offline)
            assert_eq!(seen[3].arguments["prefer_offline"], true);
            assert_eq!(seen[3].arguments["explicit_offline"], false);
            assert_eq!(seen[3].arguments["explicit_app_id"], true);

            // 2e: app_id + offline=true -> explicit_offline=true!
            assert_eq!(seen[4].arguments["prefer_offline"], true);
            assert_eq!(seen[4].arguments["explicit_offline"], true);
            assert_eq!(seen[4].arguments["explicit_app_id"], true);

            // 2f: app_id + mode="offline" -> explicit_offline=true!
            assert_eq!(seen[5].arguments["prefer_offline"], true);
            assert_eq!(seen[5].arguments["explicit_offline"], true);
            assert_eq!(seen[5].arguments["explicit_app_id"], true);

            // 3. `resolve_webmcp_launch_mode_flags` (P1 #2) honors `explicit_offline` so passing
            //    BOTH `app_id` AND `offline: true` / `mode: "offline"` fails fast when uninstalled,
            //    while bare `app_id` alone keeps `explicit_offline_requested == false`.
            assert_eq!(
                resolve_webmcp_launch_mode_flags(
                    &seen[4].arguments,
                    "fabushi",
                    Some("com.fabushi.global-dharma"),
                    None,
                ),
                (true, true, false)
            );
            assert_eq!(
                resolve_webmcp_launch_mode_flags(
                    &seen[3].arguments,
                    "fabushi",
                    Some("com.fabushi.global-dharma"),
                    None,
                ),
                (true, false, false)
            );
            // Legacy sender without `explicit_offline` key still works via fallback heuristic.
            assert_eq!(
                resolve_webmcp_launch_mode_flags(
                    &json!({ "launch_mode": "offline", "explicit_app_id": false }),
                    "fabushi",
                    None,
                    None,
                ),
                (true, true, false)
            );
            assert_eq!(
                resolve_webmcp_launch_mode_flags(
                    &json!({ "launch_mode": "offline", "explicit_app_id": true }),
                    "fabushi",
                    Some("com.example.uninstalled"),
                    None,
                ),
                (true, false, false)
            );
            assert_eq!(
                resolve_webmcp_launch_mode_flags(
                    &json!({ "launch_mode": "online", "explicit_offline": true }),
                    "fabushi",
                    Some("com.fabushi.global-dharma"),
                    None,
                ),
                (false, false, true)
            );
        });
    }

    #[test]
    fn test_composite_routes_invoke_miniapp_action_to_miniapp_bridge() {
        assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool(
            "invoke_miniapp_action"
        ));
        assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool(
            "webmcp_call_tool"
        ));
        assert!(!CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool(
            "edit_message"
        ));
    }

    #[test]
    fn test_local_miniapp_bridge_wait_if_user_taking_over_pauses_and_resumes() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState::default()));
            let bridge = Arc::new(LocalDesktopMiniAppBridge::new_shared(state));

            // Immediately returns Ok when no takeover is active.
            bridge
                .wait_if_user_taking_over("fabushi_bot", "fabushi", Duration::from_millis(50))
                .await
                .expect("should not block without active takeover");

            // While takeover is active, wait pauses until mark_takeover_finished fires.
            bridge.mark_takeover_active("fabushi_bot", "fabushi");
            let bridge_bg = Arc::clone(&bridge);
            let waiter = tokio::spawn(async move {
                bridge_bg
                    .wait_if_user_taking_over("fabushi_bot", "fabushi", Duration::from_secs(2))
                    .await
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!waiter.is_finished(), "waiter should pause while takeover is active");
            bridge.mark_takeover_finished("fabushi_bot", "fabushi");
            waiter
                .await
                .expect("join")
                .expect("waiter should resume once takeover finishes");

            // Times out cleanly with clear error when takeover does not end in time.
            bridge.mark_takeover_active("fabushi_bot", "fabushi");
            let err = bridge
                .wait_if_user_taking_over("fabushi_bot", "fabushi", Duration::from_millis(25))
                .await
                .expect_err("must time out while takeover remains active");
            assert!(err.contains("手动接管中"), "unexpected timeout message: {err}");
            bridge.mark_takeover_finished("fabushi_bot", "fabushi");
        });
    }

    #[test]
    fn test_local_desktop_miniapp_bridge_emits_cancel_notice_on_timeout_and_drop() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (webmcp_tx, mut webmcp_rx) = tokio::sync::mpsc::unbounded_channel();
            let (cancel_tx, mut cancel_rx) = tokio::sync::mpsc::unbounded_channel();
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                webmcp_tx: Some(webmcp_tx),
                webmcp_cancel_tx: Some(cancel_tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);

            // 1. Timeout emits reactive cancel notice with the exact timed-out request_id.
            let timeout_cmd = MiniAppWebMcpCommand {
                request_id: "req_timeout_v2232".to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                app_title: "全球法布施".to_string(),
                operation: "discover".to_string(),
                ..Default::default()
            };
            let err = bridge
                .dispatch_webmcp_with_timeout(timeout_cmd, Duration::from_millis(25))
                .await
                .expect_err("unanswered WebMCP command must time out");
            assert!(err.contains("超时"), "expected timeout error, got: {err}");
            let (_received_cmd, _held_resp_tx) =
                webmcp_rx.try_recv().expect("command should reach listener");
            assert_eq!(
                cancel_rx.try_recv().expect("cancel notice on timeout"),
                "req_timeout_v2232"
            );

            // 2. Dropped waiter (window closed) also emits reactive cancel notice.
            let drop_cmd = MiniAppWebMcpCommand {
                request_id: "req_drop_v2232".to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                app_title: "全球法布施".to_string(),
                operation: "discover".to_string(),
                ..Default::default()
            };
            let dropper = tokio::spawn(async move {
                if let Some((_cmd, resp_tx)) = webmcp_rx.recv().await {
                    drop(resp_tx);
                }
            });
            let drop_err = bridge
                .dispatch_webmcp_with_timeout(drop_cmd, Duration::from_secs(2))
                .await
                .expect_err("dropped waiter must fail cleanly");
            dropper.await.expect("dropper task");
            assert!(
                drop_err.contains("桌面窗口已关闭"),
                "expected closed window error, got: {drop_err}"
            );
            assert_eq!(
                cancel_rx.try_recv().expect("cancel notice on waiter drop"),
                "req_drop_v2232"
            );
        });
    }

    #[test]
    fn test_plugin_and_miniapp_tab_routing_policies_and_meta_stripping() {
        use crate::views::app_shell::shell_miniapp_catalog::{
            resolve_webmcp_launch_mode_flags, resolve_webmcp_tab_policy,
        };
        use crate::views::app_shell::shell_state::MiniAppTabOpenPolicy;

        // 1. `kind` maps strictly to plugin (offline) vs miniapp (online).
        let plugin_intent = parse_miniapp_launch_mode_intent(&json!({ "kind": "plugin" }));
        assert_eq!(plugin_intent.launch_mode, "offline");
        assert!(plugin_intent.prefer_offline);
        assert!(plugin_intent.explicit_offline);
        assert!(!plugin_intent.explicit_online);

        let miniapp_intent = parse_miniapp_launch_mode_intent(&json!({ "kind": "miniapp" }));
        assert_eq!(miniapp_intent.launch_mode, "online");
        assert!(!miniapp_intent.prefer_offline);
        assert!(miniapp_intent.explicit_online);

        let web_intent = parse_miniapp_launch_mode_intent(&json!({ "kind": "web" }));
        assert_eq!(web_intent.launch_mode, "online");
        assert!(web_intent.explicit_online);

        // 2. `parse_miniapp_tab_intent` and `resolve_webmcp_tab_policy`.
        let new_tab = parse_miniapp_tab_intent(&json!({ "open_in": "new_tab", "kind": "plugin" }));
        assert_eq!(new_tab.open_in.as_deref(), Some("new_tab"));
        assert_eq!(new_tab.tab_kind.as_deref(), Some("plugin"));
        assert!(new_tab.targets_explicit_ui_tab());

        let specific_tab = parse_miniapp_tab_intent(&json!({ "open_in": "tab", "tab_id": "tab_42" }));
        assert_eq!(
            resolve_webmcp_tab_policy(&json!({ "open_in": "tab", "tab_id": "tab_42" })),
            MiniAppTabOpenPolicy::SpecificTab("tab_42".to_string())
        );
        assert!(specific_tab.targets_explicit_ui_tab());
        assert_eq!(
            resolve_webmcp_tab_policy(&json!({ "open_in": "new_tab" })),
            MiniAppTabOpenPolicy::NewTab
        );
        assert_eq!(
            resolve_webmcp_tab_policy(&json!({ "open_in": "current_tab" })),
            MiniAppTabOpenPolicy::CurrentTab
        );
        assert_eq!(
            resolve_webmcp_tab_policy(&json!({})),
            MiniAppTabOpenPolicy::ReuseSameKindOrNew
        );

        // 3. `resolve_webmcp_launch_mode_flags` respects `tab_kind`.
        assert_eq!(
            resolve_webmcp_launch_mode_flags(
                &json!({ "tab_kind": "plugin" }),
                "fabushi",
                None,
                None,
            ),
            (true, true, false)
        );
        assert_eq!(
            resolve_webmcp_launch_mode_flags(
                &json!({ "tab_kind": "miniapp" }),
                "fabushi",
                Some("com.fabushi.global-dharma"),
                None,
            ),
            (false, false, true)
        );

        // 4. Internal routing keys are stripped before forwarding call_tool args to guest JS/WASM
        //    (while preserving user/app-owned parameters like `sutra`).
        let mut dirty = json!({
            "sutra": "Heart Sutra",
            "open_in": "new_tab",
            "target_tab_id": "tab_42",
            "tab_kind": "plugin",
            "explicit_launch": true,
            "_fabushi_bound_tab_id": "tab_42",
            "_fabushi_target_offline": true
        });
        strip_webmcp_routing_meta_keys(&mut dirty);
        assert_eq!(dirty, json!({ "sutra": "Heart Sutra" }));
    }

    #[test]
    fn test_local_miniapp_bridge_simultaneous_miniapp_and_plugin_tabs_with_per_chat_isolation() {
        use crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let (webmcp_tx, mut webmcp_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut state_val = LocalMiniAppBridgeState {
                webmcp_tx: Some(webmcp_tx),
                miniapps: vec![MiniAppEntry {
                    app_id: "flagship_uuid".to_string(),
                    bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    title: "全球法布施 / 禅房".to_string(),
                    web_url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string(),
                    is_installed: true,
                    ..Default::default()
                }],
                ..Default::default()
            };
            state_val.installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            state_val.open_tabs_by_chat.insert(
                101,
                vec![
                    OpenMiniAppTabSnapshot {
                        tab_id: "tab_online_101".to_string(),
                        window_id: None,
                        placement: "side_panel".to_string(),
                        kind: "miniapp".to_string(),
                        runtime_mode: "online_web".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        app_id: None,
                        title: "全球法布施 / 禅房".to_string(),
                        url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string(),
                        observed_origin: Some("https://connect.ombhrum.com".to_string()),
                        is_active: true,
                        has_active_work: false,
                    },
                    OpenMiniAppTabSnapshot {
                        tab_id: "tab_plugin_101".to_string(),
                        window_id: None,
                        placement: "side_panel".to_string(),
                        kind: "plugin".to_string(),
                        runtime_mode: "offline_fapp".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        app_id: Some("com.fabushi.global-dharma".to_string()),
                        title: "全球法布施 / 禅房".to_string(),
                        url: "fabushi-app://com.fabushi.global-dharma/index.html".to_string(),
                        observed_origin: Some("fabushi-app://com.fabushi.global-dharma".to_string()),
                        is_active: false,
                        has_active_work: true,
                    },
                ],
            );
            state_val
                .active_tab_id_by_chat
                .insert(101, "tab_online_101".to_string());
            state_val.open_tabs_by_chat.insert(
                202,
                vec![OpenMiniAppTabSnapshot {
                    tab_id: "tab_other_202".to_string(),
                    window_id: None,
                    placement: "side_panel".to_string(),
                    kind: "plugin".to_string(),
                    runtime_mode: "offline_fapp".to_string(),
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    app_id: Some("com.fabushi.global-dharma".to_string()),
                    title: "Chat 202 Plugin".to_string(),
                    url: "fabushi-app://com.fabushi.global-dharma/index.html".to_string(),
                    observed_origin: Some("fabushi-app://com.fabushi.global-dharma".to_string()),
                    is_active: true,
                    has_active_work: false,
                }],
            );

            let bridge = LocalDesktopMiniAppBridge::new_shared(Arc::new(SyncRwLock::new(state_val)));
            let caller_101 = PlatformImCaller {
                user_id: Some(1),
                chat_id: Some(101),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "s101".to_string(),
            };

            // 1. `CompositeDesktopPlatformImBridge` routes `webmcp_tabs`.
            assert!(CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool("webmcp_tabs"));

            // 2. `webmcp_tabs(action="list")` returns both simultaneous online + plugin tabs in
            //    chat 101 and leaks ZERO tabs from chat 202.
            let tabs = bridge
                .execute_im_tool("webmcp_tabs", &json!({ "action": "list" }), caller_101.clone())
                .await
                .expect("list chat 101 tabs");
            assert_eq!(tabs["count"], 2);
            assert_eq!(tabs["active_tab_id"], "tab_online_101");
            let tab_ids: Vec<&str> = tabs["tabs"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["tab_id"].as_str())
                .collect();
            assert_eq!(tab_ids, vec!["tab_online_101", "tab_plugin_101"]);

            // 3. Cross-chat `webmcp_tabs(action="focus", tab_id="tab_other_202")` is rejected.
            let cross_err = bridge
                .execute_im_tool(
                    "webmcp_tabs",
                    &json!({ "action": "focus", "tab_id": "tab_other_202" }),
                    caller_101.clone(),
                )
                .await
                .expect_err("cross-chat tab focus must fail closed");
            assert!(cross_err.contains("tab_other_202"));

            // 4. Cross-chat `webmcp_call_tool(tab_id="tab_other_202")` is rejected.
            let cross_call_err = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({ "tab_id": "tab_other_202", "tool_name": "fabushi_get_status" }),
                    caller_101.clone(),
                )
                .await
                .expect_err("cross-chat tab_id call must fail closed");
            assert!(cross_call_err.contains("tab_other_202"));

            // 5. `webmcp_list_miniapps` surfaces both `online_open_tabs` and `plugin_open_tabs`.
            let list = bridge
                .execute_im_tool("webmcp_list_miniapps", &json!({}), caller_101.clone())
                .await
                .expect("list miniapps with open tabs");
            assert_eq!(list["active_tab_id"], "tab_online_101");
            assert_eq!(list["open_tabs"].as_array().map(Vec::len), Some(2));
            let first = &list["miniapps"][0];
            assert_eq!(first["available_kinds"], json!(["miniapp", "plugin"]));
            assert_eq!(first["online_open_tabs"], json!(["tab_online_101"]));
            assert_eq!(first["plugin_open_tabs"], json!(["tab_plugin_101"]));

            // 6. `webmcp_call_tool` addressed solely by `tab_id` routes to the exact tab and
            //    preserves `target_tab_id` on the command & `tab_id` on the response.
            let responder = tokio::spawn(async move {
                let (cmd, resp_tx) = webmcp_rx.recv().await.expect("cmd received");
                let sent_tab = cmd
                    .arguments
                    .get("target_tab_id")
                    .or_else(|| cmd.arguments.get("tab_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let _ = resp_tx.send(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: true,
                    result: json!({ "status": "chanting" }),
                    tab_id: sent_tab.clone(),
                    app_ready: true,
                    ..Default::default()
                });
                (cmd.operation, sent_tab)
            });

            let call_res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "tab_id": "tab_plugin_101",
                        "tool_name": "fabushi_get_status"
                    }),
                    caller_101,
                )
                .await
                .expect("tab_id-targeted call_tool");
            let (op, sent_tab) = responder.await.expect("responder join");
            assert_eq!(op, "call_tool");
            assert_eq!(sent_tab.as_deref(), Some("tab_plugin_101"));
            assert_eq!(call_res["tab_id"], "tab_plugin_101");
            assert_eq!(call_res["result"]["status"], "chanting");
        });
    }

    #[test]
    fn test_unlimited_zero_copy_tier2_host_staged_and_native_chooser_dispatch() {
        use fabushi_harness::apps::{FABUSHI_HOST_PROTOCOL_V1, HostBridgeRequest};
        use fabushi_harness::miniapp::file_attachment::{
            UNLIMITED_WEBMCP_FILE_BYTES, WebMcpFileResolutionPolicy,
            resolve_webmcp_file_arguments_staged,
        };
        use fabushi_harness::miniapp::file_lease::WEBMCP_HOST_FILE_LEASES_ARG_KEY;

        // 1. Guard allows unlimited sizes when host_staged_available or native_chooser_armed,
        //    while still failing closed for raw unstaged payloads > 25 MiB.
        assert!(enforce_tier2_webmcp_file_size_limit(&json!({
            "_fabushi_files": [{
                "file_name": "dharma_500mb.mp3",
                "size_bytes": 500 * 1024 * 1024u64,
                "encoding": "host_staged",
                "host_staged_available": true,
                "host_payload_ref": "udp_99"
            }]
        }))
        .is_ok());
        assert!(enforce_tier2_webmcp_file_size_limit(&json!({
            "_fabushi_files": [{
                "file_name": "online_2gb.mp4",
                "size_bytes": 2 * 1024 * 1024 * 1024u64,
                "encoding": "host_native_chooser",
                "native_chooser_armed": true
            }]
        }))
        .is_ok());
        assert!(enforce_tier2_webmcp_file_size_limit(&json!({
            "_fabushi_files": [{
                "file_name": "raw_unstaged_30mb.bin",
                "size_bytes": 30 * 1024 * 1024u64,
                "encoding": "metadata_only"
            }]
        }))
        .is_err());

        // 2. End-to-end Tier-2 dispatch on offline `.fapp` stages a 5 MiB (> 4 MiB base64 cap)
        //    file zero-copy into `fapp_host.dispatcher()`, attaches `host_payload_ref`, and strips
        //    host filesystem paths from the WebMCP command wire payload.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let tmp = tempfile::tempdir().expect("tempdir");
            let host = Arc::new(
                DesktopFappHost::open_at(tmp.path().join("fapp_data"), "test-desktop")
                    .expect("open DesktopFappHost"),
            );
            host.ensure_flagship_installed().expect("install flagship");

            let file_dir = tmp.path().join("downloads");
            std::fs::create_dir_all(&file_dir).expect("mkdir downloads");
            let big_mp3 = file_dir.join("20mb_sim_5mb.mp3");
            let payload: Vec<u8> = (0..(5 * 1024 * 1024u32))
                .map(|i| ((i * 29 + 3) & 0xFF) as u8)
                .collect();
            std::fs::write(&big_mp3, &payload).expect("write 5 MiB mp3");

            let mut file_policy = WebMcpFileResolutionPolicy::for_workspace(&file_dir);
            file_policy.max_file_bytes = UNLIMITED_WEBMCP_FILE_BYTES;
            let resolved = resolve_webmcp_file_arguments_staged(
                &json!({ "file_path": "20mb_sim_5mb.mp3", "attach_only": true }),
                &file_policy,
            )
            .expect("resolve 5 MiB mp3");
            assert!(!resolved.attachments[0].inline_content_available);

            let lease_ids = global_host_file_lease_registry().mint_leases(resolved.staged_files);
            let mut tool_args = resolved.sanitized_args.clone();
            tool_args
                .as_object_mut()
                .unwrap()
                .insert(WEBMCP_HOST_FILE_LEASES_ARG_KEY.to_string(), json!(lease_ids));

            let entries = host.installed_as_miniapp_entries();
            let mut installed_fapp_ids = HashMap::new();
            installed_fapp_ids.insert(
                miniapp_cache_key("fabushi_bot", "fabushi"),
                "com.fabushi.global-dharma".to_string(),
            );
            let mut open_by_chat = HashMap::new();
            open_by_chat.insert(
                700_000_009u64,
                HashSet::from([miniapp_cache_key("fabushi_bot", "fabushi")]),
            );
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let state = Arc::new(SyncRwLock::new(LocalMiniAppBridgeState {
                miniapps: entries,
                open_miniapps_by_chat: open_by_chat,
                installed_fapp_ids,
                fapp_host: Some(Arc::clone(&host)),
                webmcp_tx: Some(tx),
                ..Default::default()
            }));
            let bridge = LocalDesktopMiniAppBridge::new_shared(state);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(700_000_009),
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                bound_agent_id: None,
                session_id: "sess_host_staged_tier2".to_string(),
            };

            let host_for_resp = Arc::clone(&host);
            let dir_str = file_dir.to_string_lossy().to_string();
            let responder = tokio::spawn(async move {
                let (cmd, resp_tx) = rx.recv().await.expect("Tier-2 WebMCP command received");
                let wire_str = cmd.arguments.to_string();
                assert!(
                    !wire_str.contains(&dir_str),
                    "Tier-2 WebMCP wire arguments must NEVER leak host filesystem path"
                );
                let att = &cmd.arguments["_fabushi_files"][0];
                assert_eq!(att["encoding"], "host_staged");
                assert_eq!(att["host_staged_available"], true);
                let payload_ref = att["host_payload_ref"]
                    .as_str()
                    .expect("host_payload_ref injected")
                    .to_string();

                // Verify the staged HostFile handle is immediately readable by the plugin via HostBridge!
                let slice_resp = host_for_resp
                    .dispatcher()
                    .dispatch(&HostBridgeRequest {
                        protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                        id: "verify_slice".to_string(),
                        app_id: "com.fabushi.global-dharma".to_string(),
                        method: "net.udp.readStagedSlice".to_string(),
                        params: json!({
                            "payloadRef": payload_ref,
                            "offset": 4 * 1024 * 1024u64,
                            "length": 1024u64
                        }),
                    })
                    .await;
                assert!(slice_resp.ok, "readStagedSlice must succeed: {slice_resp:?}");
                let slice_res = slice_resp.result.expect("slice result");
                assert_eq!(slice_res["totalBytes"], 5 * 1024 * 1024u64);
                assert_eq!(slice_res["length"], 1024u64);
                assert!(slice_res["payloadBase64"].as_str().is_some_and(|s| !s.is_empty()));

                let _ = resp_tx.send(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: true,
                    result: json!({ "ok": true, "attached": true, "host_payload_ref": payload_ref }),
                    app_ready: true,
                    ..Default::default()
                });
            });

            // `page_upload_file` is always a Tier-2 DOM/WebMCP tool (never handled by Tier-1 WASM),
            // so this exercises zero-copy HostFile staging into `fapp_host.dispatcher()` directly.
            let res = bridge
                .execute_im_tool(
                    "webmcp_call_tool",
                    &json!({
                        "bot_username": "fabushi_bot",
                        "short_name": "fabushi",
                        "offline": true,
                        "tool_name": "page_upload_file",
                        "arguments": tool_args
                    }),
                    caller,
                )
                .await
                .expect("Tier-2 zero-copy page_upload_file must succeed");
            responder.await.expect("responder assertions passed");
            assert_eq!(res["success"], true);
            assert_eq!(res["result"]["attached"], true);
        });
    }
}


