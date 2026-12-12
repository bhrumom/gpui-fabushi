//! Desktop Local IPC Host (`LocalIpcServer` + `PtyMuxServer` + `RemoteControlHub`)
//! bridging `fabushi` CLI requests to local native engines and authenticated `TelegramClient` APIs.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use bot_browser::browser_run::{BrowserRunEngine, NoopBrowserRunGuard};
use bot_browser::code_runner::{BrowserCodeRequest, BrowserCodeRunner};
use bot_browser::engine::CefEngineHost;
use bot_browser::extension_hub::ExtensionHub;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use fabushi_harness::browser_service::{
    BrowserRpcContext, BrowserRpcError, BrowserSpaceAction, FabushiBrowserRpcHandler,
    LiveBrowserRpcConfig, LiveBrowserRpcService, is_browser_rpc_method,
    parse_emergency_stop_params, parse_js_params, parse_run_params, parse_snapshot_params,
    parse_spaces_params, sanitize_browser_rpc_params,
};
use fabushi_remote_engine::ipc::{BoxFuture, LocalIpcHandler};
use fabushi_remote_engine::terminal::handle_terminal_ipc_method;
use gpui_telegram_agent::hermes::browser_session::BrowserSessionRegistry;
use gpui_telegram_client::TelegramClient;
use gpui_telegram_client::net::{LocalRemoteEngine, shared_remote_engine};
use gpui_telegram_proto::computer_contracts::{
    RemoteComputerCommandRequest, RemoteComputerOp, UpsertCloudComputerRequest,
};
use gpui_telegram_proto::remote_control_contracts::{
    AssistStartRequest, LocalIpcRequest, LocalIpcResponse, PowerActionKind, RemoteControlMode,
    RemoteControllerKind, RemoteSessionDto,
};
use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;

use crate::app::cli_installer::detect_cli_install_status;

/// Desktop adapter bridging Layer 1 [`LiveBrowserRpcService`] with the running Desktop
/// [`BrowserSessionRegistry`] and [`CefEngineHost`] so CLI / Local IPC calls drive live
/// built-in CEF tabs, TaskSpaces UI, `PageLedgerStore`, and emergency stop seamlessly.
pub struct DesktopBrowserRpcAdapter {
    live: Arc<LiveBrowserRpcService>,
    registry: Arc<BrowserSessionRegistry>,
    cef_host: Option<Arc<CefEngineHost>>,
}

impl DesktopBrowserRpcAdapter {
    pub fn new(
        data_dir: std::path::PathBuf,
        default_member_id: impl Into<String>,
        registry: Arc<BrowserSessionRegistry>,
        cef_host: Option<Arc<CefEngineHost>>,
        orchestrator: Option<Arc<BotBrowserOrchestrator>>,
        extension_hub: Option<Arc<ExtensionHub>>,
    ) -> Self {
        let mut live = LiveBrowserRpcService::new(
            LiveBrowserRpcConfig::new(data_dir).with_default_member_id(default_member_id),
        );
        if let Some(hub) = extension_hub {
            live = live.with_extension_hub(hub);
        }
        if let Some(orch) = orchestrator {
            live = live.with_orchestrator(orch);
        }
        Self {
            live: Arc::new(live),
            registry,
            cef_host,
        }
    }

    pub fn from_parts(
        live: Arc<LiveBrowserRpcService>,
        registry: Arc<BrowserSessionRegistry>,
        cef_host: Option<Arc<CefEngineHost>>,
    ) -> Self {
        Self {
            live,
            registry,
            cef_host,
        }
    }

    fn set_cef_agent_driven_for_sessions(&self, session_ids: &[String], agent_driven: bool) {
        for sid in session_ids {
            if let Some(sess) = self.registry.get_session(sid) {
                if let Some((host, cef_tid)) = sess.backend().cef_surface_target() {
                    host.set_agent_driven(cef_tid, agent_driven);
                }
            }
        }
    }

    fn resolve_live_registry_backend(
        &self,
        tab_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Option<(String, Arc<dyn bot_browser::BrowserSessionBackend>)> {
        let candidate = session_id
            .or(tab_id)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.registry.active_session_id())
            .or_else(|| self.registry.list_session_ids().into_iter().next())?;
        let sess = self.registry.get_session(&candidate)?;
        Some((candidate, sess.backend()))
    }

    fn sync_desktop_space_transition(
        &self,
        action: BrowserSpaceAction,
        space_val: &serde_json::Value,
    ) {
        let Some(sid) = space_val.get("space_id").and_then(|v| v.as_str()) else {
            return;
        };
        let name = space_val
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(sid);
        match action {
            BrowserSpaceAction::Create => {
                if self.registry.get_task_space(sid).is_none() {
                    let _ = self
                        .registry
                        .create_task_space(Some(sid), name, None, None);
                }
            }
            BrowserSpaceAction::HandOff | BrowserSpaceAction::TakeOver => {
                let _ = self
                    .registry
                    .hand_off_task_space(sid, Some("user_control"));
                let tabs = self.registry.tab_ids_for_task_space(sid);
                self.set_cef_agent_driven_for_sessions(&tabs, false);
            }
            BrowserSpaceAction::Claim => {
                let _ = self.registry.take_over_task_space(sid);
                let tabs = self.registry.tab_ids_for_task_space(sid);
                self.set_cef_agent_driven_for_sessions(&tabs, true);
            }
            BrowserSpaceAction::Finish => {
                let keep = if space_val
                    .get("kept_tabs")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    "all"
                } else {
                    "none"
                };
                if let Ok(summary) = self
                    .registry
                    .plan_and_persist_task_space_finish(sid, keep, &[])
                {
                    self.set_cef_agent_driven_for_sessions(&summary.plan.retain_targets, false);
                    self.set_cef_agent_driven_for_sessions(
                        &summary.plan.preserved_user_targets,
                        false,
                    );
                }
            }
            BrowserSpaceAction::List => {}
        }
    }
}

#[async_trait]
impl FabushiBrowserRpcHandler for DesktopBrowserRpcAdapter {
    async fn handle_browser_rpc(
        &self,
        ctx: &BrowserRpcContext,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, BrowserRpcError> {
        let clean = sanitize_browser_rpc_params(method, &params)?;

        if method == "browser.emergency_stop" {
            let parsed = parse_emergency_stop_params(&clean)?;
            let mut stopped_desktop_sessions = 0usize;
            let all_sids = self.registry.list_session_ids();
            for sid in &all_sids {
                if let Some(sess) = self.registry.get_session(sid) {
                    sess.user_cancel_ai();
                    stopped_desktop_sessions += 1;
                }
            }
            self.set_cef_agent_driven_for_sessions(&all_sids, false);
            for space in self.registry.list_task_spaces(None) {
                let _ = self
                    .registry
                    .hand_off_task_space(&space.space_id, Some(&parsed.reason));
            }
            let mut out = self.live.handle_browser_rpc(ctx, method, clean).await?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "stopped_desktop_sessions".to_string(),
                    serde_json::json!(stopped_desktop_sessions),
                );
            }
            return Ok(out);
        }

