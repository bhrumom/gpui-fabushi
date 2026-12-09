//! Desktop `ComputerCloudProvider` implementation for local in-process `FabushiBotHost`.
//!
//! Enables local desktop bots to inspect/bind/configure user computers via `gpui_telegram_client`
//! while executing commands targeted at the current local desktop machine directly in-process via
//! `gpui_telegram_client::net::api_computers::execute_local_computer_op` without a cloud round-trip.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fabushi_harness::computer_use::{
    ComputerDeliveryMode, ComputerExecutionBackend, CuaToolActionClass,
    LiveComputerUseCoordinator, RouteRefusalCode, RouteRequest, RouteTargetSpec,
    SidecarDriverError, classify_computer_tool,
};
use gpui_telegram_agent::computer::cloud_bridge::BoxFuture;
use gpui_telegram_agent::computer::{
    AgentCloudServerConfigInput, AgentComputerExecInput, AgentComputerExecOutput,
    AgentComputerNodeSummary, ComputerCloudProvider,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_client::net::api_computers::{
    execute_desktop_local_ai_op, shared_remote_engine,
};
use gpui_telegram_core::error::{Result as CoreResult, TelegramError};
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, CloudAuthMethod, ComputerNodeDto, ComputerNodeKind, ComputerRunPolicy,
    HostCapabilitiesDto, InputDeliveryMode, RemoteComputerCommandRequest, RemoteComputerOp,
    StatePredicateDto, UpdateBotComputerRequest, UpsertCloudComputerRequest, WindowCaptureMode,
};
use uuid::Uuid;

const DEFAULT_SHELL_TIMEOUT_MS: u64 = 30_000;
const MAX_SHELL_TIMEOUT_MS: u64 = 120_000;
const MAX_READ_BYTES_CAP: usize = 128 * 1024;

/// Bridges local desktop `FabushiBotHost` computer tools (`computer_list`, `computer_bind`,
/// `computer_configure_cloud`, `computer_exec`, `computer_file`, `computer_screen`, CUA 2.0)
/// to both the current local host fast-path and remote computers managed via `TelegramClient`.
pub struct DesktopComputerCloudProvider {
    client: Arc<TelegramClient>,
    bot_policies: Option<Arc<fabushi_harness::security::BotPolicyStore>>,
    computer_use: Option<Arc<LiveComputerUseCoordinator>>,
    sidecar_probed: Arc<AtomicBool>,
}

