//! Desktop local loopback bridge (`ExtensionLoopbackServer`) anchored to [`FabushiLocalHarness`],
//! cross-end approval sync (`approval-sync-v1`) via `ApprovalLedger`, bidirectional origin
//! policy sync, Native Messaging manifest helper (`com.fabushi.extension_host`), and
//! Extension Sign-In 3-choice Number-Matching polling/resolution.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bot_browser::{
    BotBrowserError, EXTENSION_NATIVE_HOST_NAME, ExtApprovalDecision, ExtApprovalKind,
    ExtensionHub, ExtensionHubEvent, ExtensionLoopbackConfig, ExtensionLoopbackServer,
    NativeMessagingManifest, OriginValidationPolicy, PendingExtApproval,
    build_native_messaging_manifest,
};
use fabushi_harness::security::approval::{ApprovalCheckResult, ApprovalLedger};
use gpui::{AsyncApp, Context, WeakEntity};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::views::app_shell::FabushiLocalHarness;
use crate::views::settings::sections::settings_browser::SettingsBrowserEvent;
pub use crate::views::settings::sections::settings_browser::{
    DesktopExtensionSnapshot, ExtensionSharedTabRow, PendingExtensionApprovalRow,
    PendingExtensionSignInRow,
};
use crate::views::shell::AppShell;

pub const EXTENSION_BRIDGE_DISCOVERY_FILENAME: &str = "extension_bridge.json";
pub const EXTENSION_APPROVAL_LEDGER_SESSION: &str = "desktop_chrome_extension";
pub const EXTENSION_APPROVAL_TOOL_NAME: &str = "chrome_extension_approval";
const DEFAULT_LOCAL_MEMBER_ID: &str = "local";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionSignInRequestsDto {
    #[serde(default)]
    pub requests: Vec<ExtensionSignInItemDto>,
    #[serde(default)]
    pub snoozed_until: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionSignInItemDto {
    pub id: String,
    pub choices: [u8; 3],
    #[serde(default)]
    pub platform: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Deserialize)]
struct SignInActionRespDto {
    #[serde(default)]
    status: String,
}

/// AppShell-owned state for the local Chrome Extension loopback bridge and sign-in linkage.
pub struct ShellExtensionBridgeState {
    pub hub: Arc<ExtensionHub>,
    pub server: Option<Arc<ExtensionLoopbackServer>>,
    pub local_member_id: String,
    pub discovery_path: Option<PathBuf>,
    pub native_messaging_ready: bool,
    pub pending_sign_in_requests: Vec<PendingExtensionSignInRow>,
    pub sign_in_snoozed_until: Option<String>,
    pub last_error: Option<String>,
    pub starting: bool,
    pub listener_generation: u64,
    pub sign_in_poll_generation: u64,
}

impl Default for ShellExtensionBridgeState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellExtensionBridgeState {
    pub fn new() -> Self {
        Self {
            hub: Arc::new(ExtensionHub::new()),
            server: None,
            local_member_id: DEFAULT_LOCAL_MEMBER_ID.to_string(),
            discovery_path: None,
            native_messaging_ready: false,
            pending_sign_in_requests: Vec::new(),
            sign_in_snoozed_until: None,
            last_error: None,
            starting: false,
            listener_generation: 0,
            sign_in_poll_generation: 0,
        }
    }

    pub fn reset_on_logout(&mut self, tokio_handle: Option<&tokio::runtime::Handle>) {
        self.listener_generation = self.listener_generation.wrapping_add(1);
        self.sign_in_poll_generation = self.sign_in_poll_generation.wrapping_add(1);
        self.pending_sign_in_requests.clear();
        self.sign_in_snoozed_until = None;
        self.last_error = None;
        self.starting = false;
        self.hub.trigger_emergency_stop(
            &self.local_member_id,
            "desktop account signed out",
            Some("desktop".to_string()),
        );
        self.hub.disconnect_member_sessions(&self.local_member_id);
        if let Some(server) = self.server.take() {
            if let Some(handle) = tokio_handle {
                handle.spawn(async move { server.stop().await });
            }
        }
        self.local_member_id = DEFAULT_LOCAL_MEMBER_ID.to_string();
    }
}