        if method == "browser.status" {
            let mut out = self.live.handle_browser_rpc(ctx, method, clean).await?;
            let desktop_sessions = self.registry.list_session_ids();
            let desktop_spaces = self.registry.list_task_spaces(None);
            let cef_installed = self.cef_host.as_ref().is_some_and(|h| h.is_installed());
            let cef_connected = self.cef_host.as_ref().is_some_and(|h| h.is_connected());
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "desktop_session_count".to_string(),
                    serde_json::json!(desktop_sessions.len()),
                );
                obj.insert(
                    "desktop_space_count".to_string(),
                    serde_json::json!(desktop_spaces.len()),
                );
                obj.insert(
                    "cef_installed".to_string(),
                    serde_json::json!(cef_installed),
                );
                obj.insert(
                    "cef_connected".to_string(),
                    serde_json::json!(cef_connected),
                );
                if cef_installed || cef_connected || !desktop_sessions.is_empty() {
                    obj.insert("cef_available".to_string(), serde_json::json!(true));
                    obj.insert("connected".to_string(), serde_json::json!(true));
                    if obj.get("backend").and_then(|v| v.as_str()) == Some("unavailable") {
                        obj.insert("backend".to_string(), serde_json::json!("desktop_cef"));
                    }
                }
            }
            return Ok(out);
        }

        if method == "browser.spaces" {
            let parsed = parse_spaces_params(&clean)?;
            let out = self.live.handle_browser_rpc(ctx, method, clean).await?;
            if let Some(space_val) = out.get("space") {
                self.sync_desktop_space_transition(parsed.action, space_val);
            }
            return Ok(out);
        }

        match self.live.handle_browser_rpc(ctx, method, clean.clone()).await {
            Ok(val) => Ok(val),
            Err(BrowserRpcError::Unavailable { .. })
                if matches!(
                    method,
                    "browser.snapshot" | "browser.run" | "browser.js" | "browser.code"
                ) =>
            {
                // Fallback onto an already-open live Desktop BrowserSessionRegistry tab when
                // the user has a built-in tab open without a standalone orchestrator session.
                match method {
                    "browser.snapshot" => {
                        let parsed = parse_snapshot_params(&clean)?;
                        let Some((sid, backend)) = self.resolve_live_registry_backend(
                            parsed.tab_id.as_deref(),
                            parsed.session_id.as_deref(),
                        ) else {
                            return Err(BrowserRpcError::unavailable(
                                "No live Desktop browser tab is open.",
                                "Open a tab in Fabushi Desktop's built-in browser or connect the Chrome extension.",
                            ));
                        };
                        let snap = backend
                            .snapshot_dom_with_options(&parsed.options)
                            .await
                            .map_err(|e| BrowserRpcError::Internal(e.to_string()))?;
                        Ok(serde_json::json!({
                            "ok": true,
                            "source": "desktop_cef",
                            "session_id": sid,
                            "scope": parsed.scope_name,
                            "snapshot": snap,
                        }))
                    }
                    "browser.run" => {
                        let parsed = parse_run_params(&clean)?;
                        let Some((sid, backend)) = self.resolve_live_registry_backend(
                            parsed.tab_id.as_deref(),
                            parsed.session_id.as_deref(),
                        ) else {
                            return Err(BrowserRpcError::unavailable(
                                "No live Desktop browser tab is open.",
                                "Open a tab in Fabushi Desktop's built-in browser or connect the Chrome extension.",
                            ));
                        };
                        let result = BrowserRunEngine::execute(
                            backend.as_ref(),
                            &parsed.request,
                            &NoopBrowserRunGuard,
                        )
                        .await
                        .map_err(|e| BrowserRpcError::Internal(e.to_string()))?;
                        Ok(serde_json::json!({
                            "ok": result.ok,
                            "source": "desktop_cef",
                            "session_id": sid,
                            "round_status_line": result.round_status_line,
                            "result": result,
                        }))
                    }
                    "browser.js" | "browser.code" => {
                        let parsed = parse_js_params(&clean, 256 * 1024)?;
                        let Some((sid, backend)) = self.resolve_live_registry_backend(
                            parsed.tab_id.as_deref(),
                            parsed.session_id.as_deref(),
                        ) else {
                            return Err(BrowserRpcError::unavailable(
                                "No live Desktop browser tab is open.",
                                "Open a tab in Fabushi Desktop's built-in browser or connect the Chrome extension.",
                            ));
                        };
                        let req = BrowserCodeRequest {
                            code: parsed.code,
                            timeout_ms: parsed.timeout_ms,
                            space_id: parsed.space_id,
                            space_name: None,
                            tab_label: None,
                            session_id: Some(sid.clone()),
                            record_trace: parsed.distill,
                            max_rpc_calls: None,
                        };
                        let runner = BrowserCodeRunner::new();
                        let result = runner
                            .execute(backend.as_ref(), &req, &NoopBrowserRunGuard)
                            .await
                            .map_err(|e| match e {
                                bot_browser::BotBrowserError::Unavailable(m) => {
                                    BrowserRpcError::unavailable(
                                        m,
                                        "Ensure Node.js (>=18) is installed on PATH.",
                                    )
                                }
                                other => BrowserRpcError::Internal(other.to_string()),
                            })?;
                        Ok(serde_json::json!({
                            "ok": result.ok,
                            "source": "desktop_cef",
                            "session_id": sid,
                            "round_status_line": result.round_status_line,
                            "result": result,
                        }))
                    }
                    _ => unreachable!(),
                }
            }
            Err(err) => Err(err),
        }
    }
}

/// Trigger payload emitted by local IPC method `"ui.point_and_chat"` (used by `fabushi point-and-chat`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PointAndChatIpcTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

const MAX_PENDING_POINT_AND_CHAT_TRIGGERS: usize = 16;

fn pending_point_and_chat_triggers()
-> &'static parking_lot::Mutex<std::collections::VecDeque<PointAndChatIpcTrigger>> {
    static QUEUE: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::VecDeque<PointAndChatIpcTrigger>>,
    > = std::sync::OnceLock::new();
    QUEUE.get_or_init(|| parking_lot::Mutex::new(std::collections::VecDeque::new()))
}