impl DesktopComputerCloudProvider {
    pub fn new(client: Arc<TelegramClient>) -> Self {
        Self {
            client,
            bot_policies: None,
            computer_use: None,
            sidecar_probed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_bot_policies(
        mut self,
        bot_policies: Arc<fabushi_harness::security::BotPolicyStore>,
    ) -> Self {
        self.bot_policies = Some(bot_policies);
        self
    }

    pub fn with_computer_use_coordinator(
        mut self,
        coordinator: Arc<LiveComputerUseCoordinator>,
    ) -> Self {
        self.computer_use = Some(coordinator);
        self
    }

    fn local_bot_policy_violation(
        &self,
        caller_bot_id: Option<u64>,
        remote_op: &RemoteComputerOp,
        is_local_target: bool,
    ) -> Option<String> {
        let store = self.bot_policies.as_ref()?;
        let bid = caller_bot_id?;
        let policy = store.get_persisted(bid)?;
        if !policy.computer_use {
            return Some(
                "local_bot_computer_disabled: 此助手的 Computer Use 权限已在本地资料卡中关闭，请重新开启后再执行电脑控制操作"
                    .to_string(),
            );
        }
        if is_local_target {
            if let RemoteComputerOp::WriteFile { path, .. }
            | RemoteComputerOp::ReadFile { path, .. }
            | RemoteComputerOp::ListDir { path } = remote_op
            {
                let p = std::path::Path::new(path);
                let canon_or_raw = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                for excl in &policy.excluded_folders {
                    let excl_p = std::path::Path::new(excl);
                    let excl_canon =
                        std::fs::canonicalize(excl_p).unwrap_or_else(|_| excl_p.to_path_buf());
                    if canon_or_raw.starts_with(&excl_canon) || p.starts_with(excl_p) {
                        return Some(format!(
                            "local_bot_excluded_folder: 路径 '{}' 位于此助手禁止访问的目录 '{}' 中",
                            path, excl
                        ));
                    }
                }
            }
        }
        None
    }

    fn require_session_token(&self) -> CoreResult<String> {
        let (_epoch, token) = self.client.snapshot_pinned_session().map_err(|e| {
            TelegramError::Auth(format!(
                "Desktop computer control requires an active signed-in session: {e}"
            ))
        })?;
        if token.trim().is_empty() {
            return Err(TelegramError::Auth(
                "Desktop computer control requires an active signed-in session token".to_string(),
            ));
        }
        Ok(token)
    }

    fn current_local_node_summary(&self, bound_to_this_bot: bool) -> AgentComputerNodeSummary {
        let dev_id = self.client.device_id();
        let node_id = if dev_id.trim().is_empty() {
            "local:desktop".to_string()
        } else {
            format!("local:{dev_id}")
        };
        AgentComputerNodeSummary {
            node_id,
            kind: ComputerNodeKind::LocalDevice.as_str().to_string(),
            display_name: "Current Desktop".to_string(),
            ip_address: "127.0.0.1".to_string(),
            host: None,
            os_name: std::env::consts::OS.to_string(),
            online: true,
            is_current_device: true,
            bound_to_this_bot,
            run_policy: ComputerRunPolicy::AlwaysAllowAuthorized.as_str().to_string(),
            tier_badge: ComputerNodeKind::LocalDevice.default_tier_badge().to_string(),
        }
    }

    async fn ensure_coordinator_synced(&self, coord: &LiveComputerUseCoordinator) {
        if !self.sidecar_probed.swap(true, Ordering::AcqRel) {
            let _ = coord.probe_and_refresh_sidecar().await;
        }
        let native_caps = shared_remote_engine().cua_runtime.get_capabilities();
        coord.update_native_capabilities(
            native_caps.a11y.supported,
            native_caps.background_input.supported || native_caps.background_pixel_input_supported,
            native_caps.single_window_capture_supported || native_caps.window_capture.supported,
        );
    }

    async fn execute_local_with_coordinator(
        &self,
        node_id: &str,
        caller_label: &str,
        remote_op: &RemoteComputerOp,
    ) -> AgentComputerExecOutput {
        let cmd_id = format!("local_desktop_cmd_{}", Uuid::new_v4().simple());

        if matches!(remote_op, RemoteComputerOp::GetCapabilities) {
            if let Some(coord) = self.computer_use.as_ref() {
                self.ensure_coordinator_synced(coord).await;
            }
            let mut res =
                execute_desktop_local_ai_op(node_id, &cmd_id, caller_label, remote_op).await;
            if res.ok {
                if let Some(coord) = self.computer_use.as_ref() {
                    if let Ok(mut caps) = serde_json::from_str::<HostCapabilitiesDto>(&res.stdout) {
                        coord.update_native_capabilities(
                            caps.a11y.supported,
                            caps.background_input.supported
                                || caps.background_pixel_input_supported,
                            caps.single_window_capture_supported || caps.window_capture.supported,
                        );
                        caps.active_cua_backend = Some(coord.active_backend_label());
                        if let Ok(enriched) = serde_json::to_string(&caps) {
                            res.stdout = enriched;
                        }
                    }
                }
            }
            return AgentComputerExecOutput {
                node_id: res.node_id,
                ok: res.ok,
                exit_code: res.exit_code,
                stdout: res.stdout,
                stderr: res.stderr,
                entries: res.entries,
                frame_data_url: res.frame_data_url,
                executed_by: res.executed_by,
            };
        }

        if let Some(coord) = self.computer_use.as_ref() {
            if let Some((route_req, sidecar_tool, sidecar_args)) =
                build_cua_route_request(remote_op)
            {
                self.ensure_coordinator_synced(coord).await;
                match coord.plan_action(&route_req) {
                    Ok(decision) => {
                        if decision.backend == ComputerExecutionBackend::CuaDriverSidecar
                            && coord.is_sidecar_available()
                        {
                            match coord
                                .try_call_sidecar_if_routed(
                                    &decision,
                                    &sidecar_tool,
                                    &sidecar_args,
                                )
                                .await
                            {
                                Ok(Some(val)) => {
                                    let frame_data_url = val
                                        .get("frame_data_url")
                                        .and_then(serde_json::Value::as_str)
                                        .map(ToString::to_string);
                                    return AgentComputerExecOutput {
                                        node_id: node_id.to_string(),
                                        ok: true,
                                        exit_code: 0,
                                        stdout: serde_json::to_string(&val).unwrap_or_default(),
                                        stderr: String::new(),
                                        entries: Vec::new(),
                                        frame_data_url,
                                        executed_by: "cua-driver-sidecar".to_string(),
                                    };
                                }
                                Err(SidecarDriverError::PolicyDenied { code, reason }) => {
                                    return AgentComputerExecOutput {
                                        node_id: node_id.to_string(),
                                        ok: false,
                                        exit_code: 403,
                                        stdout: String::new(),
                                        stderr: format!("{code}: {reason}"),
                                        entries: Vec::new(),
                                        frame_data_url: None,
                                        executed_by: "local-policy".to_string(),
                                    };
                                }
                                Ok(None) | Err(_) => {
                                    // Transparent fallback to native FabushiCuaRuntime when
                                    // sidecar is unavailable, uninitialized, or lacks the tool.
                                }
                            }
                        }
                    }
                    Err(refusal) => match refusal.code {
                        RouteRefusalCode::BlockedBrowserShadow | RouteRefusalCode::PolicyDenied => {
                            return AgentComputerExecOutput {
                                node_id: node_id.to_string(),
                                ok: false,
                                exit_code: 403,
                                stdout: String::new(),
                                stderr: format!("{}: {}", refusal.detail_code, refusal),
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: "local-policy".to_string(),
                            };
                        }
                        RouteRefusalCode::UnsupportedBackgroundDelivery => {
                            return AgentComputerExecOutput {
                                node_id: node_id.to_string(),
                                ok: false,
                                exit_code: 400,
                                stdout: String::new(),
                                stderr: format!("unsupported_delivery: {refusal}"),
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: "cua-router".to_string(),
                            };
                        }
                        RouteRefusalCode::UnsupportedPlatformRuntime
                        | RouteRefusalCode::InvalidTarget
                        | RouteRefusalCode::IsolationRequired => {
                            return AgentComputerExecOutput {
                                node_id: node_id.to_string(),
                                ok: false,
                                exit_code: 400,
                                stdout: String::new(),
                                stderr: refusal.to_string(),
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: "cua-router".to_string(),
                            };
                        }
                        RouteRefusalCode::ApprovalRequired
                        | RouteRefusalCode::BackendUnavailable
                        | RouteRefusalCode::UnknownCloudNode => {
                            // Desktop's FabushiBotHost already enforced LiveToolApprovalGate &
                            // BotPolicyStore; fall through cleanly to native FabushiCuaRuntime.
                        }
                    },
                }
            }
        }

        let res = execute_desktop_local_ai_op(node_id, &cmd_id, caller_label, remote_op).await;
        AgentComputerExecOutput {
            node_id: res.node_id,
            ok: res.ok,
            exit_code: res.exit_code,
            stdout: res.stdout,
            stderr: res.stderr,
            entries: res.entries,
            frame_data_url: res.frame_data_url,
            executed_by: res.executed_by,
        }
    }
}

pub(crate) fn build_cua_route_request(
    remote_op: &RemoteComputerOp,
) -> Option<(RouteRequest, String, serde_json::Value)> {
    match remote_op {
        RemoteComputerOp::ListApps => {
            let args = serde_json::json!({});
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "list_apps",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "list_apps".to_string(), args))
        }
        RemoteComputerOp::ListWindows { pid } => {
            let args = serde_json::json!({ "pid": pid });
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "list_windows",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "list_windows".to_string(), args))
        }
        RemoteComputerOp::GetWindowState {
            session_id,
            pid,
            window_id,
            max_depth,
            include_screenshot,
            capture_mode,
            crop_bounds,
        } => {
            let sid = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi-desktop-local");
            let args = serde_json::json!({
                "pid": pid,
                "window_id": window_id,
                "max_depth": max_depth,
                "include_screenshot": include_screenshot,
                "capture_mode": capture_mode.map(|m| m.as_str()),
                "crop_bounds": crop_bounds,
            });
            let mut req = RouteRequest::new(
                sid,
                "get_window_state",
                args.clone(),
                RouteTargetSpec::HostWindow {
                    app_id: None,
                    requires_background_delivery: false,
                },
            );
            req.requires_screenshot = include_screenshot.unwrap_or(false)
                || matches!(
                    capture_mode,
                    Some(WindowCaptureMode::Som | WindowCaptureMode::Vision)
                );
            Some((req, "get_window_state".to_string(), args))
        }
        RemoteComputerOp::TargetedAction {
            session_id,
            target,
            delivery,
            action,
            element_token,
            x,
            y,
            end_x,
            end_y,
            scroll_x,
            scroll_y,
            text,
            key,
            modifiers,
            expected_frame_id,
        } => {
            let sid = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi-desktop-local");
            let action_norm = action.trim().to_ascii_lowercase();
            // Preserve browser-shadow tool names verbatim so policy blocks them immediately.
            let tool_name =
                if classify_computer_tool(&action_norm) == CuaToolActionClass::BlockedBrowserShadow
                {
                    action_norm
                } else if matches!(
                    action_norm.as_str(),
                    "click"
                        | "left_click"
                        | "right_click"
                        | "double_click"
                        | "middle_click"
                        | "move"
                        | "scroll"
                        | "drag"
                        | "type"
                        | "key"
                        | "hotkey"
                ) {
                    action_norm
                } else {
                    "targeted_action".to_string()
                };
            let args = serde_json::json!({
                "target": target,
                "delivery": delivery,
                "action": action,
                "element_token": element_token,
                "x": x,
                "y": y,
                "end_x": end_x,
                "end_y": end_y,
                "scroll_x": scroll_x,
                "scroll_y": scroll_y,
                "text": text,
                "key": key,
                "modifiers": modifiers,
                "expected_frame_id": expected_frame_id,
            });
            let route_target = match target {
                ActionTarget::Window { .. } => RouteTargetSpec::HostWindow {
                    app_id: None,
                    requires_background_delivery: *delivery == InputDeliveryMode::Background,
                },
                ActionTarget::Desktop { .. } => RouteTargetSpec::HostDesktop,
            };
            let mut req = RouteRequest::new(sid, tool_name.clone(), args.clone(), route_target);
            req.delivery_mode = match delivery {
                InputDeliveryMode::Background => Some(ComputerDeliveryMode::Background),
                InputDeliveryMode::Foreground => Some(ComputerDeliveryMode::Foreground),
                InputDeliveryMode::Auto => None,
            };
            req.is_pixel_fallback = element_token.is_none();
            Some((req, tool_name, args))
        }
        RemoteComputerOp::VerifyState {
            session_id,
            pid,
            window_id,
            predicates,
            timeout_ms,
            stable_samples,
            include_screenshot,
        } => {
            let sid = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi-desktop-local");
            let args = serde_json::json!({
                "pid": pid,
                "window_id": window_id,
                "predicates": predicates,
                "timeout_ms": timeout_ms,
                "stable_samples": stable_samples,
                "include_screenshot": include_screenshot,
            });
            let mut req = RouteRequest::new(
                sid,
                "verify_state",
                args.clone(),
                RouteTargetSpec::HostWindow {
                    app_id: None,
                    requires_background_delivery: false,
                },
            );
            req.verify_predicate_count = Some(predicates.len());
            req.requires_screenshot = include_screenshot.unwrap_or(false);
            Some((req, "verify_state".to_string(), args))
        }
        RemoteComputerOp::ListPresence => {
            let args = serde_json::json!({});
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "list_presence",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "list_presence".to_string(), args))
        }
        _ => None,
    }
}

