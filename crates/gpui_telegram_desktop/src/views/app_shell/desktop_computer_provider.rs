//! Desktop `ComputerCloudProvider` implementation for local in-process `FabushiBotHost`.
//!
//! Enables local desktop bots to inspect/bind/configure user computers via `gpui_telegram_client`
//! while executing commands targeted at the current local desktop machine directly in-process via
//! `gpui_telegram_client::net::api_computers::execute_local_computer_op` without a cloud round-trip.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use fabushi_harness::computer_use::{
    ComputerDeliveryMode, ComputerExecutionBackend, CuaClockSample, CuaFusionPreflightDecision,
    CuaInteractionMode, CuaToolActionClass, DrawBoardItem, DrawVerb, InstantFrameSize,
    InstantPointer, LiveComputerUseCoordinator, RouteRefusalCode, RouteRequest, RouteTargetSpec,
    SidecarDriverError, classify_computer_tool, is_stop_phrase, parse_draw_color,
    sanitize_answer_insert_text,
};
use fabushi_remote_engine::draw_overlay_bridge::{NativeDrawKind, NativeDrawPrimitive};
use fabushi_remote_engine::input_arbiter::{
    ArbiterDecision, ArbiterMode, HumanInputTapStatus, start_native_human_input_tap,
    stop_native_human_input_tap,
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
    ActionTarget, AgentCursorPresenceDto, CloudAuthMethod, ComputerNodeDto, ComputerNodeKind,
    ComputerRunPolicy, ComputerWindowStreamEventKind, HostCapabilitiesDto, InputDeliveryMode,
    RemoteComputerCommandRequest, RemoteComputerOp, StatePredicateDto, UpdateBotComputerRequest,
    UpsertCloudComputerRequest, WindowCaptureMode,
};
#[cfg(test)]
use gpui_telegram_proto::computer_contracts::RichCuaAction;
use gpui_telegram_proto::remote_control_contracts::{
    CursorMotionStyle, CursorShape, StreamTargetKind, WindowStreamFrameDto, WindowStreamMode,
};
use uuid::Uuid;

