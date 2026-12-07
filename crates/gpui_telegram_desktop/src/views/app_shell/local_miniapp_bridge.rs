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

use crate::views::app_shell::shell_state::{LocalMiniAppBridgeState, miniapp_cache_key};

/// Timeout for in-process Local Fabushi Bot WebMCP RPCs (`discover`, `call_tool`, `read_resource`).
pub const LOCAL_WEBMCP_RPC_TIMEOUT: Duration = Duration::from_secs(18);
/// Timeout waiting for user takeover completion on `miniapp_request_takeover`.
pub const LOCAL_TAKEOVER_WAIT_TIMEOUT: Duration = Duration::from_secs(180);

/// Snapshot of the currently mounted `BotAttachWebView` overlay for turn-time Mini App context.
#[derive(Debug, Clone, Copy)]
pub struct ActiveOverlayMiniAppSnapshot<'a> {
    pub bot_username: &'a str,
    pub short_name: &'a str,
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
    dst.is_main_app |= src.is_main_app;
}

fn is_first_party_bot(bot_user_id: i64, bot_username: &str) -> bool {
    bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID
        || bot_username
            .trim()
            .trim_start_matches('@')
            .eq_ignore_ascii_case("fabushi_bot")
}

/// Resolves all bound Mini Apps for a local Fabushi bot from cached catalog/installed/recent
/// entries plus live overlay state into Layer-1 [`BoundMiniAppContext`] records.
pub fn build_bound_miniapp_contexts_for_bot(
    bot_user_id: i64,
    bot_username: Option<&str>,
    catalog_miniapps: &[MiniAppEntry],
    installed_miniapps: &[MiniAppEntry],
    recent_mini_apps: &[MiniAppEntry],
    live_state_summaries: &HashMap<String, Value>,
    active_overlay: Option<ActiveOverlayMiniAppSnapshot<'_>>,
) -> Vec<BoundMiniAppContext> {
    let clean_target_un = bot_username
        .map(|u| u.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty());

    let matches_bot = |entry: &MiniAppEntry| -> bool {
        let entry_un = entry.bot_username.trim().trim_start_matches('@');
        (bot_user_id > 0 && entry.bot_user_id == bot_user_id)
            || clean_target_un.is_some_and(|u| !entry_un.is_empty() && entry_un.eq_ignore_ascii_case(u))
    };

    let mut merged: Vec<MiniAppEntry> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for entry in installed_miniapps
        .iter()
        .chain(catalog_miniapps.iter())
        .chain(recent_mini_apps.iter())
        .filter(|e| matches_bot(e))
    {
        let key = miniapp_cache_key(&entry.bot_username, &entry.short_name);
        if let Some(&idx) = by_key.get(&key) {
            merge_miniapp_entry(&mut merged[idx], entry);
        } else {
            by_key.insert(key, merged.len());
            merged.push(entry.clone());
        }
    }

    // Main app first, then deterministic alphabetical order by short_name.
    merged.sort_by(|a, b| {
        b.is_main_app
            .cmp(&a.is_main_app)
            .then_with(|| a.short_name.to_ascii_lowercase().cmp(&b.short_name.to_ascii_lowercase()))
    });

    let active_key = active_overlay.and_then(|ov| {
        let b = ov.bot_username.trim().trim_start_matches('@');
        let s = ov.short_name.trim();
        (!b.is_empty() && !s.is_empty()).then(|| miniapp_cache_key(b, s))
    });

    let mut out = Vec::with_capacity(merged.len());
    for entry in merged {
        let clean_bot = entry.bot_username.trim().trim_start_matches('@').to_string();
        let key = miniapp_cache_key(&clean_bot, &entry.short_name);
        let is_open = active_key.as_deref() == Some(key.as_str());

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
        if is_open {
            if let Some(ov) = active_overlay {
                for d in ov.discovered_tools {
                    push_tool(d);
                }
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
        if is_open {
            if let Some(ov) = active_overlay {
                for r in ov.discovered_resources {
                    push_res(r);
                }
            }
        }
        let runtime_resources: Vec<HarnessResourceSpec> = runtime_res_order
            .into_iter()
            .filter_map(|k| runtime_res_map.remove(&k))
            .collect();

        let live_state_summary = if is_open {
            active_overlay
                .and_then(|ov| ov.live_state_summary.cloned())
                .or_else(|| live_state_summaries.get(&key).cloned())
        } else {
            live_state_summaries.get(&key).cloned()
        };

        out.push(BoundMiniAppContext {
            bot_username: clean_bot.clone(),
            short_name: entry.short_name.clone(),
            title: if entry.title.trim().is_empty() {
                entry.short_name.clone()
            } else {
                entry.title.clone()
            },
            description: entry.description.clone(),
            web_url: entry.web_url.clone(),
            is_verified_first_party: is_first_party_bot(entry.bot_user_id, &clean_bot),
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
        false
    }

    fn resolve_target_miniapp(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<MiniAppEntry, String> {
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

        if let (Some(bot), Some(short)) = (req_bot, req_short) {
            let key = miniapp_cache_key(bot, short);
            if let Some(found) = apps.iter().find(|a| {
                a.bot_username
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(bot)
                    && a.short_name.eq_ignore_ascii_case(short)
            }) {
                if Self::is_miniapp_visible_to_caller(found, &key, &guard, caller) {
                    return Ok(found.clone());
                }
                return Err(
                    "该小程序未拖入当前对话，当前助手无权访问。请先将右侧栏中的小程序标签页拖入当前对话窗口后再操作。"
                        .to_string(),
                );
            }
            let explicitly_floated = caller_chat_id.is_some_and(|cid| {
                guard
                    .floating_miniapps_by_chat
                    .get(&cid)
                    .is_some_and(|set| set.contains(&key))
            });
            if explicitly_floated || (caller_chat_id.is_none() && caller_bot_id.is_none()) {
                return Ok(MiniAppEntry {
                    bot_user_id: caller.bot_id.unwrap_or(0),
                    bot_username: bot.to_string(),
                    short_name: short.to_string(),
                    title: short.to_string(),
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
        }

        if let Some(bot) = req_bot {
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
            "未找到当前对话可见的绑定小程序；如需操作其他小程序，请先将其标签页拖入当前对话窗口。"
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
                "小程序「{app_title}」桌面窗口未在 18 秒超时时间内响应，请确认页面加载正常后重试"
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
            match tool_name {
                "webmcp_list_miniapps" => {
                    let guard = self.state.read();
                    let has_live_client = guard.webmcp_tx.is_some();
                    let caller_chat_id = caller.chat_id.filter(|&id| id > 0).map(|id| id as u64);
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
                        let is_companion = caller
                            .bot_id
                            .filter(|&id| id > 0)
                            .is_some_and(|bid| app.bot_user_id == bid);
                        let attached_in_chat = caller_chat_id.is_some_and(|cid| {
                            guard
                                .floating_miniapps_by_chat
                                .get(&cid)
                                .is_some_and(|set| set.contains(&key))
                        });
                        let is_open_for_chat = match caller_chat_id {
                            Some(cid) => {
                                attached_in_chat
                                    || (is_companion
                                        && guard
                                            .open_miniapps_by_chat
                                            .get(&cid)
                                            .is_some_and(|set| set.contains(&key)))
                            }
                            None => guard.active_overlay_key.as_deref() == Some(key.as_str()),
                        };
                        items.push(json!({
                            "bot_username": app.bot_username,
                            "short_name": app.short_name,
                            "title": app.title,
                            "description": app.description,
                            "web_url": app.web_url,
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
                "webmcp_discover" => {
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_{}", Uuid::new_v4().simple()),
                        bot_username: app.bot_username.clone(),
                        short_name: app.short_name.clone(),
                        chat_id: caller.chat_id.unwrap_or(0),
                        bot_user_id: app.bot_user_id,
                        app_title: app.title.clone(),
                        operation: "discover".to_string(),
                        tool_name: None,
                        arguments: json!({}),
                        status_message: Some(format!("正在发现 {} 的 WebMCP 工具...", app.title)),
                        resource_uri: None,
                    };
                    let resp = self.dispatch_webmcp(cmd).await?;
                    if !resp.ok {
                        return Err(resp
                            .error
                            .unwrap_or_else(|| "WebMCP discover failed".to_string()));
                    }
                    let page_error = extract_webmcp_page_error(resp.state_summary.as_ref());
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
                        "webview_connected": true,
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
                    let tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let status_msg = args
                        .get("status_message")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let app = self.resolve_target_miniapp(args, &caller)?;
                    let cmd = MiniAppWebMcpCommand {
                        request_id: format!("local_wmcp_{}", Uuid::new_v4().simple()),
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
                    let mut payload = json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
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
                    Ok(json!({
                        "success": true,
                        "mode": "live_webmcp",
                        "execution_surface": "web_mcp",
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
                    Ok(json!({
                        "success": true,
                        "resumed": true,
                        "execution_surface": "web_mcp",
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
            "webmcp_list_miniapps"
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
            Some(overlay_snap),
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
}