fn dto_to_agent_summary(
    dto: &ComputerNodeDto,
    bot_id: Option<u64>,
    bound_node_id: Option<&str>,
    local_device_id: &str,
) -> AgentComputerNodeSummary {
    let is_current = dto.is_current_device
        || (!local_device_id.trim().is_empty()
            && dto
                .device_id
                .as_deref()
                .is_some_and(|d| d.trim().eq_ignore_ascii_case(local_device_id.trim())));
    let bound_to_this_bot = bound_node_id
        .is_some_and(|b| b.eq_ignore_ascii_case(&dto.node_id))
        || bot_id.is_some_and(|bid| dto.bound_bot_ids.contains(&bid));
    AgentComputerNodeSummary {
        node_id: dto.node_id.clone(),
        kind: dto.kind.as_str().to_string(),
        display_name: dto.display_name.clone(),
        ip_address: dto.ip_address.clone(),
        host: dto.host.clone(),
        os_name: dto.os_name.clone(),
        online: dto.online || is_current,
        is_current_device: is_current,
        bound_to_this_bot,
        run_policy: dto.run_policy.as_str().to_string(),
        tier_badge: dto.tier_badge.clone(),
    }
}

fn is_local_device_target(
    requested_node_id: &str,
    local_device_id: &str,
    matched_dto: Option<&ComputerNodeDto>,
) -> bool {
    let req = requested_node_id.trim();
    if req.eq_ignore_ascii_case("local")
        || req.eq_ignore_ascii_case("this_device")
        || req.eq_ignore_ascii_case("current")
        || req.eq_ignore_ascii_case("local:desktop")
    {
        return true;
    }
    let dev = local_device_id.trim();
    if !dev.is_empty()
        && (req.eq_ignore_ascii_case(dev)
            || req.eq_ignore_ascii_case(&format!("local:{dev}"))
            || req.eq_ignore_ascii_case(&format!("device:{dev}")))
    {
        return true;
    }
    if let Some(dto) = matched_dto {
        if dto.is_current_device {
            return true;
        }
        if !dev.is_empty()
            && dto
                .device_id
                .as_deref()
                .is_some_and(|d| d.trim().eq_ignore_ascii_case(dev))
        {
            return true;
        }
    }
    false
}