/// Anchors an [`ExtensionLoopbackServer`] to `harness` (`~/.fabushi/extension_bridge.json`,
/// mode `0600` on Unix) and records the mounted component in `FabushiStateDb`.
pub async fn start_extension_loopback_for_harness(
    harness: &FabushiLocalHarness,
    hub: Arc<ExtensionHub>,
    local_member_id: impl Into<String>,
    origin_policy: OriginValidationPolicy,
) -> Result<(Arc<ExtensionLoopbackServer>, PathBuf), BotBrowserError> {
    let discovery_path = harness.canonical_brand_write_path(EXTENSION_BRIDGE_DISCOVERY_FILENAME);
    let cfg = ExtensionLoopbackConfig {
        bind_port: 0,
        host_id: format!("fabushi-desktop-{}", uuid::Uuid::new_v4().simple()),
        local_member_id: local_member_id.into(),
        discovery_path: Some(discovery_path.clone()),
        write_discovery_file: true,
        origin_policy,
        ..ExtensionLoopbackConfig::default()
    };
    let server = Arc::new(ExtensionLoopbackServer::start(hub, cfg).await?);
    harness.record_runtime_component("chrome_extension_bridge", &discovery_path);
    Ok((server, discovery_path))
}

/// Generates a Chrome/Chromium Native Messaging host manifest (`com.fabushi.extension_host`).
pub fn build_desktop_native_messaging_manifest(
    host_path: impl AsRef<Path>,
    allowed_extension_ids: &[String],
) -> Result<NativeMessagingManifest, BotBrowserError> {
    build_native_messaging_manifest(host_path, allowed_extension_ids)
}

/// Formats a copyable JSON Native Messaging manifest for `com.fabushi.extension_host`.
pub fn format_desktop_native_messaging_manifest_json(
    host_path: impl AsRef<Path>,
    allowed_extension_ids: &[String],
) -> Result<String, BotBrowserError> {
    let manifest = build_desktop_native_messaging_manifest(host_path, allowed_extension_ids)?;
    serde_json::to_string_pretty(&manifest)
        .map_err(|e| BotBrowserError::Io(format!("serialize native manifest failed: {e}")))
}

pub fn parse_extension_approval_decision(raw: &str) -> Result<ExtApprovalDecision, BotBrowserError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "once" | "allow_once" => Ok(ExtApprovalDecision::Once),
        "always" | "allow_always" => Ok(ExtApprovalDecision::Always),
        "deny" | "reject" => Ok(ExtApprovalDecision::Deny),
        other => Err(BotBrowserError::PermissionDenied(format!(
            "unsupported extension approval decision '{other}'"
        ))),
    }
}

/// Resolves a cross-end extension approval (`approval-sync-v1`) through `ApprovalLedger`:
/// - Never allows `Always` on sensitive kinds (`password|payment|sign_in|download|prompt_injection`).
/// - For `Once`: atomically grants and consumes a single-use value-bound entry in `ApprovalLedger`.
/// - For `Always` (`Site` only): records exact approval and pushes updated policy to Chrome.
pub fn resolve_cross_end_approval_with_ledger(
    hub: &ExtensionHub,
    ledger: &ApprovalLedger,
    member_id: &str,
    approval_id: &str,
    decision: ExtApprovalDecision,
    resolved_by: Option<String>,
) -> Result<PendingExtApproval, BotBrowserError> {
    let pending = hub
        .list_pending_approvals(member_id)
        .into_iter()
        .find(|item| item.approval_id == approval_id)
        .ok_or_else(|| {
            BotBrowserError::CardNotFound(format!(
                "pending extension approval '{approval_id}' not found or already resolved"
            ))
        })?;
    pending.kind.validate_decision(decision)?;

    let bound_args = json!({
        "approval_id": pending.approval_id,
        "kind": pending.kind.as_str(),
        "origin": pending.origin,
        "args_hash": pending.args_hash,
    });
    match decision {
        ExtApprovalDecision::Once => {
            ledger.grant_once(EXTENSION_APPROVAL_LEDGER_SESSION, EXTENSION_APPROVAL_TOOL_NAME, &bound_args);
            let check = ledger.check_and_consume(
                EXTENSION_APPROVAL_LEDGER_SESSION,
                EXTENSION_APPROVAL_TOOL_NAME,
                &bound_args,
                None,
            );
            if !matches!(check, ApprovalCheckResult::ApprovedOnceConsumed { .. }) {
                return Err(BotBrowserError::PermissionDenied(
                    "failed atomic single-use consumption in ApprovalLedger".to_string(),
                ));
            }
        }
        ExtApprovalDecision::Always => {
            if pending.kind != ExtApprovalKind::Site {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "approval decision 'always' is forbidden for sensitive kind '{}'",
                    pending.kind.as_str()
                )));
            }
            ledger.grant_session_exact(
                EXTENSION_APPROVAL_LEDGER_SESSION,
                EXTENSION_APPROVAL_TOOL_NAME,
                &bound_args,
            );
        }
        ExtApprovalDecision::Deny => {}
    }

    hub.resolve_approval(member_id, approval_id, decision, resolved_by, None)
}