const DEFAULT_SHELL_TIMEOUT_MS: u64 = 30_000;
const MAX_SHELL_TIMEOUT_MS: u64 = 120_000;
const MAX_READ_BYTES_CAP: usize = 128 * 1024;
static PROVIDER_FRAME_SEQ: AtomicU64 = AtomicU64::new(1);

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
            let mut checked_paths: Vec<&str> = Vec::new();
            match remote_op {
                RemoteComputerOp::WriteFile { path, .. }
                | RemoteComputerOp::ReadFile { path, .. }
                | RemoteComputerOp::ListDir { path } => {
                    checked_paths.push(path.as_str());
                }
                RemoteComputerOp::ClipboardWrite {
                    image_path,
                    file_path,
                    ..
                } => {
                    if let Some(p) = image_path.as_deref().filter(|s| !s.trim().is_empty()) {
                        checked_paths.push(p);
                    }
                    if let Some(p) = file_path.as_deref().filter(|s| !s.trim().is_empty()) {
                        checked_paths.push(p);
                    }
                }
                _ => {}
            }
            for path in checked_paths {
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
        req_session_id: Option<&str>,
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
                                    let out = AgentComputerExecOutput {
                                        node_id: node_id.to_string(),
                                        ok: true,
                                        exit_code: 0,
                                        stdout: serde_json::to_string(&val).unwrap_or_default(),
                                        stderr: String::new(),
                                        entries: Vec::new(),
                                        frame_data_url,
                                        executed_by: "cua-driver-sidecar".to_string(),
                                    };
                                    emit_provider_cua_events(
                                        coord,
                                        node_id,
                                        caller_label,
                                        req_session_id,
                                        remote_op,
                                        &out,
                                    );
                                    return out;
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

        let started_ms = now_unix_ms_u64() as f64;
        let res = execute_desktop_local_ai_op(node_id, &cmd_id, caller_label, remote_op).await;
        let finished_ms = now_unix_ms_u64() as f64;
        let out = AgentComputerExecOutput {
            node_id: res.node_id,
            ok: res.ok,
            exit_code: res.exit_code,
            stdout: res.stdout,
            stderr: res.stderr,
            entries: res.entries,
            frame_data_url: res.frame_data_url,
            executed_by: res.executed_by,
        };
        reconcile_local_cursor_overlay_after_op(req_session_id, remote_op, &out);
        if let Some(coord) = self.computer_use.as_ref() {
            let sid = req_session_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            coord.fusion().record_clock_sample(
                sid,
                CuaClockSample {
                    cmd_id: cmd_id.clone(),
                    turn: 1,
                    index: 0,
                    command: format!("{remote_op:?}").chars().take(64).collect(),
                    frame_seq: PROVIDER_FRAME_SEQ.load(Ordering::Relaxed),
                    frame_captured_ms: Some((started_ms - 8.0).max(0.0)),
                    frame_verified_ms: Some(started_ms),
                    request_sent_ms: Some(started_ms),
                    headers_received_ms: Some(started_ms),
                    line_start_ms: Some(started_ms),
                    line_done_ms: Some(started_ms),
                    dispatched_ms: Some(finished_ms),
                    confirm_wait_ms: None,
                    app_response_ms: Some(finished_ms),
                    app_frame_seq: None,
                    feedback_sent_ms: Some(finished_ms),
                    verdict: Some(if out.ok { "ok".to_string() } else { "err".to_string() }),
                    error: (!out.ok && !out.stderr.is_empty()).then(|| out.stderr.clone()),
                },
            );
            emit_provider_cua_events(coord, node_id, caller_label, req_session_id, remote_op, &out);
        }
        out
    }

    /// Handles CUA 3.0 local fusion ops (`computer_mode`, `computer_annotate`,
    /// `computer_instant`, `answer_insert`) directly through [`LiveComputerUseCoordinator::fusion`]
    /// and `shared_remote_engine()` while upholding strict trust boundaries (LLM callers can
    /// NEVER self-grant `drive_consent` or `vendor_disclosure`).
    async fn try_execute_local_fusion_op(
        &self,
        node_id: &str,
        req: &AgentComputerExecInput,
    ) -> Option<AgentComputerExecOutput> {
        let op = req.op.trim().to_ascii_lowercase();
        if !matches!(
            op.as_str(),
            "computer_mode" | "computer_annotate" | "computer_instant" | "answer_insert"
        ) {
            return None;
        }
        let coord = self.computer_use.as_ref()?;
        let fusion = coord.fusion();
        let sid = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        let now_ms = now_unix_ms_u64();

        match op.as_str() {
            "computer_mode" => {
                if let Some(requested_mode_raw) = req
                    .action
                    .as_deref()
                    .or(req.delivery_mode.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let Some(next_mode) = CuaInteractionMode::parse_str(requested_mode_raw) else {
                        return Some(AgentComputerExecOutput {
                            node_id: node_id.to_string(),
                            ok: false,
                            exit_code: 400,
                            stdout: String::new(),
                            stderr: format!(
                                "invalid_argument: unsupported CUA mode '{requested_mode_raw}' (expected dry-run|background|drive|guide)"
                            ),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: "fabushi-cua-fusion".to_string(),
                        });
                    };
                    // Trust boundary: LLM tool calls may NEVER self-grant drive_consent!
                    let current = fusion.mode_snapshot(sid);
                    if next_mode == CuaInteractionMode::Drive && !current.drive_consent {
                        return Some(AgentComputerExecOutput {
                            node_id: node_id.to_string(),
                            ok: false,
                            exit_code: 403,
                            stdout: String::new(),
                            stderr: "drive_consent_required: explicit host UI consent is required before entering Drive mode".to_string(),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: "fabushi-cua-fusion".to_string(),
                        });
                    }
                    match fusion.set_mode(sid, next_mode, None, None) {
                        Ok(snap) => {
                            shared_remote_engine()
                                .cua_runtime
                                .input_arbiter()
                                .set_mode(interaction_mode_to_arbiter_mode(snap.mode));
                            return Some(AgentComputerExecOutput {
                                node_id: node_id.to_string(),
                                ok: true,
                                exit_code: 0,
                                stdout: serde_json::to_string(&snap).unwrap_or_default(),
                                stderr: String::new(),
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: "fabushi-cua-fusion".to_string(),
                            });
                        }
                        Err(err) => {
                            return Some(AgentComputerExecOutput {
                                node_id: node_id.to_string(),
                                ok: false,
                                exit_code: 409,
                                stdout: String::new(),
                                stderr: err.to_string(),
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: "fabushi-cua-fusion".to_string(),
                            });
                        }
                    }
                }
                let snap = fusion.mode_snapshot(sid);
                Some(AgentComputerExecOutput {
                    node_id: node_id.to_string(),
                    ok: true,
                    exit_code: 0,
                    stdout: serde_json::to_string(&snap).unwrap_or_default(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "fabushi-cua-fusion".to_string(),
                })
            }
            "computer_annotate" => {
                let raw_line = req
                    .command
                    .as_deref()
                    .or(req.text.as_deref())
                    .map(str::trim)
                    .unwrap_or("");
                if raw_line.eq_ignore_ascii_case("clear")
                    || req
                        .action
                        .as_deref()
                        .is_some_and(|a| a.trim().eq_ignore_ascii_case("clear"))
                {
                    fusion.clear_drawings(sid);
                    let _ = shared_remote_engine().cua_runtime.clear_draw_overlay();
                    return Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::json!({ "cleared": true, "active_draw_count": 0 })
                            .to_string(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    });
                }
                match fusion.apply_draw_line(sid, raw_line, &[], now_ms) {
                    Ok(item) => {
                        sync_session_draw_overlay(coord, sid);
                        Some(AgentComputerExecOutput {
                            node_id: node_id.to_string(),
                            ok: true,
                            exit_code: 0,
                            stdout: serde_json::to_string(&item).unwrap_or_default(),
                            stderr: String::new(),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: "fabushi-cua-fusion".to_string(),
                        })
                    }
                    Err(err) => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 400,
                        stdout: String::new(),
                        stderr: format!("{}: {err}", err.error_code()),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                }
            }
            "computer_instant" => {
                let phrase = req
                    .text
                    .as_deref()
                    .or(req.command.as_deref())
                    .map(str::trim)
                    .unwrap_or("");
                if is_stop_phrase(phrase) {
                    fusion.mark_session_stopped(sid, now_ms);
                    let _ = shared_remote_engine().cua_runtime.clear_draw_overlay();
                    shared_remote_engine().engage_kill_switch();
                    return Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::json!({ "matched": true, "stopped": true }).to_string(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    });
                }
                let pointer = req.x.zip(req.y).map(|(x, y)| InstantPointer { x, y });
                let frame = InstantFrameSize {
                    width: req.width.unwrap_or(1280),
                    height: req.height.unwrap_or(800),
                };
                let Some(plan) =
                    fusion.try_instant_command(sid, phrase, std::env::consts::OS, pointer, frame, now_ms)
                else {
                    return Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::json!({ "matched": false }).to_string(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    });
                };
                let first_line = plan.command_lines.first().map(String::as_str);
                let verb = first_line.and_then(|l| l.split_whitespace().next());
                let preflight = fusion.preflight_action(
                    sid,
                    "computer_instant",
                    verb,
                    Some(phrase),
                    None,
                    pointer.map(|p| (f64::from(p.x), f64::from(p.y))),
                    None,
                    None,
                    now_ms,
                );
                match preflight {
                    CuaFusionPreflightDecision::Allow => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::json!({
                            "matched": true,
                            "summary": plan.summary,
                            "command_lines": plan.command_lines,
                            "requires_confirmation": false,
                        })
                        .to_string(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                    CuaFusionPreflightDecision::RequireConfirmation {
                        reason,
                        risk_score,
                        target_description,
                    } => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: serde_json::json!({
                            "matched": true,
                            "summary": plan.summary,
                            "requires_confirmation": true,
                            "reason": reason,
                            "risk_score": risk_score,
                            "target_description": target_description,
                        })
                        .to_string(),
                        stderr: format!("confirmation_required: {reason}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                    CuaFusionPreflightDecision::Refuse {
                        code,
                        message,
                        abort_turn,
                    } => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: serde_json::json!({
                            "matched": true,
                            "refused_code": code,
                            "abort_turn": abort_turn,
                        })
                        .to_string(),
                        stderr: format!("{code}: {message}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                }
            }
            "answer_insert" => {
                let raw = req
                    .text
                    .as_deref()
                    .or(req.content.as_deref())
                    .unwrap_or("");
                let target = match (req.pid, req.window_id) {
                    (Some(pid), Some(window_id)) if pid > 0 && window_id > 0 => {
                        ActionTarget::Window { pid, window_id }
                    }
                    _ => ActionTarget::Desktop {
                        display_id: req
                            .display_id
                            .clone()
                            .unwrap_or_else(|| "primary".to_string()),
                    },
                };
                match execute_safe_answer_insert(coord, sid, raw, target).await {
                    Ok(sanitized) => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::json!({
                            "inserted": true,
                            "chars": sanitized.chars().count(),
                        })
                        .to_string(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                    Err(reason) => Some(AgentComputerExecOutput {
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: reason,
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "fabushi-cua-fusion".to_string(),
                    }),
                }
            }
            _ => None,
        }
    }
}

fn now_unix_ms_u64() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Maps Layer-1 [`CuaInteractionMode`] to native engine [`ArbiterMode`].
pub fn interaction_mode_to_arbiter_mode(mode: CuaInteractionMode) -> ArbiterMode {
    match mode {
        CuaInteractionMode::DryRun => ArbiterMode::DryRun,
        CuaInteractionMode::Background => ArbiterMode::Background,
        CuaInteractionMode::Drive => ArbiterMode::Drive,
        CuaInteractionMode::Guide => ArbiterMode::Guide,
    }
}

/// Converts a Layer-1 [`DrawBoardItem`] into a native OS [`NativeDrawPrimitive`]
/// carrying mandatory Fabushi brand attribution (`"F"` / `"Fabushi"`).
pub fn draw_board_item_to_native_primitive(item: &DrawBoardItem) -> NativeDrawPrimitive {
    let kind = match item.spec.verb {
        DrawVerb::Box | DrawVerb::Highlight => NativeDrawKind::Box,
        DrawVerb::Circle => NativeDrawKind::Circle,
        DrawVerb::Ellipse => NativeDrawKind::Ellipse,
        DrawVerb::Line => NativeDrawKind::Line,
        DrawVerb::Arrow => NativeDrawKind::Arrow,
        DrawVerb::Stroke | DrawVerb::Pen | DrawVerb::Marker => NativeDrawKind::Stroke,
        DrawVerb::Step => NativeDrawKind::StepBadge,
        DrawVerb::Label | DrawVerb::Text => NativeDrawKind::Label,
        DrawVerb::Card => NativeDrawKind::Card,
        DrawVerb::Answer => NativeDrawKind::AnswerCard,
        DrawVerb::Erase | DrawVerb::Clear => NativeDrawKind::Box,
    };
    let rect = [
        item.bounds[0].round() as i32,
        item.bounds[1].round() as i32,
        item.bounds[2].round().max(1.0) as i32,
        item.bounds[3].round().max(1.0) as i32,
    ];
    let mut prim = NativeDrawPrimitive::new(item.item_id.clone(), kind, rect);
    prim.points = item
        .points
        .iter()
        .map(|[x, y]| [x.round() as i32, y.round() as i32])
        .collect();
    if item.spec.verb.is_card() {
        prim.body = item.spec.text.clone();
        prim.label = item.spec.options.id.clone();
    } else {
        prim.label = item.spec.text.clone();
    }
    prim.step_number = item.spec.step.and_then(|s| u8::try_from(s).ok());
    if let Some(color_str) = item.spec.options.color.as_deref() {
        if let Ok((_, rgba)) = parse_draw_color(color_str) {
            prim.color_argb = (u32::from(rgba.a) << 24)
                | (u32::from(rgba.r) << 16)
                | (u32::from(rgba.g) << 8)
                | u32::from(rgba.b);
        }
    }
    if let Some(w) = item.spec.options.width {
        prim.line_width = w as f32;
    }
    prim.straight = item.spec.options.straight;
    prim.keep = item.spec.options.keep;
    prim.sanitized()
}

/// Synchronizes all active [`DrawBoardItem`]s and the `draw_visible` flag for `session_id`
/// into `shared_remote_engine().cua_runtime.draw_overlay()`.
pub fn sync_session_draw_overlay(coord: &LiveComputerUseCoordinator, session_id: &str) {
    let now_ms = now_unix_ms_u64();
    let snap = coord.fusion().mode_snapshot(session_id);
    let items = coord.fusion().draw_items(session_id, now_ms);
    let native_items: Vec<NativeDrawPrimitive> = items
        .iter()
        .filter(|it| !matches!(it.spec.verb, DrawVerb::Erase | DrawVerb::Clear))
        .map(draw_board_item_to_native_primitive)
        .collect();
    let runtime = &shared_remote_engine().cua_runtime;
    let _ = runtime.draw_overlay().set_visible_to_capture(snap.draw_visible);
    if native_items.is_empty() {
        let _ = runtime.clear_draw_overlay();
    } else {
        let _ = runtime.apply_draw_primitives(native_items);
    }
}

/// Starts the native listen-only human-input monitor (`CGEventTap` on macOS) when explicit
/// Drive consent is active, wiring `Esc × 2` kill-switch and human pointer/key takeover back
/// into both [`CuaFusionSessionController`] and `shared_remote_engine()`.
pub fn activate_drive_human_input_tap(
    coord: Arc<LiveComputerUseCoordinator>,
    session_id: String,
    on_human_yield: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> HumanInputTapStatus {
    let runtime = Arc::clone(&shared_remote_engine().cua_runtime);
    let arbiter = Arc::clone(runtime.input_arbiter());
    arbiter.set_mode(ArbiterMode::Drive);
    start_native_human_input_tap(
        arbiter,
        Arc::new(move |decision| match decision {
            ArbiterDecision::ClearOverlayAndSpeech => {
                coord.fusion().clear_drawings(&session_id);
                let _ = runtime.clear_draw_overlay();
                runtime.cursor_overlay().hide();
            }
            ArbiterDecision::YieldToHuman { reason, .. } => {
                coord
                    .fusion()
                    .mark_session_stopped(&session_id, now_unix_ms_u64());
                runtime.release_dangling_held_inputs();
                runtime.cursor_overlay().hide();
                let _ = runtime.control_hub().preempt_by_human_input(&reason);
                shared_remote_engine().set_local_ai_control_enabled(false);
                if let Some(cb) = on_human_yield.as_ref() {
                    cb(reason);
                }
            }
            ArbiterDecision::KillAll { reason } => {
                let _ = coord.fusion().revoke_drive_consent(&session_id);
                coord.fusion().clear_drawings(&session_id);
                coord
                    .fusion()
                    .mark_session_stopped(&session_id, now_unix_ms_u64());
                runtime.release_dangling_held_inputs();
                let _ = runtime.clear_draw_overlay();
                runtime.cursor_overlay().hide();
                shared_remote_engine().engage_kill_switch();
                stop_native_human_input_tap();
                if let Some(cb) = on_human_yield.as_ref() {
                    cb(reason);
                }
            }
            ArbiterDecision::IgnoredSelfEvent | ArbiterDecision::PassThrough => {}
        }),
    )
}

/// Immediately revokes Drive consent, reverts mode -> `DryRun`, stops the listen-only tap,
/// and disarms local AI control.
pub fn deactivate_drive_human_input_tap(coord: &LiveComputerUseCoordinator, session_id: &str) {
    let _ = coord.fusion().revoke_drive_consent(session_id);
    coord
        .fusion()
        .mark_session_stopped(session_id, now_unix_ms_u64());
    let runtime = &shared_remote_engine().cua_runtime;
    runtime.input_arbiter().set_mode(ArbiterMode::DryRun);
    runtime.release_dangling_held_inputs();
    stop_native_human_input_tap();
}

/// Sanitizes an Answer Card's text (`Cc`/`Cf` controls + links stripped), runs it through
/// Layer-1 [`CuaFusionSessionController::preflight_action`], and inserts it into the focused
/// target field only when policy allows.
pub async fn execute_safe_answer_insert(
    coord: &LiveComputerUseCoordinator,
    session_id: &str,
    raw_markdown: &str,
    target: ActionTarget,
) -> Result<String, String> {
    let stripped = fabushi_harness::computer_use::strip_links(raw_markdown);
    let Some(sanitized) = sanitize_answer_insert_text(
        &stripped,
        fabushi_harness::computer_use::MAX_LINE_TYPE_CHARS,
    ) else {
        return Err("answer_insert_empty: nothing printable left after sanitization".to_string());
    };
    let decision = coord.fusion().preflight_action(
        session_id,
        "computer_use",
        Some("type"),
        Some(&sanitized),
        None,
        None,
        Some("answer_card_insert"),
        None,
        now_unix_ms_u64(),
    );
    match decision {
        CuaFusionPreflightDecision::Allow => {}
        CuaFusionPreflightDecision::RequireConfirmation { reason, .. } => {
            return Err(format!("confirmation_required: {reason}"));
        }
        CuaFusionPreflightDecision::Refuse { code, message, .. } => {
            return Err(format!("{code}: {message}"));
        }
    }
    let delivery = match coord.fusion().mode_snapshot(session_id).mode {
        CuaInteractionMode::Drive => InputDeliveryMode::Foreground,
        CuaInteractionMode::Background => InputDeliveryMode::Background,
        CuaInteractionMode::DryRun => return Ok(sanitized),
        CuaInteractionMode::Guide => {
            return Err("guide_mode_read_only: Guide mode never inserts text".to_string());
        }
    };
    let op = RemoteComputerOp::TargetedAction {
        session_id: Some(session_id.to_string()),
        target,
        delivery,
        action: "type".to_string(),
        element_token: None,
        x: None,
        y: None,
        end_x: None,
        end_y: None,
        scroll_x: None,
        scroll_y: None,
        text: Some(sanitized.clone()),
        key: None,
        modifiers: Vec::new(),
        expected_frame_id: None,
        som_id: None,
        capture_id: None,
        coord_space: None,
        include_post_screenshot: Some(false),
        rich_action: None,
    };
    let cmd_id = format!("answer_insert_{}", Uuid::new_v4().simple());
    let res = execute_desktop_local_ai_op("local:desktop", &cmd_id, "Fabushi Answer Insert", &op)
        .await;
    if res.ok {
        Ok(sanitized)
    } else {
        Err(res.stderr)
    }
}

/// Immediately clears stale local agent cursor overlay/presence whenever a local CUA operation
/// fails/is preempted OR finishes with `focus_restored == true` (meaning focus snapped back to
/// Fabushi so the native floating cursor must never linger over Fabushi's window/titlebar).
fn reconcile_local_cursor_overlay_after_op(
    req_session_id: Option<&str>,
    remote_op: &RemoteComputerOp,
    output: &AgentComputerExecOutput,
) {
    let is_cua_gui_op = matches!(
        remote_op,
        RemoteComputerOp::TargetedAction { .. }
            | RemoteComputerOp::GuiInput { .. }
            | RemoteComputerOp::MouseAction { .. }
            | RemoteComputerOp::KeyboardAction { .. }
            | RemoteComputerOp::InvokeMenu { .. }
            | RemoteComputerOp::WindowManage { .. }
    );
    if !is_cua_gui_op {
        return;
    }

    let engine = shared_remote_engine();
    if !output.ok {
        if let Some(sid) = req_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| extract_op_session_id(remote_op))
        {
            engine.cua_runtime.presence().leave(sid);
        }
        engine.cua_runtime.cursor_overlay().hide();
        return;
    }

    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output.stdout) {
        let focus_restored = parsed
            .get("focus_restored")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if focus_restored {
            engine.cua_runtime.cursor_overlay().hide();
        }
    }
}