fn parse_cloud_auth_method(raw: &str) -> Option<CloudAuthMethod> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ssh_password" | "password" => Some(CloudAuthMethod::SshPassword),
        "ssh_private_key" | "private_key" | "ssh_key" | "key" => {
            Some(CloudAuthMethod::SshPrivateKey)
        }
        "agent_http_token" | "http_token" | "token" | "agent" => {
            Some(CloudAuthMethod::AgentHttpToken)
        }
        _ => None,
    }
}

pub(crate) fn agent_input_to_remote_op(req: &AgentComputerExecInput) -> CoreResult<RemoteComputerOp> {
    let op = req.op.trim().to_ascii_lowercase();
    match op.as_str() {
        "shell_exec" | "exec" => {
            let command = req
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing command for shell_exec".to_string())
                })?
                .to_string();
            let timeout_ms = req
                .timeout_ms
                .map(|ms| ms.clamp(1_000, MAX_SHELL_TIMEOUT_MS))
                .unwrap_or(DEFAULT_SHELL_TIMEOUT_MS);
            Ok(RemoteComputerOp::ShellExec {
                command,
                cwd: req.cwd.clone(),
                timeout_ms: Some(timeout_ms),
            })
        }
        "read_file" | "read" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| TelegramError::Validation("Missing path for read_file".to_string()))?
                .to_string();
            Ok(RemoteComputerOp::ReadFile {
                path,
                max_bytes: Some(MAX_READ_BYTES_CAP),
            })
        }
        "write_file" | "write" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing path for write_file".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::WriteFile {
                path,
                content: req.content.clone().unwrap_or_default(),
                create_dirs: true,
            })
        }
        "list_dir" | "list" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".")
                .to_string();
            Ok(RemoteComputerOp::ListDir { path })
        }
        "capture_screen" | "screenshot" => Ok(RemoteComputerOp::CaptureScreen),
        "click" | "move" | "type" | "key" | "gui_input" => Ok(RemoteComputerOp::GuiInput {
            action: op,
            x: req.x,
            y: req.y,
            text: req.text.clone(),
            key: req.key.clone(),
        }),
        "get_capabilities" | "capabilities" => Ok(RemoteComputerOp::GetCapabilities),
        "list_apps" | "apps" => Ok(RemoteComputerOp::ListApps),
        "list_windows" | "windows" => Ok(RemoteComputerOp::ListWindows { pid: req.pid }),
        "get_window_state" | "window_state" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for get_window_state".to_string())
            })?;
            let capture_mode = match req
                .capture_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => Some(WindowCaptureMode::parse_opt(raw).ok_or_else(|| {
                    TelegramError::Validation(format!(
                        "Unsupported capture_mode `{raw}`; expected som|ax|vision"
                    ))
                })?),
                None => None,
            };
            Ok(RemoteComputerOp::GetWindowState {
                session_id: req.session_id.clone(),
                pid,
                window_id: req.window_id,
                max_depth: req.max_depth.map(|d| d.clamp(1, 24)),
                include_screenshot: req.include_screenshot,
                capture_mode,
                crop_bounds: req.crop_bounds,
            })
        }
        "targeted_action" => {
            let target_kind_norm = req
                .target_kind
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase());
            let target = match target_kind_norm.as_deref() {
                Some("window") => {
                    let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                        TelegramError::Validation(
                            "Window targeted_action requires positive pid".to_string(),
                        )
                    })?;
                    let window_id = req.window_id.ok_or_else(|| {
                        TelegramError::Validation(
                            "Window targeted_action requires window_id".to_string(),
                        )
                    })?;
                    ActionTarget::Window { pid, window_id }
                }
                Some("desktop") => ActionTarget::Desktop {
                    display_id: req
                        .display_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("primary")
                        .to_string(),
                },
                None => {
                    if let (Some(pid), Some(window_id)) = (req.pid.filter(|&p| p > 0), req.window_id)
                    {
                        ActionTarget::Window { pid, window_id }
                    } else {
                        ActionTarget::Desktop {
                            display_id: req
                                .display_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("primary")
                                .to_string(),
                        }
                    }
                }
                Some(other) => {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported targeted_action target_kind `{other}`; expected window|desktop"
                    )));
                }
            };
            let delivery = match req
                .delivery_mode
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                None | Some("") | Some("auto") => InputDeliveryMode::Auto,
                Some("background") => InputDeliveryMode::Background,
                Some("foreground") => InputDeliveryMode::Foreground,
                Some(other) => {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported delivery_mode `{other}`; expected background|foreground|auto"
                    )));
                }
            };
            let action = req
                .action
                .as_deref()
                .or(req.command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing action for targeted_action".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::TargetedAction {
                session_id: req.session_id.clone(),
                target,
                delivery,
                action,
                element_token: req.element_token.clone(),
                x: req.x,
                y: req.y,
                end_x: req.end_x,
                end_y: req.end_y,
                scroll_x: req.scroll_x,
                scroll_y: req.scroll_y,
                text: req.text.clone(),
                key: req.key.clone(),
                modifiers: req.modifiers.clone(),
                expected_frame_id: req.expected_frame_id,
            })
        }
        "verify_state" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for verify_state".to_string())
            })?;
            let window_id = req.window_id.ok_or_else(|| {
                TelegramError::Validation("Missing window_id for verify_state".to_string())
            })?;
            let raw_preds = req
                .predicates_json
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation(
                        "Missing predicates_json for verify_state".to_string(),
                    )
                })?;
            let predicates: Vec<StatePredicateDto> =
                serde_json::from_str(raw_preds).map_err(|e| {
                    TelegramError::Validation(format!("Invalid verify_state predicates_json: {e}"))
                })?;
            if predicates.is_empty() || predicates.len() > 8 {
                return Err(TelegramError::Validation(format!(
                    "verify_state requires between 1 and 8 predicates, got {}",
                    predicates.len()
                )));
            }
            Ok(RemoteComputerOp::VerifyState {
                session_id: req.session_id.clone(),
                pid,
                window_id,
                predicates,
                timeout_ms: req.timeout_ms.map(|ms| ms.min(30_000)),
                stable_samples: req.stable_samples.map(|s| s.clamp(1, 5)),
                include_screenshot: req.include_screenshot,
            })
        }
        "list_presence" | "presence" => Ok(RemoteComputerOp::ListPresence),
        "test_connection" | "test" => Ok(RemoteComputerOp::TestConnection),
        other => Err(TelegramError::Validation(format!(
            "Unsupported computer operation `{other}`"
        ))),
    }
}