/// Builds a live [`DesktopExtensionSnapshot`] from the hub, optional server, and sign-in state.
#[allow(clippy::too_many_arguments)]
pub fn build_snapshot_from_hub(
    hub: &ExtensionHub,
    server: Option<&ExtensionLoopbackServer>,
    local_member_id: &str,
    discovery_path: Option<&Path>,
    native_messaging_ready: bool,
    pending_sign_in_requests: &[PendingExtensionSignInRow],
    sign_in_snoozed_until: Option<&str>,
    last_error: Option<&str>,
) -> DesktopExtensionSnapshot {
    let status = hub.member_status(local_member_id);
    let primary = status.sessions.first();
    DesktopExtensionSnapshot {
        running: server.is_some(),
        port: server.map(ExtensionLoopbackServer::port),
        ws_url: server.map(|s| s.ws_url().to_string()),
        host_id: server.map(|s| s.host_id().to_string()),
        discovery_file_path: discovery_path.map(|p| p.display().to_string()),
        native_messaging_host_name: EXTENSION_NATIVE_HOST_NAME.to_string(),
        native_messaging_ready,
        connected: status.connected,
        connected_extension_id: primary.map(|s| s.extension_id.clone()),
        connected_extension_version: primary.map(|s| s.extension_version.clone()),
        connected_sessions: status.sessions.len(),
        share_enabled: primary.is_some_and(|s| s.share_enabled),
        shared_tabs: status
            .shared_tabs
            .into_iter()
            .map(|nt| ExtensionSharedTabRow {
                namespaced_tab_id: nt.namespaced_tab_id,
                title: nt.tab.title,
                sanitized_url: nt.tab.url,
                active: nt.tab.active,
            })
            .collect(),
        synced_allowed_origins: status.policy.allowed_origins,
        synced_blocked_origins: status.policy.blocked_origins,
        pending_approvals: status
            .pending_approvals
            .into_iter()
            .map(|a| PendingExtensionApprovalRow {
                approval_id: a.approval_id,
                kind: a.kind.as_str().to_string(),
                origin: a.origin,
                host: a.host,
                summary: a.summary,
                args_hash: a.args_hash,
                allows_always: a.kind.allows_always_decision(),
            })
            .collect(),
        pending_sign_in_requests: pending_sign_in_requests.to_vec(),
        sign_in_snoozed_until: sign_in_snoozed_until.map(ToString::to_string),
        last_error: last_error.map(ToString::to_string),
    }
}

fn is_safe_sign_in_request_id(id: &str) -> bool {
    let t = id.trim();
    !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn sign_in_http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())
}

pub async fn fetch_extension_sign_in_requests(base_url: &str, bearer: &str) -> Result<ExtensionSignInRequestsDto, String> {
    let url = format!("{}/api/v1/fabushi/extension-sign-in/requests", base_url.trim_end_matches('/'));
    let resp = sign_in_http()?.get(&url).bearer_auth(bearer).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() { return Err(format!("extension sign-in poll HTTP {}", resp.status())); }
    resp.json::<ExtensionSignInRequestsDto>().await.map_err(|e| e.to_string())
}