fn parse_data_url_frame(data_url: &str) -> Option<(String, String)> {
    let trimmed = data_url.trim();
    let rest = trimmed.strip_prefix("data:image/")?;
    let (meta, payload) = rest.split_once(',')?;
    let codec = meta
        .split(';')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("jpeg")
        .to_ascii_lowercase();
    let payload_clean = payload.trim();
    if payload_clean.is_empty() {
        return None;
    }
    Some((codec, payload_clean.to_string()))
}

fn infer_cursor_shape_for_action(action: &str) -> CursorShape {
    let norm = action.trim().to_ascii_lowercase();
    match norm.as_str() {
        "type" | "type_string" | "set_value" | "focus_and_type" => CursorShape::IBeam,
        "drag" | "mouse_drag" | "parallel_mouse_drag" | "mouse_down" => CursorShape::Grabbing,
        "move" | "move_cursor" => CursorShape::Arrow,
        "wait" => CursorShape::Wait,
        _ => CursorShape::Pointer,
    }
}

fn format_provider_key_combo_chip(key: Option<&str>, modifiers: &[String]) -> Option<String> {
    let k = key.map(str::trim).filter(|s| !s.is_empty())?;
    if modifiers.is_empty() {
        return Some(k.to_string());
    }
    let mut parts: Vec<String> = modifiers
        .iter()
        .map(|m| match m.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" => "⌘".to_string(),
            "ctrl" | "control" => "⌃".to_string(),
            "alt" | "option" => "⌥".to_string(),
            "shift" => "⇧".to_string(),
            other => other.to_uppercase(),
        })
        .collect();
    parts.push(k.to_uppercase());
    Some(parts.join(""))
}