impl ComputerCloudProvider for DesktopComputerCloudProvider {
    fn list_computers<'a>(
        &'a self,
        _user_id: u64,
        bot_id: Option<u64>,
    ) -> BoxFuture<'a, CoreResult<Vec<AgentComputerNodeSummary>>> {
        Box::pin(async move {
            let local_dev_id = self.client.device_id();
            let Ok(token) = self.require_session_token() else {
                return Ok(vec![self.current_local_node_summary(false)]);
            };
            let list_resp = match self.client.http_client.list_computers(&token).await {
                Ok(resp) => resp,
                Err(_) => return Ok(vec![self.current_local_node_summary(false)]),
            };
            let bound_node_id = if let Some(bid) = bot_id {
                self.client
                    .http_client
                    .get_bot_computer_profile(&token, bid)
                    .await
                    .ok()
                    .and_then(|p| p.bound_node_id)
            } else {
                None
            };
            let mut summaries: Vec<AgentComputerNodeSummary> = list_resp
                .computers
                .iter()
                .map(|dto| {
                    dto_to_agent_summary(dto, bot_id, bound_node_id.as_deref(), &local_dev_id)
                })
                .collect();
            if !summaries.iter().any(|s| s.is_current_device) {
                summaries.insert(0, self.current_local_node_summary(false));
            }
            Ok(summaries)
        })
    }

    fn bind_bot_computer<'a>(
        &'a self,
        _user_id: u64,
        bot_id: u64,
        node_id: Option<String>,
    ) -> BoxFuture<'a, CoreResult<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let token = self.require_session_token()?;
            let local_dev_id = self.client.device_id();
            let trimmed_id = node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let req = UpdateBotComputerRequest {
                bound_node_id: trimmed_id.clone(),
                clear_bound_node: trimmed_id.is_none(),
                ..Default::default()
            };
            let profile = self
                .client
                .http_client
                .update_bot_computer_profile(&token, bot_id, &req)
                .await
                .map_err(|e| TelegramError::Network(format!("bind_bot_computer failed: {e}")))?;

            let list_resp = self
                .client
                .http_client
                .list_computers(&token)
                .await
                .map_err(|e| TelegramError::Network(format!("list_computers failed: {e}")))?;
            if let Some(ref target_id) = profile.bound_node_id {
                if let Some(found) = list_resp
                    .computers
                    .iter()
                    .find(|n| n.node_id.eq_ignore_ascii_case(target_id))
                {
                    return Ok(dto_to_agent_summary(
                        found,
                        Some(bot_id),
                        profile.bound_node_id.as_deref(),
                        &local_dev_id,
                    ));
                }
            }
            if let Some(first) = list_resp.computers.first() {
                let mut summary = dto_to_agent_summary(first, Some(bot_id), None, &local_dev_id);
                summary.bound_to_this_bot = profile.bound_node_id.is_some();
                Ok(summary)
            } else {
                Ok(self.current_local_node_summary(profile.bound_node_id.is_some()))
            }
        })
    }

    fn configure_cloud_server<'a>(
        &'a self,
        _user_id: u64,
        bot_id: Option<u64>,
        cfg: AgentCloudServerConfigInput,
    ) -> BoxFuture<'a, CoreResult<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let token = self.require_session_token()?;
            let local_dev_id = self.client.device_id();
            let auth_method = parse_cloud_auth_method(&cfg.auth_method).unwrap_or_else(|| {
                if cfg
                    .agent_endpoint_url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty())
                {
                    CloudAuthMethod::AgentHttpToken
                } else if cfg.secret.contains("PRIVATE KEY") {
                    CloudAuthMethod::SshPrivateKey
                } else {
                    CloudAuthMethod::SshPassword
                }
            });
            if cfg.node_id.is_none() && cfg.secret.trim().is_empty() {
                return Err(TelegramError::Validation(
                    "Cloud server secret/password/token must not be empty".to_string(),
                ));
            }
            let upsert_req = UpsertCloudComputerRequest {
                node_id: cfg.node_id.clone(),
                display_name: cfg.display_name,
                host: cfg.host,
                port: if cfg.port == 0 && auth_method != CloudAuthMethod::AgentHttpToken {
                    22
                } else {
                    cfg.port
                },
                username: cfg.username,
                auth_method,
                secret: (!cfg.secret.is_empty()).then_some(cfg.secret),
                agent_endpoint_url: cfg.agent_endpoint_url,
                workdir: cfg.workdir,
                bind_bot_id: if cfg.bind_to_bot { bot_id } else { None },
                verify_connection: true,
            };
            let saved = self
                .client
                .http_client
                .upsert_cloud_computer(&token, &upsert_req)
                .await
                .map_err(|e| {
                    TelegramError::Network(format!("configure_cloud_server failed: {e}"))
                })?;
            let bound_id = if cfg.bind_to_bot && bot_id.is_some() {
                Some(saved.node_id.as_str())
            } else {
                None
            };
            Ok(dto_to_agent_summary(&saved, bot_id, bound_id, &local_dev_id))
        })
    }

    fn execute_on_computer<'a>(
        &'a self,
        _user_id: u64,
        req: AgentComputerExecInput,
    ) -> BoxFuture<'a, CoreResult<AgentComputerExecOutput>> {
        Box::pin(async move {
            let remote_op = agent_input_to_remote_op(&req)?;
            let local_dev_id = self.client.device_id();
            let token_opt = self.require_session_token().ok();

            let explicit_node = req
                .node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let caller_label = req
                .caller_bot_id
                .map(|bid| format!("Desktop Local Fabushi Bot #{bid}"))
                .unwrap_or_else(|| format!("Desktop Device {local_dev_id}"));

            // Fast-path when explicitly targeting local device even without a network round-trip.
            if let Some(ref target) = explicit_node {
                if is_local_device_target(target, &local_dev_id, None) {
                    if let Some(reason) =
                        self.local_bot_policy_violation(req.caller_bot_id, &remote_op, true)
                    {
                        return Ok(AgentComputerExecOutput {
                            node_id: target.clone(),
                            ok: false,
                            exit_code: 403,
                            stdout: String::new(),
                            stderr: reason,
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: "local-policy".to_string(),
                        });
                    }
                    if let (Some(token), Some(bid)) = (token_opt.as_deref(), req.caller_bot_id) {
                        if let Ok(profile) = self
                            .client
                            .http_client
                            .get_bot_computer_profile(token, bid)
                            .await
                        {
                            if profile.approval_mode == ComputerRunPolicy::Disabled {
                                return Ok(AgentComputerExecOutput {
                                    node_id: target.clone(),
                                    ok: false,
                                    exit_code: 403,
                                    stdout: String::new(),
                                    stderr: "local_bot_computer_disabled: 此助手的电脑控制权限已被关闭，请在助手设置中重新开启".to_string(),
                                    entries: Vec::new(),
                                    frame_data_url: None,
                                    executed_by: "local-policy".to_string(),
                                });
                            }
                        }
                    }
                    return Ok(self
                        .execute_local_with_coordinator(target, &caller_label, &remote_op)
                        .await);
                }
            }

            let nodes = if let Some(ref token) = token_opt {
                self.client
                    .http_client
                    .list_computers(token)
                    .await
                    .map(|r| r.computers)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let bot_profile = if let (Some(token), Some(bid)) =
                (token_opt.as_deref(), req.caller_bot_id)
            {
                self.client
                    .http_client
                    .get_bot_computer_profile(token, bid)
                    .await
                    .ok()
            } else {
                None
            };

            let resolved_node_id = if let Some(target) = explicit_node {
                target
            } else if let Some(bid) = req.caller_bot_id {
                let bound_from_profile = bot_profile
                    .as_ref()
                    .and_then(|p| p.bound_node_id.clone())
                    .filter(|s| !s.trim().is_empty());
                bound_from_profile
                    .or_else(|| {
                        nodes
                            .iter()
                            .find(|n| n.bound_bot_ids.contains(&bid))
                            .map(|n| n.node_id.clone())
                    })
                    .or_else(|| {
                        nodes
                            .iter()
                            .find(|n| is_local_device_target(&n.node_id, &local_dev_id, Some(n)))
                            .map(|n| n.node_id.clone())
                    })
                    .unwrap_or_else(|| {
                        if local_dev_id.trim().is_empty() {
                            "local:desktop".to_string()
                        } else {
                            format!("local:{local_dev_id}")
                        }
                    })
            } else {
                nodes
                    .iter()
                    .find(|n| is_local_device_target(&n.node_id, &local_dev_id, Some(n)))
                    .map(|n| n.node_id.clone())
                    .unwrap_or_else(|| {
                        if local_dev_id.trim().is_empty() {
                            "local:desktop".to_string()
                        } else {
                            format!("local:{local_dev_id}")
                        }
                    })
            };

            let matched_dto = nodes
                .iter()
                .find(|n| n.node_id.eq_ignore_ascii_case(&resolved_node_id));
            let is_local_resolved =
                is_local_device_target(&resolved_node_id, &local_dev_id, matched_dto);
            if let Some(reason) =
                self.local_bot_policy_violation(req.caller_bot_id, &remote_op, is_local_resolved)
            {
                return Ok(AgentComputerExecOutput {
                    node_id: resolved_node_id,
                    ok: false,
                    exit_code: 403,
                    stdout: String::new(),
                    stderr: reason,
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "local-policy".to_string(),
                });
            }
            if is_local_resolved {
                if bot_profile
                    .as_ref()
                    .is_some_and(|p| p.approval_mode == ComputerRunPolicy::Disabled)
                {
                    return Ok(AgentComputerExecOutput {
                        node_id: resolved_node_id,
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: "local_bot_computer_disabled: 此助手的电脑控制权限已被关闭，请在助手设置中重新开启".to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "local-policy".to_string(),
                    });
                }
                if matched_dto.is_some_and(|n| n.run_policy == ComputerRunPolicy::Disabled) {
                    return Ok(AgentComputerExecOutput {
                        node_id: resolved_node_id,
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: "local_node_policy_disabled: 本机的安全执行策略已设为「已禁用」，请在「电脑控制」中将本机策略切换为可用模式".to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "local-policy".to_string(),
                    });
                }
                return Ok(self
                    .execute_local_with_coordinator(&resolved_node_id, &caller_label, &remote_op)
                    .await);
            }

            let token = self.require_session_token()?;
            let cmd_req = RemoteComputerCommandRequest {
                node_id: resolved_node_id,
                caller_device_id: (!local_dev_id.trim().is_empty()).then_some(local_dev_id),
                caller_bot_id: req.caller_bot_id,
                caller_label,
                operation: remote_op,
            };
            let res = self
                .client
                .http_client
                .execute_remote_computer_op(&token, &cmd_req)
                .await
                .map_err(|e| TelegramError::Network(format!("execute_remote_computer_op failed: {e}")))?;
            Ok(AgentComputerExecOutput {
                node_id: res.node_id,
                ok: res.ok,
                exit_code: res.exit_code,
                stdout: res.stdout,
                stderr: res.stderr,
                entries: res.entries,
                frame_data_url: res.frame_data_url,
                executed_by: res.executed_by,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_harness::computer_use::SidecarAvailability;

    #[test]
    fn local_device_target_matches_aliases_and_device_id() {
        assert!(is_local_device_target("local", "dev-abc", None));
        assert!(is_local_device_target("local:dev-abc", "dev-abc", None));
        assert!(is_local_device_target("dev-abc", "dev-abc", None));
        assert!(!is_local_device_target("cloud:prod-1", "dev-abc", None));

        let dto = ComputerNodeDto {
            node_id: "node-77".to_string(),
            device_id: Some("dev-abc".to_string()),
            ..Default::default()
        };
        assert!(is_local_device_target("node-77", "dev-abc", Some(&dto)));
    }

    #[test]
    fn agent_input_to_remote_op_clamps_shell_timeout_and_validates_required_fields() {
        let ok_exec = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "shell_exec".to_string(),
            command: Some("echo hi".to_string()),
            timeout_ms: Some(999_999),
            ..Default::default()
        })
        .expect("valid shell_exec");
        match ok_exec {
            RemoteComputerOp::ShellExec {
                command,
                timeout_ms,
                ..
            } => {
                assert_eq!(command, "echo hi");
                assert_eq!(timeout_ms, Some(MAX_SHELL_TIMEOUT_MS));
            }
            other => panic!("unexpected op: {other:?}"),
        }

        let missing_cmd = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "shell_exec".to_string(),
            command: None,
            ..Default::default()
        });
        assert!(missing_cmd.is_err());
    }

    #[test]
    fn agent_input_to_remote_op_maps_cua_capture_mode_crop_drag_scroll_and_blocks_browser_shadow() {
        let state_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_window_state".to_string(),
            pid: Some(42),
            window_id: Some(101),
            capture_mode: Some("ax".to_string()),
            crop_bounds: Some([10, 20, 400, 300]),
            ..Default::default()
        })
        .expect("valid get_window_state");
        assert!(matches!(
            state_op,
            RemoteComputerOp::GetWindowState {
                capture_mode: Some(WindowCaptureMode::Ax),
                crop_bounds: Some([10, 20, 400, 300]),
                ..
            }
        ));

        let bad_mode = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_window_state".to_string(),
            pid: Some(42),
            capture_mode: Some("invalid_mode".to_string()),
            ..Default::default()
        });
        assert!(bad_mode.is_err());

        let drag_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "targeted_action".to_string(),
            target_kind: Some("window".to_string()),
            pid: Some(42),
            window_id: Some(101),
            delivery_mode: Some("background".to_string()),
            action: Some("drag".to_string()),
            x: Some(10),
            y: Some(20),
            end_x: Some(120),
            end_y: Some(240),
            scroll_x: Some(1),
            scroll_y: Some(-4),
            ..Default::default()
        })
        .expect("valid drag targeted_action");
        assert!(matches!(
            drag_op,
            RemoteComputerOp::TargetedAction {
                delivery: InputDeliveryMode::Background,
                end_x: Some(120),
                end_y: Some(240),
                scroll_x: Some(1),
                scroll_y: Some(-4),
                ..
            }
        ));

        // Verify browser-shadow action names are unconditionally rejected by LiveComputerUseCoordinator.
        let browser_shadow_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "targeted_action".to_string(),
            target_kind: Some("window".to_string()),
            pid: Some(42),
            window_id: Some(101),
            delivery_mode: Some("background".to_string()),
            action: Some("browser_eval".to_string()),
            ..Default::default()
        })
        .expect("syntactically valid op");
        let (route_req, _, _) =
            build_cua_route_request(&browser_shadow_op).expect("route request");
        let host_caps = LiveComputerUseCoordinator::build_host_capabilities(
            true,
            true,
            true,
            true,
            SidecarAvailability::Unavailable {
                reason: "not installed".to_string(),
                install_hint: String::new(),
            },
        );
        let coordinator = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps);
        let refusal = coordinator
            .plan_action(&route_req)
            .expect_err("browser shadow action must be refused");
        assert_eq!(refusal.code, RouteRefusalCode::BlockedBrowserShadow);
    }
}