/// Handles local JSON-RPC 2.0 requests from `fabushi` CLI and local automation clients.
pub struct DesktopLocalIpcHandler {
    client: parking_lot::RwLock<Arc<TelegramClient>>,
    pub engine: &'static LocalRemoteEngine,
    pub local_node_id: parking_lot::RwLock<Option<String>>,
    browser_rpc: parking_lot::RwLock<Option<Arc<dyn FabushiBrowserRpcHandler>>>,
    point_and_chat_notify: parking_lot::RwLock<Option<Arc<tokio::sync::Notify>>>,
}

impl DesktopLocalIpcHandler {
    pub fn new(client: Arc<TelegramClient>) -> Self {
        Self::with_engine(client, shared_remote_engine())
    }

    pub fn with_engine(client: Arc<TelegramClient>, engine: &'static LocalRemoteEngine) -> Self {
        Self {
            client: parking_lot::RwLock::new(client),
            engine,
            local_node_id: parking_lot::RwLock::new(None),
            browser_rpc: parking_lot::RwLock::new(None),
            point_and_chat_notify: parking_lot::RwLock::new(None),
        }
    }

    /// Process-wide notifier woken whenever local IPC `"ui.point_and_chat"` is received.
    pub fn point_and_chat_notify() -> Arc<tokio::sync::Notify> {
        static NOTIFY: std::sync::OnceLock<Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();
        Arc::clone(NOTIFY.get_or_init(|| Arc::new(tokio::sync::Notify::new())))
    }

    /// Pops the oldest pending `"ui.point_and_chat"` trigger payload queued from local IPC.
    pub fn pop_pending_point_and_chat_trigger() -> Option<PointAndChatIpcTrigger> {
        pending_point_and_chat_triggers().lock().pop_front()
    }

    fn enqueue_point_and_chat_trigger(trigger: PointAndChatIpcTrigger) {
        let mut q = pending_point_and_chat_triggers().lock();
        if q.len() >= MAX_PENDING_POINT_AND_CHAT_TRIGGERS {
            q.pop_front();
        }
        q.push_back(trigger);
    }

    /// Attaches an optional custom notifier (e.g. `GlobalHotkeyManager::trigger_notify()`)
    /// woken alongside [`DesktopLocalIpcHandler::point_and_chat_notify`] on `"ui.point_and_chat"`.
    pub fn set_point_and_chat_notify(&self, notify: Option<Arc<tokio::sync::Notify>>) {
        *self.point_and_chat_notify.write() = notify;
    }

    pub fn point_and_chat_notify_hook(&self) -> Option<Arc<tokio::sync::Notify>> {
        self.point_and_chat_notify.read().clone()
    }

    pub fn set_browser_rpc(&self, handler: Option<Arc<dyn FabushiBrowserRpcHandler>>) {
        *self.browser_rpc.write() = handler;
    }

    pub fn browser_rpc(&self) -> Option<Arc<dyn FabushiBrowserRpcHandler>> {
        self.browser_rpc.read().clone()
    }

    pub fn client(&self) -> Arc<TelegramClient> {
        self.client.read().clone()
    }

    pub fn set_client(&self, client: Arc<TelegramClient>) {
        let mut guard = self.client.write();
        let changed = !Arc::ptr_eq(&*guard, &client);
        *guard = client;
        drop(guard);
        if changed {
            *self.local_node_id.write() = None;
        }
    }

    pub fn set_local_node_id(&self, node_id: Option<String>) {
        *self.local_node_id.write() = node_id;
    }