fn extract_op_session_id(remote_op: &RemoteComputerOp) -> Option<&str> {
    match remote_op {
        RemoteComputerOp::GetWindowState { session_id, .. }
        | RemoteComputerOp::TargetedAction { session_id, .. }
        | RemoteComputerOp::VerifyState { session_id, .. }
        | RemoteComputerOp::InvokeMenu { session_id, .. }
        | RemoteComputerOp::WindowManage { session_id, .. } => {
            session_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        }
        _ => None,
    }
}

/// Returns `true` when `coord` currently has an open (unclosed) stream managed by an upstream
/// caller (such as `tools_agentic.rs` with a real Hermes `session_id` and `bound_chat_id`).
fn has_active_managed_coordinator_stream(coord: &LiveComputerUseCoordinator) -> bool {
    let mut open_sessions = std::collections::HashSet::<String>::new();
    for ev in coord.stream_event_bus().recent_events() {
        if ev.session_id.trim().is_empty() || ev.session_id == "fabushi-desktop-local" {
            continue;
        }
        match ev.kind {
            ComputerWindowStreamEventKind::StreamOpened { .. } => {
                open_sessions.insert(ev.session_id);
            }
            ComputerWindowStreamEventKind::StreamClosed { .. } => {
                open_sessions.remove(&ev.session_id);
            }
            _ => {}
        }
    }
    !open_sessions.is_empty()
}

fn resolve_stream_window_or_desktop(
    pid: u32,
    requested_wid: Option<u64>,
    resolved_wid: Option<u64>,
    app_name: String,
    title: String,
) -> StreamTargetKind {
    let effective_wid = requested_wid
        .filter(|&w| w > 0)
        .or_else(|| resolved_wid.filter(|&w| w > 0));
    match effective_wid {
        Some(window_id) if pid > 0 => StreamTargetKind::Window {
            pid,
            window_id,
            app_name,
            title,
        },
        _ => StreamTargetKind::Desktop { display_id: None },
    }
}