pub async fn post_extension_sign_in_answer(base_url: &str, bearer: &str, request_id: &str, number: u8) -> Result<String, String> {
    if !is_safe_sign_in_request_id(request_id) { return Err("invalid extension sign-in request_id".into()); }
    let url = format!("{}/api/v1/fabushi/extension-sign-in/requests/{}/answer", base_url.trim_end_matches('/'), request_id.trim());
    let resp = sign_in_http()?.post(&url).bearer_auth(bearer).json(&json!({ "number": number })).send().await.map_err(|e| e.to_string())?;
    let code = resp.status();
    let parsed = resp.json::<SignInActionRespDto>().await.ok();
    if !code.is_success() { return Err(format!("extension sign-in answer HTTP {code}")); }
    Ok(parsed.map(|d| d.status).filter(|s| !s.is_empty()).unwrap_or_else(|| "approved".into()))
}

pub async fn post_extension_sign_in_deny(base_url: &str, bearer: &str, request_id: &str, snooze: Option<String>) -> Result<String, String> {
    if !is_safe_sign_in_request_id(request_id) { return Err("invalid extension sign-in request_id".into()); }
    let url = format!("{}/api/v1/fabushi/extension-sign-in/requests/{}/deny", base_url.trim_end_matches('/'), request_id.trim());
    let body = snooze.map(|s| json!({ "snooze": s })).unwrap_or_else(|| json!({}));
    let resp = sign_in_http()?.post(&url).bearer_auth(bearer).json(&body).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() { return Err(format!("extension sign-in deny HTTP {}", resp.status())); }
    Ok("denied".into())
}

pub async fn delete_extension_sign_in_snooze(base_url: &str, bearer: &str) -> Result<(), String> {
    let url = format!("{}/api/v1/fabushi/extension-sign-in/snooze", base_url.trim_end_matches('/'));
    let resp = sign_in_http()?.delete(&url).bearer_auth(bearer).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() { return Err(format!("clear sign-in snooze HTTP {}", resp.status())); }
    Ok(())
}

impl AppShell {
    /// Starts the local loopback bridge anchored to `FabushiLocalHarness` and attaches
    /// `ExtensionHub` to `BrowserSessionRegistry`.
    pub fn ensure_extension_bridge_started(&mut self, cx: &mut Context<Self>) {
        let member_id = self
            .session_sync
            .user_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| DEFAULT_LOCAL_MEMBER_ID.to_string());
        self.bot_browser.extension_bridge.local_member_id = member_id.clone();

        let hub = Arc::clone(&self.bot_browser.extension_bridge.hub);
        self.bot_browser.browser_registry.set_extension_hub(Arc::clone(&hub));
        self.bot_browser.browser_registry.set_default_extension_member_id(Some(member_id.clone()));
        self.sync_desktop_origin_policy_to_extension();
        self.sync_desktop_ipc_browser_rpc();