    fn require_token(&self, client: &TelegramClient, id: &str) -> Result<String, LocalIpcResponse> {
        client
            .token()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                LocalIpcResponse::err(id, "unauthenticated", "desktop session not authenticated")
            })
    }

    fn target_node_id(&self, params: &serde_json::Value) -> Option<String> {
        params
            .get("node_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn is_remote_target(&self, node_id: &str) -> bool {
        let trimmed = node_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let local = self.local_node_id.read();
        if local.as_deref() == Some(trimmed) {
            return false;
        }
        let local_dev = self.client().device_id();
        !super::desktop_computer_provider::is_local_device_target(trimmed, &local_dev, None)
    }

    fn ipc_ok_serialized<T: serde::Serialize>(id: impl Into<String>, value: &T) -> LocalIpcResponse {
        let req_id = id.into();
        match serde_json::to_value(value) {
            Ok(json_val) => LocalIpcResponse::ok(req_id, json_val),
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][ipc_host] P0: failed to serialize LocalIpcResponse payload request_id={req_id} error={err}"
                );
                LocalIpcResponse::err(
                    req_id,
                    "serialization_failed",
                    format!("failed to serialize IPC response payload: {err}"),
                )
            }
        }
    }

    async fn exec_computer_op(
        &self,
        id: &str,
        params: &serde_json::Value,
        operation: RemoteComputerOp,
    ) -> LocalIpcResponse {
        let client = self.client();
        let requested_node = self.target_node_id(params);
        if let Some(nid) = requested_node.as_deref() {
            if self.is_remote_target(nid) {
                let (epoch, token) = match client.snapshot_pinned_session() {
                    Ok(p) => p,
                    Err(e) => return LocalIpcResponse::err(id, "unauthenticated", e.to_string()),
                };
                let req = RemoteComputerCommandRequest {
                    node_id: nid.to_string(),
                    caller_device_id: Some(client.device_id()),
                    caller_bot_id: None,
                    caller_label: "fabushi-cli-ipc".to_string(),
                    operation,
                };
                return match client
                    .execute_remote_computer_op_with_token(&token, epoch, &req)
                    .await
                {
                    Ok(res) => Self::ipc_ok_serialized(id, &res),
                    Err(e) => LocalIpcResponse::err(id, "remote_exec_failed", e.to_string()),
                };
            }
        }

        let local_nid = self
            .local_node_id
            .read()
            .clone()
            .unwrap_or_else(|| format!("local:{}", client.device_id()));
        let cmd_id = format!("ipc-{}", uuid::Uuid::new_v4());
        let sess_id = format!("cli-{}-{}", client.device_id(), cmd_id);
        struct EphemeralSessionGuard<'a> {
            hub: &'a fabushi_remote_engine::control_lease::RemoteControlHub,
            session_id: String,
        }
        impl Drop for EphemeralSessionGuard<'_> {
            fn drop(&mut self) {
                self.hub.finish_ephemeral_session(&self.session_id);
            }
        }
        let registered = self.engine.hub.register_session(RemoteSessionDto {
            session_id: sess_id.clone(),
            controller_kind: RemoteControllerKind::Cli,
            controller_name: "fabushi CLI".to_string(),
            controller_platform: std::env::consts::OS.to_string(),
            controller_id: format!("local-cli:{}", client.device_id()),
            target_node_id: local_nid.clone(),
            target_device_id: client.device_id(),
            mode: match &operation {
                RemoteComputerOp::TerminalOp { .. } | RemoteComputerOp::ShellExec { .. } => {
                    RemoteControlMode::Terminal
                }
                RemoteComputerOp::FileChunkOp { .. }
                | RemoteComputerOp::ListDir { .. }
                | RemoteComputerOp::ReadFile { .. }
                | RemoteComputerOp::WriteFile { .. } => RemoteControlMode::FileTransfer,
                _ => RemoteControlMode::Desktop,
            },
            started_at_ms: 0,
            last_activity_ms: 0,
            active_tool: Some("ipc".to_string()),
            relay_mode: TailnetRelayMode::DirectUdp,
            rtt_ms: Some(1),
            fps: None,
            bitrate_kbps: None,
            packet_loss_pct: None,
            codec: None,
            consent_status: None,
            permissions: None,
        });
        let _ephemeral_guard = EphemeralSessionGuard {
            hub: &self.engine.hub,
            session_id: registered.session_id,
        };
        let result = gpui_telegram_client::net::execute_desktop_local_cli_op(
            &local_nid,
            &cmd_id,
            &operation,
        )
        .await;
        Self::ipc_ok_serialized(id, &result)
    }

    async fn dispatch(&self, req: LocalIpcRequest) -> LocalIpcResponse {
        let client = self.client();
        let id = req.id.clone();
        let method = req.method.as_str();
        let p = &req.params;

        // Core health & echo
        match method {
            "status" => {
                let auth = client.current_auth_session();
                let cli_status = detect_cli_install_status();
                let sessions = self.engine.hub.list_sessions();
                let remote_sessions = self.engine.hub.active_remote_sessions();
                let pty_sessions = self.engine.pty_mux.list_sessions();
                return LocalIpcResponse::ok(
                    id,
                    serde_json::json!({
                        "running": true,
                        "pid": std::process::id(),
                        "authenticated": client.token().is_some(),
                        "user_id": auth.as_ref().map(|a| a.user_id),
                        "username": auth.as_ref().map(|a| a.username.clone()),
                        "device_id": client.device_id(),
                        "local_node_id": *self.local_node_id.read(),
                        "active_sessions": sessions.len(),
                        "active_remote_sessions": remote_sessions.len(),
                        "sessions": sessions,
                        "pty_sessions": pty_sessions.len(),
                        "override_epoch": self.engine.hub.override_epoch(),
                        "local_ai_control_enabled": self.engine.is_local_ai_control_enabled(),
                        "remote_control_enabled": self.engine.is_remote_control_enabled(),
                        "remote_kill_switch_engaged": self.engine.is_kill_switch_engaged(),
                        "cli_installed": cli_status.installed,
                        "cli_on_path": cli_status.on_path,
                    }),
                );
            }
            "echo" => {
                return LocalIpcResponse::ok(id, p.clone());
            }
            _ => {}
        }

        // Local PTY mux (`lterm.*`) and remote-aware terminal mux (`term.*`)
        if method.starts_with("lterm.") || method.starts_with("term.") {
            let normalized_method = match method {
                "lterm.list" => "lterm.ls",
                "term.list" => "term.ls",
                "lterm.send" => "lterm.write",
                "term.send" => "term.write",
                "term.open" => "term.new",
                "term.exit" => "term.kill",
                other => other,
            };
            if method.starts_with("term.") {
                if let Some(nid) = self.target_node_id(p) {
                    if self.is_remote_target(&nid) {
                        let sub_op = normalized_method
                            .strip_prefix("term.")
                            .unwrap_or("ls")
                            .to_string();
                        let op = RemoteComputerOp::TerminalOp {
                            op: sub_op,
                            session_name: p
                                .get("name")
                                .or_else(|| p.get("session_name"))
                                .or_else(|| p.get("old_name"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            shell: p.get("shell").and_then(|v| v.as_str()).map(str::to_string),
                            input: p.get("input").and_then(|v| v.as_str()).map(str::to_string),
                            command: p
                                .get("command")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            cols: p.get("cols").and_then(|v| v.as_u64()).map(|n| n as u16),
                            rows: p.get("rows").and_then(|v| v.as_u64()).map(|n| n as u16),
                            timeout_ms: p.get("timeout_ms").and_then(|v| v.as_u64()),
                            new_name: p
                                .get("new_name")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        };
                        return self.exec_computer_op(&id, p, op).await;
                    }
                }
            }

            let mut norm_req = req.clone();
            norm_req.method = normalized_method.to_string();
            if let Some(obj) = norm_req.params.as_object_mut() {
                let has_name = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_name {
                    if let Some(sess_name) = obj
                        .get("session_name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                    {
                        obj.insert("name".to_string(), serde_json::Value::String(sess_name));
                    }
                }
            }
            if let Some(resp) = handle_terminal_ipc_method(&self.engine.pty_mux, &norm_req).await {
                return resp;
            }
            return LocalIpcResponse::err(
                id,
                "method_not_found",
                format!("unknown method: {method}"),
            );
        }

        // User domain
        if method.starts_with("user.") {
            return match method {
                "user.info" | "user.me" | "user.profile" => {
                    if p.get("user_id").and_then(|v| v.as_u64()).is_some() {
                        return LocalIpcResponse::err(
                            id,
                            "method_not_found",
                            format!("method requires HTTP fallback for explicit user_id: {method}"),
                        );
                    }
                    let token = match self.require_token(&client, &id) {
                        Ok(t) => t,
                        Err(resp) => return resp,
                    };
                    match client.http_client.get_me(&token).await {
                        Ok(me) => Self::ipc_ok_serialized(id, &me),
                        Err(e) => LocalIpcResponse::err(id, "user_me_failed", e.to_string()),
                    }
                }
                "user.status" => {
                    let auth = client.current_auth_session();
                    LocalIpcResponse::ok(
                        id,
                        serde_json::json!({
                            "authenticated": client.token().is_some(),
                            "user_id": auth.as_ref().map(|a| a.user_id),
                            "username": auth.as_ref().map(|a| a.username.clone()),
                            "server_url": client.config.server_url,
                            "device_id": client.device_id(),
                        }),
                    )
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Device domain
        if method.starts_with("device.") {
            return match method {
                "device.list" => match client.list_computers_async().await {
                    Ok(list) => Self::ipc_ok_serialized(id, &list),
                    Err(e) => LocalIpcResponse::err(id, "device_list_failed", e.to_string()),
                },
                "device.current" => {
                    let (start_epoch, start_token) = match client.snapshot_pinned_session() {
                        Ok(pinned) => pinned,
                        Err(e) => {
                            return LocalIpcResponse::err(
                                id,
                                "device_current_failed",
                                e.to_string(),
                            );
                        }
                    };
                    match client
                        .register_current_host_computer_with_token(&start_token, start_epoch)
                        .await
                    {
                        Ok(node) => {
                            if !Arc::ptr_eq(&self.client(), &client)
                                || client
                                    .ensure_pinned_session(start_epoch, &start_token)
                                    .is_err()
                            {
                                return LocalIpcResponse::err(
                                    id,
                                    "session_changed",
                                    "session changed before host registration completed",
                                );
                            }
                            self.set_local_node_id(Some(node.node_id.clone()));
                            Self::ipc_ok_serialized(id, &node)
                        }
                        Err(e) => LocalIpcResponse::err(id, "device_current_failed", e.to_string()),
                    }
                }
                "device.test" => {
                    self.exec_computer_op(&id, p, RemoteComputerOp::TestConnection)
                        .await
                }
                "device.exec" => {
                    let cmd = p
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cwd = p.get("cwd").and_then(|v| v.as_str()).map(str::to_string);
                    let timeout_ms = p.get("timeout_ms").and_then(|v| v.as_u64());
                    self.exec_computer_op(
                        &id,
                        p,
                        RemoteComputerOp::ShellExec {
                            command: cmd,
                            cwd,
                            timeout_ms,
                        },
                    )
                    .await
                }
                "device.power" => {
                    let kind = p.get("action").and_then(|v| v.as_str()).unwrap_or("lock");
                    let action = match kind {
                        "sleep" => PowerActionKind::Sleep,
                        "reboot" => PowerActionKind::Reboot,
                        "shutdown" => PowerActionKind::Shutdown,
                        "wol" | "wake_on_lan" => PowerActionKind::WakeOnLan {
                            mac_address: p
                                .get("mac_address")
                                .and_then(|v| v.as_str())
                                .unwrap_or("FF:FF:FF:FF:FF:FF")
                                .to_string(),
                            broadcast_ip: p
                                .get("broadcast_ip")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        },
                        "lock" => PowerActionKind::Lock,
                        other => {
                            return LocalIpcResponse::err(
                                id,
                                "invalid_params",
                                format!(
                                    "unknown device.power action '{other}' (expected: lock, sleep, reboot, shutdown, wol)"
                                ),
                            );
                        }
                    };
                    self.exec_computer_op(&id, p, RemoteComputerOp::PowerAction { action })
                        .await
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Cloud PC domain
        if method.starts_with("cloudpc.") {
            return match method {
                "cloudpc.list" => match client.list_computers_async().await {
                    Ok(mut list) => {
                        list.computers.retain(|c| {
                            c.kind != gpui_telegram_proto::ComputerNodeKind::LocalDevice
                        });
                        Self::ipc_ok_serialized(id, &list)
                    }
                    Err(e) => LocalIpcResponse::err(id, "cloudpc_list_failed", e.to_string()),
                },
                "cloudpc.upsert" => {
                    match serde_json::from_value::<UpsertCloudComputerRequest>(p.clone()) {
                        Ok(req_dto) => match client.upsert_cloud_computer_async(&req_dto).await {
                            Ok(node) => Self::ipc_ok_serialized(id, &node),
                            Err(e) => {
                                LocalIpcResponse::err(id, "cloudpc_upsert_failed", e.to_string())
                            }
                        },
                        Err(e) => LocalIpcResponse::err(
                            id,
                            "invalid_params",
                            format!("invalid cloudpc.upsert params: {e}"),
                        ),
                    }
                }
                "cloudpc.delete" => {
                    let node_id = p.get("node_id").and_then(|v| v.as_str()).unwrap_or("");
                    match client.delete_computer_async(node_id).await {
                        Ok(()) => LocalIpcResponse::ok(
                            id,
                            serde_json::json!({ "deleted": true, "node_id": node_id }),
                        ),
                        Err(e) => LocalIpcResponse::err(id, "cloudpc_delete_failed", e.to_string()),
                    }
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Remote Assist & Sessions domain
        if method.starts_with("assist.") {
            return match method {
                "assist.info" | "assist.id" => match client.get_remote_assist_info_async().await {
                    Ok(info) => Self::ipc_ok_serialized(id, &info),
                    Err(e) => LocalIpcResponse::err(id, "assist_info_failed", e.to_string()),
                },
                "assist.reset_code" => match client.reset_remote_assist_code_async().await {
                    Ok(info) => Self::ipc_ok_serialized(id, &info),
                    Err(e) => LocalIpcResponse::err(id, "assist_reset_failed", e.to_string()),
                },
                "assist.set_code" => {
                    let code = p.get("code").and_then(|v| v.as_str()).unwrap_or("");
                    match client.set_remote_assist_code_async(code).await {
                        Ok(info) => Self::ipc_ok_serialized(id, &info),
                        Err(e) => {
                            LocalIpcResponse::err(id, "assist_set_code_failed", e.to_string())
                        }
                    }
                }
                "assist.allow" => {
                    let Some(allow) = p.get("allow_assist").and_then(|v| v.as_bool()) else {
                        return LocalIpcResponse::err(
                            id,
                            "invalid_params",
                            "assist.allow requires explicit boolean field 'allow_assist'",
                        );
                    };
                    let prev_allow = self.engine.is_remote_control_enabled();
                    if !allow {
                        self.engine.set_remote_control_enabled(false);
                    }
                    match client.set_remote_assist_allow_async(allow).await {
                        Ok(info) => {
                            self.engine.set_remote_control_enabled(info.allow_assist);
                            Self::ipc_ok_serialized(id, &info)
                        }
                        Err(e) => {
                            if !allow {
                                self.engine.set_remote_control_enabled(prev_allow);
                            }
                            LocalIpcResponse::err(id, "assist_allow_failed", e.to_string())
                        }
                    }
                }
                "assist.start" => match serde_json::from_value::<AssistStartRequest>(p.clone()) {
                    Ok(start_req) => match client.start_remote_assist_async(&start_req).await {
                        Ok(res) => Self::ipc_ok_serialized(id, &res),
                        Err(e) => LocalIpcResponse::err(id, "assist_start_failed", e.to_string()),
                    },
                    Err(e) => LocalIpcResponse::err(
                        id,
                        "invalid_params",
                        format!("invalid assist.start params: {e}"),
                    ),
                },
                "assist.sessions" => {
                    let mut combined = self.engine.hub.active_remote_sessions();
                    if let Ok(remote) = client.list_remote_sessions_async().await {
                        for s in remote.sessions {
                            if !combined.iter().any(|x| x.session_id == s.session_id) {
                                combined.push(s);
                            }
                        }
                    }
                    LocalIpcResponse::ok(id, serde_json::json!({ "sessions": combined }))
                }
                "assist.disconnect" => {
                    let sid = p.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                    let local_removed = self.engine.hub.disconnect_session(sid);
                    let remote_res = client.disconnect_remote_session_async(sid).await.is_ok();
                    LocalIpcResponse::ok(
                        id,
                        serde_json::json!({ "session_id": sid, "local_removed": local_removed, "remote_disconnected": remote_res }),
                    )
                }
                "assist.disconnect_all" => {
                    let local_count = self.engine.hub.disconnect_all();
                    let remote_val = client.disconnect_all_remote_sessions_async().await.ok();
                    LocalIpcResponse::ok(
                        id,
                        serde_json::json!({ "local_disconnected": local_count, "remote": remote_val }),
                    )
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Screen domain
        if method.starts_with("screen.") {
            return match method {
                "screen.capture" => {
                    self.exec_computer_op(&id, p, RemoteComputerOp::CaptureScreen)
                        .await
                }
                "screen.displays" => {
                    self.exec_computer_op(&id, p, RemoteComputerOp::DisplayList)
                        .await
                }
                "screen.switch" => {
                    let display_index =
                        p.get("display_index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    self.exec_computer_op(&id, p, RemoteComputerOp::DisplaySwitch { display_index })
                        .await
                }
                "screen.privacy" => {
                    let enabled = p.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                    let message = p
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    self.exec_computer_op(
                        &id,
                        p,
                        RemoteComputerOp::PrivacyScreenToggle { enabled, message },
                    )
                    .await
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Input domain
        if method.starts_with("input.") {
            return match method {
                "input.click" | "input.drag" | "input.scroll" | "input.mouse" => {
                    let default_action = match method {
                        "input.drag" => "drag",
                        "input.scroll" => "scroll",
                        _ => "click",
                    };
                    let op = RemoteComputerOp::MouseAction {
                        action: p
                            .get("action")
                            .and_then(|v| v.as_str())
                            .unwrap_or(default_action)
                            .to_string(),
                        x: p.get("x").and_then(|v| v.as_i64()).map(|n| n as i32),
                        y: p.get("y").and_then(|v| v.as_i64()).map(|n| n as i32),
                        dx: p.get("dx").and_then(|v| v.as_i64()).map(|n| n as i32),
                        dy: p.get("dy").and_then(|v| v.as_i64()).map(|n| n as i32),
                        button: p.get("button").and_then(|v| v.as_str()).map(str::to_string),
                        clicks: p.get("clicks").and_then(|v| v.as_u64()).map(|n| n as u8),
                        scroll_x: p.get("scroll_x").and_then(|v| v.as_i64()).map(|n| n as i32),
                        scroll_y: p.get("scroll_y").and_then(|v| v.as_i64()).map(|n| n as i32),
                        relative: p.get("relative").and_then(|v| v.as_bool()).unwrap_or(false),
                    };
                    self.exec_computer_op(&id, p, op).await
                }
                "input.move" => {
                    let op = RemoteComputerOp::MouseAction {
                        action: "move".to_string(),
                        x: p.get("x").and_then(|v| v.as_i64()).map(|n| n as i32),
                        y: p.get("y").and_then(|v| v.as_i64()).map(|n| n as i32),
                        dx: p.get("dx").and_then(|v| v.as_i64()).map(|n| n as i32),
                        dy: p.get("dy").and_then(|v| v.as_i64()).map(|n| n as i32),
                        button: None,
                        clicks: None,
                        scroll_x: None,
                        scroll_y: None,
                        relative: p.get("relative").and_then(|v| v.as_bool()).unwrap_or(false),
                    };
                    self.exec_computer_op(&id, p, op).await
                }
                "input.type" => {
                    let text = p
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    self.exec_computer_op(
                        &id,
                        p,
                        RemoteComputerOp::KeyboardAction {
                            action: "type".to_string(),
                            text: Some(text),
                            key: None,
                            modifiers: Vec::new(),
                        },
                    )
                    .await
                }
                "input.key" | "input.hotkey" => {
                    let modifiers = p
                        .get("modifiers")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let op = RemoteComputerOp::KeyboardAction {
                        action: if method == "input.hotkey" {
                            "hotkey".to_string()
                        } else {
                            p.get("action")
                                .and_then(|v| v.as_str())
                                .unwrap_or("press")
                                .to_string()
                        },
                        text: None,
                        key: p.get("key").and_then(|v| v.as_str()).map(str::to_string),
                        modifiers,
                    };
                    self.exec_computer_op(&id, p, op).await
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // File domain
        if method.starts_with("file.") {
            return match method {
                "file.ls" | "file.list" => {
                    let path = p
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("~")
                        .to_string();
                    self.exec_computer_op(&id, p, RemoteComputerOp::ListDir { path })
                        .await
                }
                "file.read" => {
                    let path = p
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let max_bytes = p
                        .get("max_bytes")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    self.exec_computer_op(&id, p, RemoteComputerOp::ReadFile { path, max_bytes })
                        .await
                }
                "file.write" => {
                    let path = p
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let content = p
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let create_dirs = p
                        .get("create_dirs")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    self.exec_computer_op(
                        &id,
                        p,
                        RemoteComputerOp::WriteFile {
                            path,
                            content,
                            create_dirs,
                        },
                    )
                    .await
                }
                "file.push" => {
                    let remote_path = p
                        .get("remote_path")
                        .or_else(|| p.get("path"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if remote_path.is_empty() {
                        return LocalIpcResponse::err(
                            id,
                            "invalid_params",
                            "missing remote_path or path",
                        );
                    }
                    let raw_b64_opt = p.get("data_b64").and_then(|v| v.as_str());
                    let bytes = if let Some(b64) = raw_b64_opt {
                        match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                            Ok(b) => b,
                            Err(e) => {
                                return LocalIpcResponse::err(
                                    id,
                                    "invalid_params",
                                    format!("invalid base64 payload for file.push: {e}"),
                                );
                            }
                        }
                    } else if let Some(content) = p.get("content").and_then(|v| v.as_str()) {
                        content.as_bytes().to_vec()
                    } else {
                        return LocalIpcResponse::err(
                            id,
                            "invalid_params",
                            "missing data_b64 or content for file.push",
                        );
                    };

                    let is_remote = self
                        .target_node_id(p)
                        .as_deref()
                        .is_some_and(|nid| self.is_remote_target(nid));
                    if is_remote {
                        if let Ok(text) = String::from_utf8(bytes.clone()) {
                            self.exec_computer_op(
                                &id,
                                p,
                                RemoteComputerOp::WriteFile {
                                    path: remote_path,
                                    content: text,
                                    create_dirs: true,
                                },
                            )
                            .await
                        } else {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            self.exec_computer_op(
                                &id,
                                p,
                                RemoteComputerOp::FileChunkOp {
                                    op: "write_chunk".to_string(),
                                    transfer_id: format!("ipc-push-{}", uuid::Uuid::new_v4()),
                                    path: remote_path,
                                    offset: 0,
                                    data_b64: Some(encoded),
                                    sha256: None,
                                    total_size: Some(bytes.len() as u64),
                                },
                            )
                            .await
                        }
                    } else {
                        if let Some(parent) = std::path::Path::new(&remote_path).parent() {
                            if !parent.as_os_str().is_empty() {
                                if let Err(e) = tokio::fs::create_dir_all(parent).await {
                                    return LocalIpcResponse::err(
                                        id,
                                        "file_push_failed",
                                        format!(
                                            "failed to create directories for '{remote_path}': {e}"
                                        ),
                                    );
                                }
                            }
                        }
                        match tokio::fs::write(&remote_path, &bytes).await {
                            Ok(()) => LocalIpcResponse::ok(
                                id,
                                serde_json::json!({
                                    "ok": true,
                                    "path": remote_path,
                                    "bytes_written": bytes.len(),
                                    "stdout": format!("Wrote {} bytes to {}", bytes.len(), remote_path),
                                }),
                            ),
                            Err(e) => LocalIpcResponse::err(
                                id,
                                "file_push_failed",
                                format!("failed to write '{remote_path}': {e}"),
                            ),
                        }
                    }
                }
                "file.pull" => {
                    let remote_path = p
                        .get("remote_path")
                        .or_else(|| p.get("path"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if remote_path.is_empty() {
                        return LocalIpcResponse::err(
                            id,
                            "invalid_params",
                            "missing remote_path or path",
                        );
                    }
                    let max_bytes = p
                        .get("max_bytes")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let is_remote = self
                        .target_node_id(p)
                        .as_deref()
                        .is_some_and(|nid| self.is_remote_target(nid));
                    if is_remote {
                        self.exec_computer_op(
                            &id,
                            p,
                            RemoteComputerOp::ReadFile {
                                path: remote_path,
                                max_bytes,
                            },
                        )
                        .await
                    } else {
                        match tokio::fs::read(&remote_path).await {
                            Ok(mut bytes) => {
                                if let Some(limit) = max_bytes {
                                    if bytes.len() > limit {
                                        bytes.truncate(limit);
                                    }
                                }
                                let data_b64 =
                                    base64::engine::general_purpose::STANDARD.encode(&bytes);
                                LocalIpcResponse::ok(
                                    id,
                                    serde_json::json!({
                                        "ok": true,
                                        "path": remote_path,
                                        "size": bytes.len(),
                                        "data_b64": data_b64,
                                    }),
                                )
                            }
                            Err(e) => LocalIpcResponse::err(
                                id,
                                "file_pull_failed",
                                format!("failed to read '{remote_path}': {e}"),
                            ),
                        }
                    }
                }
                "file.chunk" | "file.upload" | "file.download" => {
                    let sub_op = p
                        .get("op")
                        .or_else(|| p.get("chunk_op"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(match method {
                            "file.upload" => "write_chunk",
                            "file.download" => "read_chunk",
                            _ => "read_chunk",
                        })
                        .to_string();
                    let op = RemoteComputerOp::FileChunkOp {
                        op: sub_op,
                        transfer_id: p
                            .get("transfer_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("ipc-xfer")
                            .to_string(),
                        path: p
                            .get("path")
                            .or_else(|| p.get("remote_path"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        offset: p.get("offset").and_then(|v| v.as_u64()).unwrap_or(0),
                        data_b64: p
                            .get("data_b64")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        sha256: p.get("sha256").and_then(|v| v.as_str()).map(str::to_string),
                        total_size: p.get("total_size").and_then(|v| v.as_u64()),
                    };
                    self.exec_computer_op(&id, p, op).await
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Clipboard domain
        if method.starts_with("clipboard.") {
            return match method {
                "clipboard.get" => {
                    self.exec_computer_op(&id, p, RemoteComputerOp::ClipboardGet)
                        .await
                }
                "clipboard.set" => {
                    let op = RemoteComputerOp::ClipboardSet {
                        text: p.get("text").and_then(|v| v.as_str()).map(str::to_string),
                        image_b64: p
                            .get("image_b64")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        mime_type: p
                            .get("mime_type")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                    };
                    self.exec_computer_op(&id, p, op).await
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Chat & Messaging domain
        if method.starts_with("chat.") || method.starts_with("msg.") {
            if method == "msg.history" && p.get("offset_id").and_then(|v| v.as_u64()).is_some() {
                return LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("offset_id requires HTTP fallback: {method}"),
                );
            }
            if !matches!(
                method,
                "chat.list" | "msg.list" | "msg.history" | "msg.send"
            ) {
                return LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                );
            }
            let token = match self.require_token(&client, &id) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            return match method {
                "chat.list" => match client.http_client.get_chats(&token).await {
                    Ok(chats) => LocalIpcResponse::ok(id, serde_json::json!({ "chats": chats })),
                    Err(e) => LocalIpcResponse::err(id, "chat_list_failed", e.to_string()),
                },
                "msg.list" | "msg.history" => {
                    let chat_id = p.get("chat_id").and_then(|v| v.as_u64()).unwrap_or(0);
                    let limit = p.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize);
                    match client
                        .http_client
                        .get_chat_messages(&token, chat_id, limit)
                        .await
                    {
                        Ok(msgs) => {
                            LocalIpcResponse::ok(id, serde_json::json!({ "messages": msgs }))
                        }
                        Err(e) => LocalIpcResponse::err(id, "msg_list_failed", e.to_string()),
                    }
                }
                "msg.send" => {
                    let chat_id = p.get("chat_id").and_then(|v| v.as_u64()).unwrap_or(0);
                    if crate::views::app_shell::shell_e2ee::ShellE2eeState::is_e2ee_chat_in_local_store(
                        &client.local_store,
                        chat_id,
                    ) {
                        LocalIpcResponse::err(
                            id,
                            "e2ee_plaintext_forbidden",
                            "Plaintext IPC msg.send is forbidden for E2EE chats",
                        )
                    } else {
                        let text = p
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let reply_to = p
                            .get("reply_to")
                            .or_else(|| p.get("reply_to_id"))
                            .and_then(|v| v.as_u64());
                        let skip_server_bot_reply = p
                            .get("skip_server_bot_reply")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let rich_req = gpui_telegram_client::net::RichSendMessageRequest {
                            chat_id: chat_id as i64,
                            text: Some(text),
                            reply_to: reply_to.map(|v| v as i64),
                            client_nonce: Some(client.next_client_nonce()),
                            skip_server_bot_reply,
                            ..Default::default()
                        };
                        match client.http_client.send_message_rich(&token, &rich_req).await {
                            Ok(sent) => Self::ipc_ok_serialized(id, &sent),
                            Err(e) => LocalIpcResponse::err(id, "msg_send_failed", e.to_string()),
                        }
                    }
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // MCP domain
        if method.starts_with("mcp.") {
            return match method {
                "mcp.grants" => match client.list_mcp_grants_async().await {
                    Ok(resp) => Self::ipc_ok_serialized(id, &resp),
                    Err(e) => LocalIpcResponse::err(id, "mcp_grants_failed", e.to_string()),
                },
                "mcp.revoke" => {
                    let family_id = p.get("family_id").and_then(|v| v.as_str()).unwrap_or("");
                    match client.revoke_mcp_grant_async(family_id).await {
                        Ok(()) => LocalIpcResponse::ok(
                            id,
                            serde_json::json!({ "revoked": true, "family_id": family_id }),
                        ),
                        Err(e) => LocalIpcResponse::err(id, "mcp_revoke_failed", e.to_string()),
                    }
                }
                "mcp.tools" => LocalIpcResponse::ok(
                    id,
                    serde_json::json!({
                        "tools": [
                            "devices.list", "devices.exec", "screen.capture", "gui.input",
                            "terminal.new", "terminal.exec", "terminal.read",
                            "files.list", "files.read", "files.write",
                            "chats.list", "messages.list", "messages.send",
                            "browser.status", "browser.spaces", "browser.tabs",
                            "browser.snapshot", "browser.run", "browser.js",
                            "browser.emergency_stop"
                        ]
                    }),
                ),
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        // Canonical Fabushi Browser RPC domain (`browser.status`, `browser.spaces`, `browser.tabs`,
        // `browser.snapshot`, `browser.run`, `browser.js`/`browser.code`, `browser.emergency_stop`)
        if is_browser_rpc_method(method) {
            let member_id = client
                .current_user_id()
                .map(|uid| uid.to_string())
                .unwrap_or_else(|| "local".to_string());
            let rpc_ctx = BrowserRpcContext::new(member_id, "desktop_ipc");
            let Some(handler) = self.browser_rpc.read().clone() else {
                let err = BrowserRpcError::unavailable(
                    "Fabushi Desktop browser RPC runtime is not attached yet.",
                    "Open or initialize Fabushi Desktop's built-in browser (or connect the Chrome extension) and retry.",
                );
                return LocalIpcResponse::err(id, err.code(), err.to_string());
            };
            return match handler.handle_browser_rpc(&rpc_ctx, method, p.clone()).await {
                Ok(val) => LocalIpcResponse::ok(id, val),
                Err(err) => LocalIpcResponse::err(id, err.code(), err.to_string()),
            };
        }

        // Desktop UI trigger domain (`ui.point_and_chat`)
        if method.starts_with("ui.") {
            return match method {
                "ui.point_and_chat" => {
                    let bot_id = p
                        .get("bot_id")
                        .or_else(|| p.get("bot"))
                        .or_else(|| p.get("bot_username"))
                        .and_then(|v| {
                            v.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        });
                    let bot_user_id = p
                        .get("bot_user_id")
                        .and_then(|v| v.as_i64())
                        .or_else(|| bot_id.as_deref().and_then(|s| s.parse::<i64>().ok()));
                    let source = p
                        .get("source")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| Some("ipc".to_string()));
                    let trigger = PointAndChatIpcTrigger {
                        bot_id: bot_id.clone(),
                        bot_user_id,
                        source: source.clone(),
                    };
                    Self::enqueue_point_and_chat_trigger(trigger);
                    if let Some(hook) = self.point_and_chat_notify.read().clone() {
                        hook.notify_one();
                    }
                    Self::point_and_chat_notify().notify_one();
                    LocalIpcResponse::ok(
                        id,
                        serde_json::json!({
                            "ok": true,
                            "triggered": true,
                            "method": "ui.point_and_chat",
                            "bot_id": bot_id,
                            "bot_user_id": bot_user_id,
                            "source": source,
                            "message": "Triggered Fabushi Point and Chat overlay.",
                        }),
                    )
                }
                _ => LocalIpcResponse::err(
                    id,
                    "method_not_found",
                    format!("unknown method: {method}"),
                ),
            };
        }

        LocalIpcResponse::err(
            id,
            "method_not_found",
            format!("unknown IPC method: {method}"),
        )
    }
}

impl LocalIpcHandler for DesktopLocalIpcHandler {
    fn handle(&self, req: LocalIpcRequest) -> BoxFuture<'_, LocalIpcResponse> {
        Box::pin(async move { self.dispatch(req).await })
    }
}

#[cfg(test)]
mod point_and_chat_ipc_tests {
    use super::*;

    #[test]
    fn point_and_chat_ipc_trigger_queue_and_static_notify_are_stable() {
        assert!(Arc::ptr_eq(
            &DesktopLocalIpcHandler::point_and_chat_notify(),
            &DesktopLocalIpcHandler::point_and_chat_notify()
        ));
        // Drain any prior items and verify bounded FIFO enqueue/pop behavior.
        while DesktopLocalIpcHandler::pop_pending_point_and_chat_trigger().is_some() {}
        DesktopLocalIpcHandler::enqueue_point_and_chat_trigger(PointAndChatIpcTrigger {
            bot_id: Some("777000".to_string()),
            bot_user_id: Some(777_000),
            source: Some("cli".to_string()),
        });
        let popped = DesktopLocalIpcHandler::pop_pending_point_and_chat_trigger()
            .expect("queued trigger");
        assert_eq!(popped.bot_id.as_deref(), Some("777000"));
        assert_eq!(popped.bot_user_id, Some(777_000));
        assert_eq!(popped.source.as_deref(), Some("cli"));
    }
}