fn extract_real_target_bounds(stdout_json: Option<&serde_json::Value>) -> Option<[i32; 4]> {
    let val = stdout_json?;
    for key in ["bounds", "logical_bounds", "window_bounds"] {
        if let Some(arr) = val
            .get(key)
            .or_else(|| val.get("window").and_then(|w| w.get(key)))
            .and_then(serde_json::Value::as_array)
        {
            if arr.len() == 4 {
                let x = arr[0].as_i64()? as i32;
                let y = arr[1].as_i64()? as i32;
                let w = arr[2].as_i64()? as i32;
                let h = arr[3].as_i64()? as i32;
                if w > 0 && h > 0 {
                    return Some([x, y, w, h]);
                }
            }
        }
    }
    let lw = val
        .get("logical_width")
        .or_else(|| val.get("image_width"))
        .or_else(|| val.get("width"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0) as i32;
    let lh = val
        .get("logical_height")
        .or_else(|| val.get("image_height"))
        .or_else(|| val.get("height"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0) as i32;
    (lw > 0 && lh > 0).then_some([0, 0, lw, lh])
}

#[allow(clippy::too_many_arguments)]
fn build_real_cursor_presence(
    session_id: &str,
    caller_label: &str,
    action: &str,
    x: Option<i32>,
    y: Option<i32>,
    bounds: Option<[i32; 4]>,
    is_window: bool,
    key: Option<&str>,
    modifiers: &[String],
    delivery_chip: &str,
    target_chip: Option<String>,
    now_ms: i64,
) -> Option<AgentCursorPresenceDto> {
    let (px, py, [bx, by, bw, bh]) = (x?, y?, bounds?);
    if bw <= 0 || bh <= 0 {
        return None;
    }
    let nx = ((px - bx) as f32 / bw as f32).clamp(0.0, 1.0);
    let ny = ((py - by) as f32 / bh as f32).clamp(0.0, 1.0);
    let shape = infer_cursor_shape_for_action(action);
    Some(AgentCursorPresenceDto {
        session_id: session_id.to_string(),
        label: caller_label.to_string(),
        x: px,
        y: py,
        nx,
        ny,
        shape: shape.as_str().to_string(),
        badge: Some("Fabushi".to_string()),
        active_action: Some(action.to_string()),
        is_human: false,
        updated_at_ms: now_ms,
        cursor_shape: Some(shape),
        motion_style: Some(CursorMotionStyle::SignatureArc),
        key_combo_chip: format_provider_key_combo_chip(key, modifiers),
        delivery_chip: Some(delivery_chip.to_string()),
        target_chip,
        target_window_bounds: is_window.then_some([bx, by, bw, bh]),
    })
}

/// Fallback local CUA coordinator emitter for direct/non-agentic provider invocations (where
/// `tools_agentic.rs` has not attached an explicit `session_id` with a true `bound_chat_id`).
///
/// Safety guarantees:
/// 1. Never opens a duplicate `"fabushi-desktop-local"` stream when `req_session_id` / op
///    `session_id` is already managed by `tools_agentic.rs` or another managed stream is active.
/// 2. Always resolves `window_id` from `stdout_json["window_id"]` and falls back to
///    `StreamTargetKind::Desktop` whenever `window_id == 0` (never emitting `CGWindowID 0`).
/// 3. Never emits fabricated `(0.5, 0.5)` cursors — only emits `AgentCursorMoved` when real
///    `(x, y)` coordinates and positive logical bounds exist.
pub(crate) fn emit_provider_cua_events(
    coord: &LiveComputerUseCoordinator,
    node_id: &str,
    caller_label: &str,
    req_session_id: Option<&str>,
    remote_op: &RemoteComputerOp,
    output: &AgentComputerExecOutput,
) {
    let explicit_sid = req_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| extract_op_session_id(remote_op));
    // When an explicit session_id is present (e.g. Hermes `local_chat_*` from `tools_agentic.rs`),
    // the caller already owns emitting `StreamOpened` / `AgentCursorMoved` / `FrameUpdated` with
    // the authoritative `bound_chat_id`. Never open a second conflicting `bound_chat_id: None`
    // stream or duplicate PiP window.
    if explicit_sid.is_some_and(|sid| sid != "fabushi-desktop-local") {
        return;
    }
    if has_active_managed_coordinator_stream(coord) {
        return;
    }

    let stdout_json = serde_json::from_str::<serde_json::Value>(&output.stdout).ok();
    let app_name_from_out = stdout_json
        .as_ref()
        .and_then(|v| v.get("app_name").and_then(serde_json::Value::as_str))
        .unwrap_or("")
        .to_string();
    let title_from_out = stdout_json
        .as_ref()
        .and_then(|v| {
            v.get("window_title")
                .or_else(|| v.get("title"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("")
        .to_string();
    let resolved_wid_from_out = stdout_json
        .as_ref()
        .and_then(|v| {
            v.get("window_id")
                .or_else(|| v.get("window").and_then(|w| w.get("window_id")))
                .and_then(serde_json::Value::as_u64)
        })
        .filter(|&w| w > 0);
    let real_bounds = extract_real_target_bounds(stdout_json.as_ref());
    let frame_w = stdout_json
        .as_ref()
        .and_then(|v| {
            v.get("image_width")
                .or_else(|| v.get("width"))
                .and_then(serde_json::Value::as_u64)
        })
        .unwrap_or(0) as u32;
    let frame_h = stdout_json
        .as_ref()
        .and_then(|v| {
            v.get("image_height")
                .or_else(|| v.get("height"))
                .and_then(serde_json::Value::as_u64)
        })
        .unwrap_or(0) as u32;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let session_id = "fabushi-desktop-local".to_string();
    let (target, cursor_opt): (StreamTargetKind, Option<AgentCursorPresenceDto>) = match remote_op {
        RemoteComputerOp::GetWindowState { pid, window_id, .. } => (
            resolve_stream_window_or_desktop(
                *pid,
                *window_id,
                resolved_wid_from_out,
                app_name_from_out,
                title_from_out,
            ),
            None,
        ),
        RemoteComputerOp::TargetedAction {
            target,
            delivery,
            action,
            x,
            y,
            key,
            modifiers,
            ..
        } => {
            let (stream_target, is_window, target_chip) = match target {
                ActionTarget::Window { pid, window_id } => {
                    let st = resolve_stream_window_or_desktop(
                        *pid,
                        Some(*window_id),
                        resolved_wid_from_out,
                        app_name_from_out.clone(),
                        title_from_out.clone(),
                    );
                    let is_win = st.is_window();
                    let chip = if !app_name_from_out.is_empty() {
                        Some(app_name_from_out)
                    } else if is_win {
                        Some(format!("pid:{pid}"))
                    } else {
                        Some("Desktop".to_string())
                    };
                    (st, is_win, chip)
                }
                ActionTarget::Desktop { display_id } => (
                    StreamTargetKind::Desktop {
                        display_id: display_id.parse::<u32>().ok(),
                    },
                    false,
                    Some("Desktop".to_string()),
                ),
            };
            let cursor = build_real_cursor_presence(
                &session_id,
                caller_label,
                action,
                *x,
                *y,
                real_bounds,
                is_window,
                key.as_deref(),
                modifiers,
                delivery.as_str(),
                target_chip,
                now_ms,
            );
            (stream_target, cursor)
        }
        RemoteComputerOp::VerifyState { pid, window_id, .. }
        | RemoteComputerOp::WindowManage { pid, window_id, .. } => (
            resolve_stream_window_or_desktop(
                *pid,
                Some(*window_id),
                resolved_wid_from_out,
                app_name_from_out,
                title_from_out,
            ),
            None,
        ),
        RemoteComputerOp::InvokeMenu { pid, window_id, .. } => (
            resolve_stream_window_or_desktop(
                *pid,
                *window_id,
                resolved_wid_from_out,
                app_name_from_out,
                title_from_out,
            ),
            None,
        ),
        RemoteComputerOp::CaptureScreen => (StreamTargetKind::Desktop { display_id: None }, None),
        RemoteComputerOp::CaptureFrame { display_id, .. } => (
            StreamTargetKind::Desktop {
                display_id: *display_id,
            },
            None,
        ),
        RemoteComputerOp::GuiInput {
            action, x, y, key, ..
        } => {
            let cursor = build_real_cursor_presence(
                &session_id,
                caller_label,
                action,
                *x,
                *y,
                real_bounds,
                false,
                key.as_deref(),
                &[],
                "foreground",
                Some("Desktop".to_string()),
                now_ms,
            );
            (StreamTargetKind::Desktop { display_id: None }, cursor)
        }
        RemoteComputerOp::MouseAction { action, x, y, .. } => {
            let cursor = build_real_cursor_presence(
                &session_id,
                caller_label,
                action,
                *x,
                *y,
                real_bounds,
                false,
                None,
                &[],
                "foreground",
                Some("Desktop".to_string()),
                now_ms,
            );
            (StreamTargetKind::Desktop { display_id: None }, cursor)
        }
        RemoteComputerOp::KeyboardAction { .. } => {
            // Keyboard-only actions without pointer coordinates do not fabricate cursor coords.
            (StreamTargetKind::Desktop { display_id: None }, None)
        }
        _ => return,
    };

    coord.emit_stream_opened(
        session_id.clone(),
        None,
        node_id,
        target.clone(),
        None,
        WindowStreamMode::Watch,
        Some("native".to_string()),
    );
    let effective_cursor = if output.ok { cursor_opt } else { None };
    if let Some(ref cursor) = effective_cursor {
        coord.emit_agent_cursor_moved(
            session_id.clone(),
            None,
            node_id,
            target.clone(),
            cursor.clone(),
        );
    }
    if let Some(ref data_url) = output.frame_data_url {
        if let Some((codec, payload_b64)) = parse_data_url_frame(data_url) {
            let seq = PROVIDER_FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
            let frame = WindowStreamFrameDto {
                session_id: session_id.clone(),
                seq,
                timestamp_ms: now_ms,
                width: frame_w,
                height: frame_h,
                codec,
                is_keyframe: true,
                payload_b64,
                cursor_overlay: effective_cursor.into_iter().collect(),
                dirty_rect: None,
            };
            coord
                .stream_event_bus()
                .emit_frame_updated(session_id, None, node_id, target, frame);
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
            since,
            query,
            tree_format,
            include_accessibility_tree,
            max_image_dimension,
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
                "since": since,
                "query": query,
                "tree_format": tree_format,
                "include_accessibility_tree": include_accessibility_tree,
                "max_image_dimension": max_image_dimension,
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
            req.requires_screenshot = include_screenshot
                .unwrap_or_else(|| !matches!(capture_mode, Some(WindowCaptureMode::Ax)));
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
            som_id,
            capture_id,
            coord_space,
            include_post_screenshot,
            rich_action,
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
                        | "mouse_down"
                        | "mouse_up"
                        | "parallel_mouse_drag"
                        | "focus_and_type"
                        | "invoke_menu"
                        | "window_manage"
                        | "launch_app"
                        | "kill_app"
                        | "clipboard_read"
                        | "clipboard_write"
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
                "som_id": som_id,
                "capture_id": capture_id,
                "coord_space": coord_space,
                "include_post_screenshot": include_post_screenshot,
                "rich_action": rich_action,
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
            req.is_pixel_fallback = element_token.is_none() && som_id.is_none();
            req.requires_screenshot = include_post_screenshot.unwrap_or(false);
            Some((req, tool_name, args))
        }
        RemoteComputerOp::InvokeMenu {
            session_id,
            pid,
            window_id,
            path,
            delivery,
        } => {
            let sid = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi-desktop-local");
            let args = serde_json::json!({
                "pid": pid,
                "window_id": window_id,
                "path": path,
                "delivery": delivery,
            });
            let mut req = RouteRequest::new(
                sid,
                "invoke_menu",
                args.clone(),
                RouteTargetSpec::HostWindow {
                    app_id: None,
                    requires_background_delivery: *delivery == InputDeliveryMode::Background,
                },
            );
            req.delivery_mode = match delivery {
                InputDeliveryMode::Background => Some(ComputerDeliveryMode::Background),
                InputDeliveryMode::Foreground => Some(ComputerDeliveryMode::Foreground),
                InputDeliveryMode::Auto => None,
            };
            Some((req, "invoke_menu".to_string(), args))
        }
        RemoteComputerOp::WindowManage {
            session_id,
            pid,
            window_id,
            op,
            x,
            y,
            width,
            height,
        } => {
            let sid = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("fabushi-desktop-local");
            let args = serde_json::json!({
                "pid": pid,
                "window_id": window_id,
                "op": op,
                "x": x,
                "y": y,
                "width": width,
                "height": height,
            });
            let req = RouteRequest::new(
                sid,
                "window_manage",
                args.clone(),
                RouteTargetSpec::HostWindow {
                    app_id: None,
                    requires_background_delivery: false,
                },
            );
            Some((req, "window_manage".to_string(), args))
        }
        RemoteComputerOp::LaunchApp { target, args, urls } => {
            let payload = serde_json::json!({
                "target": target,
                "args": args,
                "urls": urls,
            });
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "launch_app",
                payload.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "launch_app".to_string(), payload))
        }
        RemoteComputerOp::KillApp { pid, bundle_id } => {
            let args = serde_json::json!({
                "pid": pid,
                "bundle_id": bundle_id,
            });
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "kill_app",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "kill_app".to_string(), args))
        }
        RemoteComputerOp::ClipboardRead { include_text } => {
            let args = serde_json::json!({ "include_text": include_text });
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "clipboard_read",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "clipboard_read".to_string(), args))
        }
        RemoteComputerOp::ClipboardWrite {
            text,
            image_path,
            file_path,
        } => {
            let args = serde_json::json!({
                "text": text,
                "image_path": image_path,
                "file_path": file_path,
            });
            let req = RouteRequest::new(
                "fabushi-desktop-local",
                "clipboard_write",
                args.clone(),
                RouteTargetSpec::HostDesktop,
            );
            Some((req, "clipboard_write".to_string(), args))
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

pub(crate) fn is_local_device_target(
    requested_node_id: &str,
    local_device_id: &str,
    matched_dto: Option<&ComputerNodeDto>,
) -> bool {
    let req = requested_node_id.trim();
    if req.eq_ignore_ascii_case("local")
        || req.eq_ignore_ascii_case("this_device")
        || req.eq_ignore_ascii_case("current")
        || req.eq_ignore_ascii_case("local:desktop")
        || req.eq_ignore_ascii_case("local_desktop")
    {
        return true;
    }
    let dev = local_device_id.trim();
    if !dev.is_empty() {
        if req.eq_ignore_ascii_case(dev)
            || req.eq_ignore_ascii_case(&format!("local:{dev}"))
            || req.eq_ignore_ascii_case(&format!("device:{dev}"))
        {
            return true;
        }
        // Server computer_store assigns local nodes as `local:{owner_user_id}:{device_id}`
        // (e.g. `local:100500:dev-ts-90679b1f5f70b7bc`). Match the trailing device_id directly
        // so local desktop execution hits the in-process fast-path without a cloud round-trip.
        if req
            .as_bytes()
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"local:"))
        {
            let rest = &req[6..];
            if let Some((uid_part, dev_tail)) = rest.split_once(':') {
                if !uid_part.trim().is_empty() && dev_tail.trim().eq_ignore_ascii_case(dev) {
                    return true;
                }
            }
        }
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
        "click" | "move" | "type" | "key" | "gui_input" => {
            let effective_action = if op == "click" {
                match req
                    .button
                    .as_deref()
                    .map(|b| b.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    Some("right") => "right_click".to_string(),
                    Some("middle") => "middle_click".to_string(),
                    Some("double") => "double_click".to_string(),
                    _ => op,
                }
            } else {
                op
            };
            Ok(RemoteComputerOp::GuiInput {
                action: effective_action,
                x: req.x,
                y: req.y,
                text: req.text.clone(),
                key: req.key.clone(),
            })
        }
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
                since: req.since.clone(),
                query: req.query.clone(),
                tree_format: req.tree_format.clone(),
                include_accessibility_tree: req.include_accessibility_tree,
                max_image_dimension: req.max_image_dimension,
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
            let delivery = parse_delivery_mode(req.delivery_mode.as_deref())?;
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
                som_id: req.som_id,
                capture_id: req.capture_id.clone(),
                coord_space: req.coord_space.clone(),
                include_post_screenshot: req.include_post_screenshot,
                rich_action: req.rich_action.clone(),
            })
        }
        "invoke_menu" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for invoke_menu".to_string())
            })?;
            let path: Vec<String> = if !req.menu_path.is_empty() {
                req.menu_path
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                req.path
                    .as_deref()
                    .or(req.text.as_deref())
                    .map(|raw| {
                        raw.split(['>', '/'])
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            if path.is_empty() {
                return Err(TelegramError::Validation(
                    "Missing non-empty menu_path for invoke_menu".to_string(),
                ));
            }
            let delivery = parse_delivery_mode(req.delivery_mode.as_deref())?;
            Ok(RemoteComputerOp::InvokeMenu {
                session_id: req.session_id.clone(),
                pid,
                window_id: req.window_id,
                path,
                delivery,
            })
        }
        "window_manage" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for window_manage".to_string())
            })?;
            let window_id = req.window_id.ok_or_else(|| {
                TelegramError::Validation("Missing window_id for window_manage".to_string())
            })?;
            let manage_op = req
                .action
                .as_deref()
                .or(req.command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing action/op for window_manage".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::WindowManage {
                session_id: req.session_id.clone(),
                pid,
                window_id,
                op: manage_op,
                x: req.x,
                y: req.y,
                width: req.width,
                height: req.height,
            })
        }
        "launch_app" => {
            let target = req
                .bundle_id
                .as_deref()
                .or(req.path.as_deref())
                .or(req.command.as_deref())
                .or(req.text.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing target app for launch_app".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::LaunchApp {
                target,
                args: req.launch_args.clone(),
                urls: req.launch_urls.clone(),
            })
        }
        "kill_app" => {
            let pid = req.pid.filter(|&p| p > 0);
            let bundle_id = req
                .bundle_id
                .as_deref()
                .or(req.path.as_deref())
                .or(req.text.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if pid.is_none() && bundle_id.is_none() {
                return Err(TelegramError::Validation(
                    "kill_app requires either positive pid or bundle_id".to_string(),
                ));
            }
            Ok(RemoteComputerOp::KillApp { pid, bundle_id })
        }
        "clipboard_read" | "clipboard_get" => Ok(RemoteComputerOp::ClipboardRead {
            include_text: req.include_text.unwrap_or(true),
        }),
        "clipboard_write" | "clipboard_set" => {
            let text = req.text.clone().filter(|s| !s.is_empty());
            let image_path = req
                .image_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let file_path = req
                .file_path
                .as_deref()
                .or(req.path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if text.is_none() && image_path.is_none() && file_path.is_none() {
                return Err(TelegramError::Validation(
                    "clipboard_write requires text, image_path, or file_path".to_string(),
                ));
            }
            Ok(RemoteComputerOp::ClipboardWrite {
                text,
                image_path,
                file_path,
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

fn parse_delivery_mode(raw: Option<&str>) -> CoreResult<InputDeliveryMode> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("auto") => Ok(InputDeliveryMode::Auto),
        Some("background") => Ok(InputDeliveryMode::Background),
        Some("foreground") => Ok(InputDeliveryMode::Foreground),
        Some(other) => Err(TelegramError::Validation(format!(
            "Unsupported delivery_mode `{other}`; expected background|foreground|auto"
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
            let local_dev_id = self.client.device_id();
            let fusion_node = req
                .node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    if local_dev_id.trim().is_empty() {
                        "local:desktop".to_string()
                    } else {
                        format!("local:{local_dev_id}")
                    }
                });
            if is_local_device_target(&fusion_node, &local_dev_id, None) {
                if let Some(fusion_out) = self.try_execute_local_fusion_op(&fusion_node, &req).await
                {
                    return Ok(fusion_out);
                }
            }
            let remote_op = agent_input_to_remote_op(&req)?;
            let token_opt = self.require_session_token().ok();

            let explicit_node = req
                .node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let caller_label = req
                .caller_bot_id
                .map(|bid| format!("Fabushi #{bid}"))
                .unwrap_or_else(|| "Fabushi AI".to_string());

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
                        .execute_local_with_coordinator(
                            target,
                            &caller_label,
                            req.session_id.as_deref(),
                            &remote_op,
                        )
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
                    .execute_local_with_coordinator(
                        &resolved_node_id,
                        &caller_label,
                        req.session_id.as_deref(),
                        &remote_op,
                    )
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
        assert!(is_local_device_target("local_desktop", "dev-abc", None));
        assert!(is_local_device_target("this_device", "dev-abc", None));
        assert!(is_local_device_target("local:dev-abc", "dev-abc", None));
        assert!(is_local_device_target("device:dev-abc", "dev-abc", None));
        assert!(is_local_device_target("dev-abc", "dev-abc", None));
        assert!(is_local_device_target(
            "local:100500:dev-ts-90679b1f5f70b7bc",
            "dev-ts-90679b1f5f70b7bc",
            None
        ));
        assert!(is_local_device_target(
            "LOCAL:100500:DEV-TS-90679B1F5F70B7BC",
            "dev-ts-90679b1f5f70b7bc",
            None
        ));
        assert!(!is_local_device_target(
            "local:100500:dev-ts-otherdevice9999",
            "dev-ts-90679b1f5f70b7bc",
            None
        ));
        assert!(!is_local_device_target("local::dev-abc", "dev-abc", None));
        assert!(!is_local_device_target("cloud:prod-1", "dev-abc", None));
        assert!(!is_local_device_target("本机电脑测试", "dev-abc", None));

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

    #[test]
    fn agent_input_to_remote_op_maps_all_wave2a_fields_and_six_rich_ops() {
        let state_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_window_state".to_string(),
            pid: Some(77),
            window_id: Some(909),
            since: Some("latest".to_string()),
            query: Some("Save|Cancel".to_string()),
            tree_format: Some("markdown".to_string()),
            include_accessibility_tree: Some(true),
            max_image_dimension: Some(1280),
            ..Default::default()
        })
        .expect("get_window_state with Wave 2A fields");
        assert!(matches!(
            state_op,
            RemoteComputerOp::GetWindowState {
                since: Some(ref s),
                query: Some(ref q),
                tree_format: Some(ref tf),
                include_accessibility_tree: Some(true),
                max_image_dimension: Some(1280),
                ..
            } if s == "latest" && q == "Save|Cancel" && tf == "markdown"
        ));
        let (state_route, _, _) =
            build_cua_route_request(&state_op).expect("get_window_state route");
        assert!(
            state_route.requires_screenshot,
            "default capture_mode=None resolves to SoM and requires screenshot"
        );

        let som_click = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "targeted_action".to_string(),
            target_kind: Some("window".to_string()),
            pid: Some(77),
            window_id: Some(909),
            action: Some("click".to_string()),
            som_id: Some(4),
            capture_id: Some("cap-1".to_string()),
            coord_space: Some("image".to_string()),
            include_post_screenshot: Some(true),
            rich_action: Some(RichCuaAction::FocusAndType {
                x: 100,
                y: 200,
                text: "你好".to_string(),
                replace: false,
                submit_enter: true,
            }),
            ..Default::default()
        })
        .expect("targeted_action with Wave 2A fields");
        let (som_route, _, _) =
            build_cua_route_request(&som_click).expect("targeted_action route");
        assert!(!som_route.is_pixel_fallback, "som_id click is grounded");
        assert!(som_route.requires_screenshot);

        let menu_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "invoke_menu".to_string(),
            pid: Some(77),
            menu_path: vec!["File".to_string(), "Save".to_string()],
            ..Default::default()
        })
        .expect("invoke_menu");
        assert!(matches!(menu_op, RemoteComputerOp::InvokeMenu { .. }));
        assert_eq!(build_cua_route_request(&menu_op).unwrap().1, "invoke_menu");

        let win_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "window_manage".to_string(),
            pid: Some(77),
            window_id: Some(909),
            action: Some("set_frame".to_string()),
            x: Some(10),
            y: Some(20),
            width: Some(1024),
            height: Some(768),
            ..Default::default()
        })
        .expect("window_manage");
        assert!(matches!(win_op, RemoteComputerOp::WindowManage { .. }));
        assert_eq!(build_cua_route_request(&win_op).unwrap().1, "window_manage");

        let launch_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "launch_app".to_string(),
            bundle_id: Some("com.tencent.xinWeChat".to_string()),
            launch_args: vec!["--new".to_string()],
            ..Default::default()
        })
        .expect("launch_app");
        assert!(matches!(launch_op, RemoteComputerOp::LaunchApp { .. }));
        assert_eq!(build_cua_route_request(&launch_op).unwrap().1, "launch_app");

        let kill_op = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "kill_app".to_string(),
            pid: Some(88),
            ..Default::default()
        })
        .expect("kill_app");
        assert!(matches!(kill_op, RemoteComputerOp::KillApp { .. }));
        assert_eq!(build_cua_route_request(&kill_op).unwrap().1, "kill_app");

        let clip_r = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "clipboard_read".to_string(),
            include_text: Some(true),
            ..Default::default()
        })
        .expect("clipboard_read");
        assert!(matches!(
            clip_r,
            RemoteComputerOp::ClipboardRead { include_text: true }
        ));
        assert_eq!(build_cua_route_request(&clip_r).unwrap().1, "clipboard_read");

        let clip_w = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "clipboard_write".to_string(),
            text: Some("你好世界".to_string()),
            ..Default::default()
        })
        .expect("clipboard_write");
        assert!(matches!(clip_w, RemoteComputerOp::ClipboardWrite { .. }));
        assert_eq!(build_cua_route_request(&clip_w).unwrap().1, "clipboard_write");
    }

    #[test]
    fn emit_provider_cua_events_publishes_stream_cursor_and_frame_to_coordinator() {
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
        let coord = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps.clone());

        // 1. Direct fallback call (no explicit session_id) with real (x, y) & real bounds emits
        //    StreamOpened + real normalized AgentCursorMoved + FrameUpdated.
        let op = RemoteComputerOp::TargetedAction {
            session_id: None,
            target: ActionTarget::Window {
                pid: 42,
                window_id: 101,
            },
            delivery: InputDeliveryMode::Auto,
            action: "click".to_string(),
            element_token: None,
            x: Some(320),
            y: Some(200),
            end_x: None,
            end_y: None,
            scroll_x: None,
            scroll_y: None,
            text: None,
            key: Some("c".to_string()),
            modifiers: vec!["cmd".to_string()],
            expected_frame_id: None,
            som_id: Some(3),
            capture_id: Some("cap-42".to_string()),
            coord_space: Some("image".to_string()),
            include_post_screenshot: Some(true),
            rich_action: None,
        };
        let out = AgentComputerExecOutput {
            node_id: "local:100500:dev-ts-abc".to_string(),
            ok: true,
            exit_code: 0,
            stdout: r#"{"app_name":"WeChat","window_title":"WeChat","bounds":[100,100,1000,500],"image_width":1000,"image_height":500}"#.to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: Some("data:image/jpeg;base64,AAAA".to_string()),
            executed_by: "desktop-local".to_string(),
        };
        let mut rx = coord.subscribe_stream_events();
        emit_provider_cua_events(
            &coord,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &op,
            &out,
        );
        let ev0 = rx.try_recv().expect("StreamOpened broadcast");
        assert!(matches!(
            ev0.kind,
            ComputerWindowStreamEventKind::StreamOpened { .. }
        ));
        let ev1 = rx.try_recv().expect("AgentCursorMoved broadcast");
        match &ev1.kind {
            ComputerWindowStreamEventKind::AgentCursorMoved { cursor } => {
                assert!(
                    (cursor.nx - 0.22).abs() < 0.001,
                    "expected (320-100)/1000=0.22, got {}",
                    cursor.nx
                );
                assert!(
                    (cursor.ny - 0.20).abs() < 0.001,
                    "expected (200-100)/500=0.20, got {}",
                    cursor.ny
                );
                assert_eq!(cursor.target_window_bounds, Some([100, 100, 1000, 500]));
            }
            other => panic!("expected AgentCursorMoved, got {other:?}"),
        }
        let ev2 = rx.try_recv().expect("FrameUpdated broadcast");
        assert!(matches!(
            ev2.kind,
            ComputerWindowStreamEventKind::FrameUpdated { .. }
        ));
        let events = coord.stream_event_bus().recent_events();
        assert_eq!(
            events.len(),
            2,
            "recent_events ring buffer stores StreamOpened + AgentCursorMoved (FrameUpdated is broadcast-only)"
        );

        // 2. GetWindowState with window_id=None resolves window_id from stdout_json, and falls
        //    back to Desktop when stdout also lacks a positive window_id (never CGWindowID 0!).
        let coord2 = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps.clone());
        let get_state_op = RemoteComputerOp::GetWindowState {
            session_id: None,
            pid: 42,
            window_id: None,
            max_depth: None,
            include_screenshot: None,
            capture_mode: None,
            crop_bounds: None,
            since: None,
            query: None,
            tree_format: None,
            include_accessibility_tree: None,
            max_image_dimension: None,
        };
        let resolved_out = AgentComputerExecOutput {
            stdout: r#"{"window_id":4242,"app_name":"WeChat","window_title":"Chats"}"#.to_string(),
            ..Default::default()
        };
        emit_provider_cua_events(
            &coord2,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &get_state_op,
            &resolved_out,
        );
        let evs2 = coord2.stream_event_bus().recent_events();
        assert!(matches!(
            &evs2[0].target,
            StreamTargetKind::Window {
                pid: 42,
                window_id: 4242,
                ..
            }
        ));

        let coord3 = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps.clone());
        let no_wid_out = AgentComputerExecOutput {
            stdout: r#"{"app_name":"WeChat"}"#.to_string(),
            ..Default::default()
        };
        emit_provider_cua_events(
            &coord3,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &get_state_op,
            &no_wid_out,
        );
        assert!(
            matches!(
                &coord3.stream_event_bus().recent_events()[0].target,
                StreamTargetKind::Desktop { .. }
            ),
            "must fall back to Desktop rather than emitting CGWindowID 0"
        );

        // 3. Explicit agent session_id (owned by tools_agentic.rs) OR active managed stream MUST
        //    NOT emit duplicate fallback StreamOpened/PiP events.
        let coord4 = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps.clone());
        emit_provider_cua_events(
            &coord4,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            Some("local_chat_99_bot_777000"),
            &op,
            &out,
        );
        assert!(
            coord4.stream_event_bus().recent_events().is_empty(),
            "explicit agent session_id must not spawn a duplicate bound_chat_id=None stream"
        );
        coord4.emit_stream_opened(
            "local_chat_99_bot_777000",
            Some(99),
            "local:100500:dev-ts-abc",
            StreamTargetKind::Desktop { display_id: None },
            None,
            WindowStreamMode::Watch,
            Some("native".to_string()),
        );
        let gui_no_bounds = RemoteComputerOp::GuiInput {
            action: "click".to_string(),
            x: Some(50),
            y: Some(60),
            text: None,
            key: None,
        };
        emit_provider_cua_events(
            &coord4,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &gui_no_bounds,
            &AgentComputerExecOutput::default(),
        );
        assert_eq!(
            coord4.stream_event_bus().recent_events().len(),
            1,
            "active managed coordinator stream must suppress fallback fabushi-desktop-local stream"
        );

        // 4. Fallback call without real bounds MUST NOT emit fake (0.5, 0.5) cursor.
        let coord5 = LiveComputerUseCoordinator::from_env_and_capabilities(host_caps);
        emit_provider_cua_events(
            &coord5,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &gui_no_bounds,
            &AgentComputerExecOutput::default(),
        );
        let evs5 = coord5.stream_event_bus().recent_events();
        assert_eq!(evs5.len(), 1, "only StreamOpened; no fabricated 0.5/0.5 cursor");
        assert!(matches!(
            evs5[0].kind,
            ComputerWindowStreamEventKind::StreamOpened { .. }
        ));

        // 5. Failed op with real coordinates MUST NOT emit AgentCursorMoved, and
        //    reconcile_local_cursor_overlay_after_op clears presence & hides overlay on failure/focus_restored.
        let coord6 = LiveComputerUseCoordinator::from_env_and_capabilities(
            LiveComputerUseCoordinator::build_host_capabilities(
                true,
                true,
                true,
                true,
                SidecarAvailability::Unavailable {
                    reason: "test".into(),
                    install_hint: "none".into(),
                },
            ),
        );
        let fail_out = AgentComputerExecOutput {
            ok: false,
            stderr: "preempted: local human takeover".to_string(),
            ..Default::default()
        };
        emit_provider_cua_events(
            &coord6,
            "local:100500:dev-ts-abc",
            "Fabushi AI",
            None,
            &op,
            &fail_out,
        );
        assert!(
            !coord6
                .stream_event_bus()
                .recent_events()
                .iter()
                .any(|e| matches!(e.kind, ComputerWindowStreamEventKind::AgentCursorMoved { .. })),
            "failed CUA op must never emit AgentCursorMoved"
        );

        let sid = "cua-reconcile-test-session";
        let engine = shared_remote_engine();
        let _ = engine.cua_runtime.update_presence(
            gpui_telegram_proto::computer_contracts::AgentCursorPresenceDto {
                session_id: sid.to_string(),
                label: "Fabushi AI".to_string(),
                x: 150,
                y: 90,
                nx: 0.2,
                ny: 0.1,
                shape: "pointer".to_string(),
                badge: Some("AI".to_string()),
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: chrono::Utc::now().timestamp_millis(),
                ..Default::default()
            },
        );
        assert!(
            engine
                .cua_runtime
                .list_presence()
                .iter()
                .any(|p| p.session_id == sid)
        );
        reconcile_local_cursor_overlay_after_op(Some(sid), &op, &fail_out);
        assert!(
            !engine
                .cua_runtime
                .list_presence()
                .iter()
                .any(|p| p.session_id == sid),
            "failed op must immediately remove stale session cursor presence"
        );
        assert!(!engine.cua_runtime.cursor_overlay().state_snapshot().visible);

        // focus_restored=true hides native cursor overlay immediately so it never lingers on Fabushi.
        let restored_out = AgentComputerExecOutput {
            ok: true,
            stdout: r#"{"delivered_mode":"foreground","focus_restored":true}"#.to_string(),
            ..Default::default()
        };
        reconcile_local_cursor_overlay_after_op(Some(sid), &op, &restored_out);
        assert!(!engine.cua_runtime.cursor_overlay().state_snapshot().visible);
    }
}