        if self.bot_browser.extension_bridge.server.is_some()
            || self.bot_browser.extension_bridge.starting
        {
            return;
        }
        self.bot_browser.extension_bridge.starting = true;
        let harness = self.ensure_fabushi_harness();
        let tokio_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn(async move {
                let _ = tx.send(
                    start_extension_loopback_for_harness(
                        &harness,
                        hub,
                        member_id,
                        OriginValidationPolicy::default(),
                    )
                    .await,
                );
            });
            if let Ok(result) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    shell.bot_browser.extension_bridge.starting = false;
                    match result {
                        Ok((server, path)) => {
                            shell.bot_browser.extension_bridge.server = Some(server);
                            shell.bot_browser.extension_bridge.discovery_path = Some(path);
                            shell.bot_browser.extension_bridge.last_error = None;
                            shell.sync_desktop_origin_policy_to_extension();
                            shell.spawn_extension_hub_event_listener(cx);
                        }
                        Err(err) => {
                            shell.bot_browser.extension_bridge.last_error = Some(err.to_string());
                        }
                    }
                    shell.sync_browser_settings_view(cx);
                });
            }
        })
        .detach();
    }

    fn spawn_extension_hub_event_listener(&mut self, cx: &mut Context<Self>) {
        self.bot_browser.extension_bridge.listener_generation =
            self.bot_browser.extension_bridge.listener_generation.wrapping_add(1);
        let expected_gen = self.bot_browser.extension_bridge.listener_generation;
        let mut rx = self.bot_browser.extension_bridge.hub.subscribe_events();
        let tokio_handle = self.client.runtime().handle().clone();
        let (fwd_tx, mut fwd_rx) = futures::channel::mpsc::unbounded::<ExtensionHubEvent>();
        tokio_handle.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if fwd_tx.unbounded_send(ev).is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            use futures::StreamExt;
            while let Some(ev) = fwd_rx.next().await {
                let keep = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.extension_bridge.listener_generation != expected_gen {
                            return false;
                        }
                        match ev {
                            ExtensionHubEvent::SessionConnected(_) => {
                                shell.sync_desktop_origin_policy_to_extension();
                            }
                            ExtensionHubEvent::PolicySynced { policy, .. } => {
                                shell.apply_extension_policy_sync_to_desktop(
                                    &policy.allowed_origins,
                                    &policy.blocked_origins,
                                    cx,
                                );
                            }
                            ExtensionHubEvent::EmergencyStop { reason, .. } => {
                                shell.bot_browser.browser_settings_notice =
                                    Some((true, format!("Chrome extension emergency stop: {reason}")));
                            }
                            _ => {}
                        }
                        shell.sync_browser_settings_view(cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Pushes Desktop allowed/blocked origin lists to connected Chrome extensions without
    /// weakening stricter extension policies (e.g., `"disabled"` after emergency stop).
    pub fn sync_desktop_origin_policy_to_extension(&self) {
        let member_id = &self.bot_browser.extension_bridge.local_member_id;
        let _ = self.bot_browser.extension_bridge.hub.sync_policy(
            member_id,
            self.preferences.browser.agent_allowed_origins.clone(),
            self.preferences.browser.agent_blocked_origins.clone(),
            None,
            None,
        );
    }

    fn apply_extension_policy_sync_to_desktop(
        &mut self,
        ext_allowed: &[String],
        ext_blocked: &[String],
        cx: &mut Context<Self>,
    ) {
        let needs_update = ext_allowed
            .iter()
            .any(|r| !self.preferences.browser.agent_allowed_origins.iter().any(|x| x == r))
            || ext_blocked
                .iter()
                .any(|r| !self.preferences.browser.agent_blocked_origins.iter().any(|x| x == r));
        if !needs_update {
            return;
        }
        let add_allowed = ext_allowed.to_vec();
        let add_blocked = ext_blocked.to_vec();
        self.update_preferences(cx, |p| {
            for r in &add_allowed {
                let _ = p.browser.add_allowed_origin(r);
            }
            for r in &add_blocked {
                let _ = p.browser.add_blocked_origin(r);
            }
        });
        self.sync_browser_subagent_preferences_to_active_host();
    }

    /// Builds the live [`DesktopExtensionSnapshot`] projected into `Settings > Browser`.
    pub fn build_desktop_extension_snapshot(&self) -> DesktopExtensionSnapshot {
        let st = &self.bot_browser.extension_bridge;
        build_snapshot_from_hub(
            &st.hub,
            st.server.as_deref(),
            &st.local_member_id,
            st.discovery_path.as_deref(),
            st.native_messaging_ready,
            &st.pending_sign_in_requests,
            st.sign_in_snoozed_until.as_deref(),
            st.last_error.as_deref(),
        )
    }

    /// Polls `GET /api/v1/fabushi/extension-sign-in/requests` off-thread when signed in.
    pub fn refresh_extension_sign_in_requests_async(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.client.token() else {
            return;
        };
        let base_url = self.client.http_client.base_url.clone();
        let tokio_handle = self.client.runtime().handle().clone();
        self.bot_browser.extension_bridge.sign_in_poll_generation =
            self.bot_browser.extension_bridge.sign_in_poll_generation.wrapping_add(1);
        let expected_gen = self.bot_browser.extension_bridge.sign_in_poll_generation;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn(async move {
                let _ = tx.send(fetch_extension_sign_in_requests(&base_url, &token).await);
            });
            if let Ok(Ok(dto)) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    if shell.bot_browser.extension_bridge.sign_in_poll_generation != expected_gen {
                        return;
                    }
                    shell.bot_browser.extension_bridge.pending_sign_in_requests = dto
                        .requests
                        .into_iter()
                        .map(|r| PendingExtensionSignInRow {
                            id: r.id,
                            choices: r.choices,
                            platform: r.platform,
                            created_at: r.created_at,
                            expires_at: r.expires_at,
                        })
                        .collect();
                    shell.bot_browser.extension_bridge.sign_in_snoozed_until = dto.snoozed_until;
                    shell.sync_browser_settings_view(cx);
                });
            }
        })
        .detach();
    }

    fn spawn_sign_in_http_action<Fut>(&mut self, cx: &mut Context<Self>, fut: Fut)
    where
        Fut: std::future::Future<Output = (bool, String)> + Send + 'static,
    {
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn(async move {
                let _ = tx.send(fut.await);
            });
            if let Ok(notice) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    shell.bot_browser.browser_settings_notice = Some(notice);
                    shell.refresh_extension_sign_in_requests_async(cx);
                    shell.sync_browser_settings_view(cx);
                });
            }
        })
        .detach();
    }

    /// Handles all Chrome Extension & Extension Sign-In variants of [`SettingsBrowserEvent`].
    pub fn handle_extension_settings_event(
        &mut self,
        ev: &SettingsBrowserEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_zh = self.active_lang_id().starts_with("zh");
        match ev {
            SettingsBrowserEvent::RotateExtensionBridgeSecret => {
                let notice = if let Some(ref server) = self.bot_browser.extension_bridge.server {
                    match server.rotate_secret(true) {
                        Ok(_) => (
                            false,
                            if is_zh { "已轮换本机扩展桥接密钥，扩展需重新握手认证。" }
                            else { "Rotated local extension bridge secret; active sessions disconnected." }.to_string(),
                        ),
                        Err(err) => (true, format!("Rotate secret failed: {err}")),
                    }
                } else {
                    self.ensure_extension_bridge_started(cx);
                    (false, "Starting local extension loopback bridge…".to_string())
                };
                self.bot_browser.browser_settings_notice = Some(notice);
                self.sync_browser_settings_view(cx);
                true
            }
            SettingsBrowserEvent::EmergencyStopExtension => {
                let member_id = self.bot_browser.extension_bridge.local_member_id.clone();
                let affected = self.bot_browser.extension_bridge.hub.trigger_emergency_stop(
                    &member_id,
                    "user triggered emergency stop from Fabushi Desktop",
                    Some("desktop".to_string()),
                );
                self.ensure_fabushi_harness()
                    .revoke_session_approvals(EXTENSION_APPROVAL_LEDGER_SESSION);
                for sid in self.bot_browser.browser_registry.list_session_ids() {
                    if sid.starts_with("chrome:") {
                        if let Some(sess) = self.bot_browser.browser_registry.get_session(&sid) {
                            sess.user_cancel_ai();
                        }
                    }
                }
                self.bot_browser.browser_settings_notice = Some((
                    false,
                    if is_zh { format!("已向 {affected} 个 Chrome 扩展会话下发紧急停止并撤销待审批授权。") }
                    else { format!("Sent Emergency Stop to {affected} Chrome extension session(s).") },
                ));
                self.sync_browser_settings_view(cx);
                true
            }
            SettingsBrowserEvent::ResolveExtensionApproval { approval_id, decision } => {
                let harness = self.ensure_fabushi_harness();
                let member_id = self.bot_browser.extension_bridge.local_member_id.clone();
                let res = parse_extension_approval_decision(decision).and_then(|dec| {
                    resolve_cross_end_approval_with_ledger(
                        &self.bot_browser.extension_bridge.hub,
                        harness.approvals(),
                        &member_id,
                        approval_id,
                        dec,
                        Some("desktop".to_string()),
                    )
                    .map(|appr| (appr, dec))
                });
                match res {
                    Ok((appr, dec)) => {
                        if dec == ExtApprovalDecision::Always && appr.kind == ExtApprovalKind::Site {
                            let canonical_rule = match bot_browser::NormalizedOrigin::parse(&appr.origin) {
                                Ok(norm) => {
                                    let host = norm.host();
                                    let is_loopback =
                                        browser_policy::is_local_or_loopback_host(host);
                                    gpui_telegram_agent::hermes::browser_session::canonical_allow_always_rule_for(
                                        norm.as_str(),
                                        host,
                                        is_loopback,
                                    )
                                }
                                Err(_) => appr.origin.clone(),
                            };
                            let _ = self.persist_allowed_browser_origin_rule(&canonical_rule, cx);
                        }
                        self.bot_browser.browser_settings_notice =
                            Some((false, format!("Resolved extension approval ({}): {:?}", appr.origin, dec)));
                    }
                    Err(err) => self.bot_browser.browser_settings_notice = Some((true, err.to_string())),
                }
                self.sync_browser_settings_view(cx);
                true
            }
            SettingsBrowserEvent::AnswerExtensionSignIn { request_id, number } => {
                let Some(token) = self.client.token() else {
                    self.bot_browser.browser_settings_notice = Some((true, "Sign in to Fabushi first".into()));
                    self.sync_browser_settings_view(cx);
                    return true;
                };
                let (base_url, req_id, num) =
                    (self.client.http_client.base_url.clone(), request_id.clone(), *number);
                self.spawn_sign_in_http_action(cx, async move {
                    match post_extension_sign_in_answer(&base_url, &token, &req_id, num).await {
                        Ok(st) if st == "approved" => (false, "Approved Fabushi Chrome extension sign-in.".into()),
                        Ok(st) => (true, format!("Extension sign-in status: {st}")),
                        Err(e) => (true, e),
                    }
                });
                true
            }
            SettingsBrowserEvent::DenyExtensionSignIn { request_id, snooze } => {
                let Some(token) = self.client.token() else { return true; };
                let (base_url, req_id, snooze_opt) =
                    (self.client.http_client.base_url.clone(), request_id.clone(), snooze.clone());
                self.spawn_sign_in_http_action(cx, async move {
                    match post_extension_sign_in_deny(&base_url, &token, &req_id, snooze_opt).await {
                        Ok(_) => (false, "Denied extension sign-in request.".into()),
                        Err(e) => (true, e),
                    }
                });
                true
            }
            SettingsBrowserEvent::ClearExtensionSignInSnooze => {
                let Some(token) = self.client.token() else { return true; };
                let base_url = self.client.http_client.base_url.clone();
                self.spawn_sign_in_http_action(cx, async move {
                    match delete_extension_sign_in_snooze(&base_url, &token).await {
                        Ok(()) => (false, "Cleared extension sign-in snooze.".into()),
                        Err(e) => (true, e),
                    }
                });
                true
            }
            SettingsBrowserEvent::CopyExtensionNativeManifest => {
                let host_path = std::env::current_exe()
                    .unwrap_or_else(|_| PathBuf::from("/usr/local/bin/fabushi-extension-host"));
                let ext_id = self
                    .build_desktop_extension_snapshot()
                    .connected_extension_id
                    .unwrap_or_else(|| "fabushiextensionidplaceholder001".to_string());
                match format_desktop_native_messaging_manifest_json(host_path, &[ext_id]) {
                    Ok(json_str) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(json_str));
                        let msg = if is_zh { "已复制 com.fabushi.extension_host Native Messaging 清单到剪贴板。" }
                            else { "Copied com.fabushi.extension_host Native Messaging manifest to clipboard." }.to_string();
                        self.bot_browser.browser_settings_notice = Some((false, msg.clone()));
                        self.show_non_chat_toast(msg, 2400, cx);
                    }
                    Err(err) => self.bot_browser.browser_settings_notice = Some((true, err.to_string())),
                }
                self.sync_browser_settings_view(cx);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_browser::{ExtTabInfo, ExtWireFrame, ExtensionSessionRegistration};
    use fabushi_harness::brand::BrandConfigPaths;
    use tempfile::TempDir;

    fn test_harness(tmp: &TempDir) -> FabushiLocalHarness {
        FabushiLocalHarness::open_for_shell_with_brand_paths(
            BrandConfigPaths::for_home(tmp.path()),
            tmp.path(),
            tmp.path().join("storage"),
            Some("test-scope".to_string()),
        )
        .expect("test harness should open")
    }

    #[tokio::test]
    async fn loopback_server_anchors_to_harness_with_0600_discovery_and_manifest() {
        let tmp = TempDir::new().expect("tempdir");
        let harness = test_harness(&tmp);
        let hub = Arc::new(ExtensionHub::new());
        let policy = OriginValidationPolicy { allowed_extension_ids: Vec::new(), allow_loopback_or_empty_for_tests: true };
        let (server, path) = start_extension_loopback_for_harness(&harness, Arc::clone(&hub), "u1", policy).await.unwrap();
        assert!(path.ends_with(EXTENSION_BRIDGE_DISCOVERY_FILENAME) && path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let manifest = format_desktop_native_messaging_manifest_json("/opt/fabushi/host", &["abcdefghijklmnop".into()]).unwrap();
        assert!(manifest.contains(EXTENSION_NATIVE_HOST_NAME) && manifest.contains("chrome-extension://abcdefghijklmnop/"));
        let snap = build_snapshot_from_hub(&hub, Some(&server), "u1", Some(&path), true, &[], None, None);
        assert!(snap.running && snap.port == Some(server.port()));
        let before = server.discovery_snapshot().session_secret;
        assert_ne!(before, server.rotate_secret(true).unwrap().session_secret);
        server.stop().await;
    }

    #[test]
    fn cross_end_approval_uses_ledger_and_rejects_always_on_sensitive_kinds() {
        let (hub, ledger) = (ExtensionHub::new(), ApprovalLedger::new());
        let (sid, _rx) = hub.register_session(ExtensionSessionRegistration {
            member_id: "u1".into(), device_id: "dev1".into(),
            extension_id: "fabushiext001".into(), extension_version: "1.0.0".into(),
            capabilities: vec!["approval_sync_v1".into()],
        });
        let tab = ExtTabInfo { tab_id: 7, window_id: Some(1), url: "https://shop.example.com/pay".into(), title: "Checkout".into(), active: true, pinned: false, incognito: false, group_id: None };
        hub.handle_incoming_frame(&sid, ExtWireFrame::Presence { share_enabled: true, tabs: vec![tab], active_tab_id: Some(7), timestamp_ms: 1 }).unwrap();
        hub.handle_incoming_frame(&sid, ExtWireFrame::ApprovalRequested {
            approval_id: "appr-pay-1".into(), kind: ExtApprovalKind::Payment, origin: "https://shop.example.com".into(),
            host: "shop.example.com".into(), tab_id: Some(7), summary: "Checkout".into(), args_hash: "h1".into(),
            request_id: None, created_at_ms: 1, expires_at_ms: None,
        }).unwrap();

        assert!(resolve_cross_end_approval_with_ledger(&hub, &ledger, "u1", "appr-pay-1", ExtApprovalDecision::Always, Some("desktop".into())).is_err());
        let ok = resolve_cross_end_approval_with_ledger(&hub, &ledger, "u1", "appr-pay-1", ExtApprovalDecision::Once, Some("desktop".into())).unwrap();
        assert_eq!(ok.approval_id, "appr-pay-1");
        assert_eq!(ledger.pending_single_use_count(EXTENSION_APPROVAL_LEDGER_SESSION), 0);
        assert!(resolve_cross_end_approval_with_ledger(&hub, &ledger, "u1", "appr-pay-1", ExtApprovalDecision::Once, Some("desktop".into())).is_err());

        hub.handle_incoming_frame(&sid, ExtWireFrame::ApprovalRequested {
            approval_id: "appr-site-1".into(), kind: ExtApprovalKind::Site, origin: "https://docs.example.com".into(),
            host: "docs.example.com".into(), tab_id: Some(7), summary: "Docs".into(), args_hash: "h2".into(),
            request_id: None, created_at_ms: 2, expires_at_ms: None,
        }).unwrap();
        let site = resolve_cross_end_approval_with_ledger(&hub, &ledger, "u1", "appr-site-1", ExtApprovalDecision::Always, Some("desktop".into())).unwrap();
        assert_eq!(site.origin, "https://docs.example.com");
        assert!(hub.policy_for_member("u1").allowed_origins.contains(&"https://docs.example.com".to_string()));
    }
}
