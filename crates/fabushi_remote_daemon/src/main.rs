use fabushi_remote_engine::accessibility::AccessibilityEngine;
use fabushi_remote_engine::audio::AudioPipeline;
use fabushi_remote_engine::capture::{CaptureFormat, ScreenCaptureEngine};
use fabushi_remote_engine::clipboard::ClipboardSyncEngine;
use fabushi_remote_engine::control_lease::RemoteControlHub;
use fabushi_remote_engine::cua_runtime::{
    FabushiCuaRuntime, TargetedActionRequest, WindowStateRequest,
};
use fabushi_remote_engine::display_privacy::DisplayPrivacyManager;
use fabushi_remote_engine::file_transfer::FileTransferManager;
use fabushi_remote_engine::input::{KeyboardActionParams, MouseActionParams, NativeInputEngine};
use fabushi_remote_engine::ipc::{
    default_ipc_endpoint, BoxFuture, LocalIpcClient, LocalIpcHandler, LocalIpcServer,
};
use fabushi_remote_engine::power::PowerManager;
use fabushi_remote_engine::terminal::{handle_terminal_ipc_method, PtyMuxServer};
use fabushi_remote_engine::verify_state::VerifyStateRequest;
use fabushi_remote_engine::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, InputDeliveryMode, StatePredicateDto, WindowCaptureMode,
};
use gpui_telegram_proto::remote_control_contracts::{
    ClipboardPayloadDto, LocalIpcRequest, LocalIpcResponse, PowerActionKind, RemoteSessionDto,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonRunMode {
    Daemon,
    Agent,
    Foreground,
}

fn log_daemon_event(level: &str, event: &str, details: Value) {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let line = serde_json::json!({
        "ts_ms": ts_ms,
        "service": "fabushi-remote-daemon",
        "pid": std::process::id(),
        "level": level,
        "event": event,
        "details": details,
    });
    eprintln!("{line}");
}

/// Strictly parses a required JSON boolean. Never defaults missing, typo'd, or non-bool values
/// to `false` (fail-closed — e.g. prevents `{"enable": true}` from disabling privacy screen).
fn require_bool(params: &Value, key: &str) -> Result<bool, String> {
    let Some(obj) = params.as_object() else {
        return Err(format!(
            "params must be a JSON object containing required boolean '{key}'"
        ));
    };
    let Some(val) = obj.get(key) else {
        let typo_hint = if key == "enabled" && obj.contains_key("enable") {
            " (found typo key 'enable'; rename to 'enabled')"
        } else {
            ""
        };
        return Err(format!(
            "missing required boolean parameter '{key}'{typo_hint}; expected JSON true/false (refusing fail-open default)"
        ));
    };
    val.as_bool().ok_or_else(|| {
        format!(
            "invalid boolean parameter '{key}': expected JSON true/false, got {val} (refusing fail-open default)"
        )
    })
}

fn optional_bool(params: &Value, key: &str) -> Result<Option<bool>, String> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_bool()
        .map(Some)
        .ok_or_else(|| format!("invalid boolean parameter '{key}': expected JSON true/false, got {val}"))
}

fn optional_u32(params: &Value, key: &str) -> Result<Option<u32>, String> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val.as_u64().ok_or_else(|| {
        format!(
            "invalid unsigned integer parameter '{key}': expected integer in 0..={}, got {val}",
            u32::MAX
        )
    })?;
    u32::try_from(raw).map(Some).map_err(|_| {
        format!(
            "parameter '{key}' value {raw} exceeds u32::MAX ({}); refusing truncating cast",
            u32::MAX
        )
    })
}

fn require_u32(params: &Value, key: &str) -> Result<u32, String> {
    optional_u32(params, key)?.ok_or_else(|| {
        format!(
            "missing required unsigned integer parameter '{key}' (expected integer in 0..={})",
            u32::MAX
        )
    })
}

fn optional_u64(params: &Value, key: &str) -> Result<Option<u64>, String> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_u64()
        .map(Some)
        .ok_or_else(|| format!("invalid unsigned integer parameter '{key}': got {val}"))
}

fn require_u64(params: &Value, key: &str) -> Result<u64, String> {
    optional_u64(params, key)?
        .ok_or_else(|| format!("missing required unsigned integer parameter '{key}'"))
}

fn optional_str<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_str()
        .map(Some)
        .ok_or_else(|| format!("invalid string parameter '{key}': expected JSON string, got {val}"))
}

fn require_non_empty_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    let s = optional_str(params, key)?
        .ok_or_else(|| format!("missing required non-empty string parameter '{key}'"))?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!("parameter '{key}' must not be empty"));
    }
    Ok(trimmed)
}

pub struct DaemonServices {
    pub mode: DaemonRunMode,
    pub embedded: bool,
    pub host_bundle_id: Option<String>,
    pub control_hub: Arc<RemoteControlHub>,
    pub pty_mux: Arc<PtyMuxServer>,
    pub capture: Arc<ScreenCaptureEngine>,
    pub input: Arc<NativeInputEngine>,
    pub clipboard: Arc<ClipboardSyncEngine>,
    pub display_privacy: Arc<DisplayPrivacyManager>,
    pub accessibility: Arc<AccessibilityEngine>,
    pub cua_runtime: Arc<FabushiCuaRuntime>,
    pub audio: Arc<AudioPipeline>,
    pub file_transfer: Arc<FileTransferManager>,
}

impl DaemonServices {
    pub fn new(mode: DaemonRunMode, state_dir: PathBuf) -> EngineResult<Self> {
        Self::with_control_hub(mode, state_dir, RemoteControlHub::shared())
    }

    pub fn with_control_hub(
        mode: DaemonRunMode,
        state_dir: PathBuf,
        control_hub: Arc<RemoteControlHub>,
    ) -> EngineResult<Self> {
        let host_id = format!("daemon-{}", std::process::id());
        let capture = Arc::new(ScreenCaptureEngine::new());
        let input = Arc::new(NativeInputEngine::new());
        let accessibility = Arc::new(AccessibilityEngine);
        let cua_runtime = Arc::new(FabushiCuaRuntime::with_daemon_version(
            Arc::clone(&control_hub),
            Arc::clone(&accessibility),
            Arc::clone(&capture),
            Arc::clone(&input),
            env!("CARGO_PKG_VERSION"),
        ));
        Ok(Self {
            mode,
            embedded: false,
            host_bundle_id: None,
            control_hub,
            pty_mux: Arc::new(PtyMuxServer::new()),
            capture,
            input,
            clipboard: Arc::new(ClipboardSyncEngine::new(host_id)),
            display_privacy: Arc::new(DisplayPrivacyManager::new()),
            accessibility,
            cua_runtime,
            audio: Arc::new(AudioPipeline::new()),
            file_transfer: Arc::new(FileTransferManager::new(state_dir)?),
        })
    }

    pub fn with_embedded_context(mut self, embedded: bool, host_bundle_id: Option<String>) -> Self {
        self.embedded = embedded;
        self.host_bundle_id = host_bundle_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    /// Enforces kill-switch preemption and active lease authorization before executing
    /// privileged desktop/input/display/power/audio/AX control operations.
    fn enforce_control_lease(
        &self,
        req_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<u64, LocalIpcResponse> {
        let session_id = match optional_str(params, "session_id") {
            Ok(v) => v,
            Err(msg) => {
                log_daemon_event(
                    "warn",
                    "invalid_control_params",
                    serde_json::json!({ "req_id": req_id, "method": method, "error": msg }),
                );
                return Err(LocalIpcResponse::err(req_id, "invalid_params", msg));
            }
        };
        let expected_epoch = match optional_u64(params, "override_epoch") {
            Ok(v) => v,
            Err(msg) => {
                log_daemon_event(
                    "warn",
                    "invalid_control_params",
                    serde_json::json!({ "req_id": req_id, "method": method, "error": msg }),
                );
                return Err(LocalIpcResponse::err(req_id, "invalid_params", msg));
            }
        };
        match self
            .control_hub
            .verify_control_lease(session_id, expected_epoch)
        {
            Ok(epoch) => Ok(epoch),
            Err(RemoteEngineError::InvalidArgument(msg)) => {
                log_daemon_event(
                    "warn",
                    "invalid_control_lease_arg",
                    serde_json::json!({ "req_id": req_id, "method": method, "error": msg }),
                );
                Err(LocalIpcResponse::err(req_id, "invalid_params", msg))
            }
            Err(err) => {
                let current_epoch = self.control_hub.override_epoch();
                log_daemon_event(
                    "warn",
                    "privileged_action_preempted",
                    serde_json::json!({
                        "req_id": req_id,
                        "method": method,
                        "session_id": session_id,
                        "caller_epoch": expected_epoch,
                        "current_epoch": current_epoch,
                        "active_sessions": self.control_hub.active_count(),
                        "error": err.to_string(),
                    }),
                );
                Err(LocalIpcResponse::err(
                    req_id,
                    "preempted",
                    format!("method '{method}' blocked: {err}"),
                ))
            }
        }
    }
}

impl LocalIpcHandler for DaemonServices {
    fn handle(&self, req: LocalIpcRequest) -> BoxFuture<'_, LocalIpcResponse> {
        Box::pin(async move {
            if let Some(resp) = handle_terminal_ipc_method(&self.pty_mux, &req).await {
                return resp;
            }
            let p = &req.params;
            match req.method.as_str() {
                "status" => LocalIpcResponse::ok(
                    req.id,
                    serde_json::json!({
                        "service": "fabushi-remote-daemon",
                        "mode": match self.mode {
                            DaemonRunMode::Daemon => "daemon",
                            DaemonRunMode::Agent => "agent",
                            DaemonRunMode::Foreground => "foreground",
                        },
                        "embedded": self.embedded,
                        "host_bundle_id": self.host_bundle_id,
                        "version": env!("CARGO_PKG_VERSION"),
                        "pid": std::process::id(),
                        "active_sessions": self.control_hub.active_count(),
                        "terminal_sessions": self.pty_mux.list_sessions().len(),
                        "privacy_screen": self.display_privacy.is_privacy_screen_enabled(),
                        "override_epoch": self.control_hub.override_epoch(),
                    }),
                ),
                "echo" => LocalIpcResponse::ok(req.id, req.params),
                "sessions.list" => LocalIpcResponse::ok(
                    req.id,
                    serde_json::json!({ "sessions": self.control_hub.list_sessions() }),
                ),
                "sessions.register" => {
                    match serde_json::from_value::<RemoteSessionDto>(p.clone()) {
                        Ok(dto) => {
                            if dto.session_id.trim().is_empty() {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    "RemoteSessionDto.session_id must not be empty",
                                );
                            }
                            let registered = self.control_hub.register_session(dto);
                            match serde_json::to_value(registered) {
                                Ok(val) => LocalIpcResponse::ok(req.id, val),
                                Err(err) => LocalIpcResponse::err(
                                    req.id,
                                    "serialization_failed",
                                    err.to_string(),
                                ),
                            }
                        }
                        Err(err) => LocalIpcResponse::err(
                            req.id,
                            "invalid_params",
                            format!("invalid RemoteSessionDto: {err}"),
                        ),
                    }
                }
                "sessions.acquire_lease" => {
                    let allow_preempt_ai = match optional_bool(p, "allow_preempt_ai") {
                        Ok(v) => v.unwrap_or(true),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match serde_json::from_value::<RemoteSessionDto>(p.clone()) {
                        Ok(dto) => match self.control_hub.acquire_exclusive_lease(dto, allow_preempt_ai)
                        {
                            Ok(acquired) => LocalIpcResponse::ok(
                                req.id,
                                serde_json::json!({
                                    "session": acquired,
                                    "override_epoch": self.control_hub.override_epoch(),
                                }),
                            ),
                            Err(RemoteEngineError::InvalidArgument(msg)) => {
                                LocalIpcResponse::err(req.id, "invalid_params", msg)
                            }
                            Err(RemoteEngineError::SessionRejected(msg)) => {
                                LocalIpcResponse::err(req.id, "session_rejected", msg)
                            }
                            Err(err) => {
                                LocalIpcResponse::err(req.id, "lease_failed", err.to_string())
                            }
                        },
                        Err(err) => LocalIpcResponse::err(
                            req.id,
                            "invalid_params",
                            format!("invalid RemoteSessionDto: {err}"),
                        ),
                    }
                }
                "sessions.disconnect" => {
                    let sid = match require_non_empty_str(p, "session_id") {
                        Ok(s) => s,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let disconnected = self.control_hub.disconnect_session(sid);
                    self.cua_runtime.leave_session(sid);
                    LocalIpcResponse::ok(
                        req.id,
                        serde_json::json!({
                            "disconnected": disconnected,
                            "session_id": sid,
                            "override_epoch": self.control_hub.override_epoch(),
                        }),
                    )
                }
                "sessions.disconnect_all" => {
                    let active_ids: Vec<String> = self
                        .control_hub
                        .list_sessions()
                        .into_iter()
                        .map(|s| s.session_id)
                        .collect();
                    let count = self.control_hub.disconnect_all();
                    for sid in active_ids {
                        self.cua_runtime.leave_session(&sid);
                    }
                    let epoch = self.control_hub.override_epoch();
                    log_daemon_event(
                        "warn",
                        "kill_switch_disconnect_all",
                        serde_json::json!({
                            "req_id": req.id,
                            "disconnected": count,
                            "override_epoch": epoch,
                        }),
                    );
                    LocalIpcResponse::ok(
                        req.id,
                        serde_json::json!({
                            "disconnected": count,
                            "override_epoch": epoch,
                        }),
                    )
                }
                "screen.displays" => match self.capture.list_displays() {
                    Ok(displays) => LocalIpcResponse::ok(
                        req.id,
                        serde_json::json!({ "displays": displays }),
                    ),
                    Err(err) => LocalIpcResponse::err(req.id, "display_list_failed", err.to_string()),
                },
                "screen.capture" => {
                    let display_idx = match optional_u32(p, "display_index") {
                        Ok(Some(idx)) => idx,
                        Ok(None) => self.display_privacy.active_display_index(),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let fmt = match optional_str(p, "format") {
                        Ok(Some("png")) => CaptureFormat::Png,
                        Ok(Some("jpeg" | "jpg")) | Ok(None) => CaptureFormat::Jpeg { quality: 82 },
                        Ok(Some(other)) => {
                            return LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                format!(
                                    "unsupported capture format '{other}': expected 'png' or 'jpeg'"
                                ),
                            );
                        }
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.capture.capture_or_cached(display_idx, 120, fmt) {
                        Ok(frame) => LocalIpcResponse::ok(
                            req.id,
                            serde_json::json!({
                                "width": frame.width,
                                "height": frame.height,
                                "mime_type": frame.mime_type,
                                "data_b64": frame.to_base64(),
                                "captured_at_ms": frame.captured_at_ms,
                                "display_id": frame.display_id,
                            }),
                        ),
                        Err(err) => LocalIpcResponse::err(req.id, "capture_failed", err.to_string()),
                    }
                }
                "input.mouse" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "input.mouse", p) {
                        return resp;
                    }
                    match serde_json::from_value::<MouseActionParams>(p.clone()) {
                        Ok(params) => match self.input.execute_mouse_action(&params) {
                            Ok(()) => {
                                LocalIpcResponse::ok(req.id, serde_json::json!({ "ok": true }))
                            }
                            Err(err) => {
                                LocalIpcResponse::err(req.id, "input_failed", err.to_string())
                            }
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "invalid_params", err.to_string())
                        }
                    }
                }
                "input.keyboard" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "input.keyboard", p) {
                        return resp;
                    }
                    match serde_json::from_value::<KeyboardActionParams>(p.clone()) {
                        Ok(params) => match self.input.execute_keyboard_action(&params) {
                            Ok(()) => {
                                LocalIpcResponse::ok(req.id, serde_json::json!({ "ok": true }))
                            }
                            Err(err) => {
                                LocalIpcResponse::err(req.id, "input_failed", err.to_string())
                            }
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "invalid_params", err.to_string())
                        }
                    }
                }
                "input.relative_mouse" => {
                    if let Err(resp) =
                        self.enforce_control_lease(&req.id, "input.relative_mouse", p)
                    {
                        return resp;
                    }
                    let enabled = match require_bool(p, "enabled") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.input.set_relative_mouse(enabled) {
                        Ok(()) => LocalIpcResponse::ok(
                            req.id,
                            serde_json::json!({ "relative_mouse": enabled }),
                        ),
                        Err(err) => LocalIpcResponse::err(req.id, "input_failed", err.to_string()),
                    }
                }
                "clipboard.get" => match self.clipboard.get_local() {
                    Ok(payload) => match serde_json::to_value(payload) {
                        Ok(val) => LocalIpcResponse::ok(req.id, val),
                        Err(err) => LocalIpcResponse::err(
                            req.id,
                            "serialization_failed",
                            err.to_string(),
                        ),
                    },
                    Err(err) => LocalIpcResponse::err(req.id, "clipboard_failed", err.to_string()),
                },
                "clipboard.set" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "clipboard.set", p) {
                        return resp;
                    }
                    if let Ok(payload) = serde_json::from_value::<ClipboardPayloadDto>(p.clone()) {
                        if !payload.origin_id.is_empty() && payload.seq > 0 {
                            match self.clipboard.apply_remote(&payload) {
                                Ok(applied) => LocalIpcResponse::ok(
                                    req.id,
                                    serde_json::json!({ "applied": applied }),
                                ),
                                Err(err) => {
                                    LocalIpcResponse::err(req.id, "clipboard_failed", err.to_string())
                                }
                            }
                        } else if let Some(text) = payload.text.as_deref() {
                            match self.clipboard.set_local_text(text) {
                                Ok(res) => match serde_json::to_value(res) {
                                    Ok(val) => LocalIpcResponse::ok(req.id, val),
                                    Err(err) => LocalIpcResponse::err(
                                        req.id,
                                        "serialization_failed",
                                        err.to_string(),
                                    ),
                                },
                                Err(err) => {
                                    LocalIpcResponse::err(req.id, "clipboard_failed", err.to_string())
                                }
                            }
                        } else if let Some(img) = payload.image_b64.as_deref() {
                            match self.clipboard.set_local_image_png_b64(img) {
                                Ok(res) => match serde_json::to_value(res) {
                                    Ok(val) => LocalIpcResponse::ok(req.id, val),
                                    Err(err) => LocalIpcResponse::err(
                                        req.id,
                                        "serialization_failed",
                                        err.to_string(),
                                    ),
                                },
                                Err(err) => {
                                    LocalIpcResponse::err(req.id, "clipboard_failed", err.to_string())
                                }
                            }
                        } else {
                            LocalIpcResponse::err(req.id, "invalid_params", "missing clipboard content")
                        }
                    } else {
                        LocalIpcResponse::err(req.id, "invalid_params", "invalid clipboard payload")
                    }
                }
                "display.switch" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "display.switch", p) {
                        return resp;
                    }
                    let idx = match require_u32(p, "display_index") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.display_privacy.switch_display(idx) {
                        Ok(active) => LocalIpcResponse::ok(
                            req.id,
                            serde_json::json!({ "display_index": active }),
                        ),
                        Err(err) => LocalIpcResponse::err(req.id, "display_failed", err.to_string()),
                    }
                }
                "display.privacy" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "display.privacy", p) {
                        return resp;
                    }
                    let enabled = match require_bool(p, "enabled") {
                        Ok(v) => v,
                        Err(msg) => {
                            log_daemon_event(
                                "warn",
                                "privacy_screen_invalid_params",
                                serde_json::json!({ "req_id": req.id, "error": msg }),
                            );
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let message = match optional_str(p, "message") {
                        Ok(m) => m.map(ToString::to_string),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.display_privacy.set_privacy_screen(enabled, message) {
                        Ok(state) => LocalIpcResponse::ok(
                            req.id,
                            serde_json::json!({ "privacy_screen": state }),
                        ),
                        Err(err) => LocalIpcResponse::err(req.id, "privacy_failed", err.to_string()),
                    }
                }
                "power.action" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "power.action", p) {
                        return resp;
                    }
                    match serde_json::from_value::<PowerActionKind>(p.clone()) {
                        Ok(action) => match PowerManager::execute_power_action(&action) {
                            Ok(msg) => LocalIpcResponse::ok(
                                req.id,
                                serde_json::json!({ "ok": true, "message": msg }),
                            ),
                            Err(err) => {
                                LocalIpcResponse::err(req.id, "power_failed", err.to_string())
                            }
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "invalid_params", err.to_string())
                        }
                    }
                }
                "ax.tree" => {
                    let max_depth = match optional_u32(p, "max_depth") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.accessibility.capture_tree(max_depth) {
                        Ok(tree) => match serde_json::to_value(tree) {
                            Ok(val) => LocalIpcResponse::ok(req.id, val),
                            Err(err) => LocalIpcResponse::err(
                                req.id,
                                "serialization_failed",
                                err.to_string(),
                            ),
                        },
                        Err(err) => LocalIpcResponse::err(req.id, "ax_failed", err.to_string()),
                    }
                }
                "ax.action" => {
                    if let Err(resp) = self.enforce_control_lease(&req.id, "ax.action", p) {
                        return resp;
                    }
                    let element_id = match require_non_empty_str(p, "element_id") {
                        Ok(s) => s,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let action = match require_non_empty_str(p, "action") {
                        Ok(s) => s,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let value = match optional_str(p, "value") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self
                        .accessibility
                        .perform_semantic_action(element_id, action, value)
                    {
                        Ok(()) => LocalIpcResponse::ok(req.id, serde_json::json!({ "ok": true })),
                        Err(err) => LocalIpcResponse::err(req.id, "ax_failed", err.to_string()),
                    }
                }
                "audio.mic_passthrough" => {
                    if let Err(resp) =
                        self.enforce_control_lease(&req.id, "audio.mic_passthrough", p)
                    {
                        return resp;
                    }
                    let enabled = match require_bool(p, "enabled") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.audio.set_mic_passthrough(enabled) {
                        Ok(()) => LocalIpcResponse::ok(
                            req.id,
                            serde_json::json!({ "mic_passthrough": enabled }),
                        ),
                        Err(err) => {
                            log_daemon_event(
                                "error",
                                "mic_passthrough_failed",
                                serde_json::json!({
                                    "req_id": req.id,
                                    "enabled": enabled,
                                    "error": err.to_string(),
                                }),
                            );
                            LocalIpcResponse::err(
                                req.id,
                                "audio_failed",
                                format!("failed to set mic passthrough to {enabled}: {err}"),
                            )
                        }
                    }
                }
                "file.tasks" => LocalIpcResponse::ok(
                    req.id,
                    serde_json::json!({ "tasks": self.file_transfer.list_tasks() }),
                ),
                "cua.capabilities" => {
                    let caps = self.cua_runtime.get_capabilities();
                    match serde_json::to_value(caps) {
                        Ok(val) => LocalIpcResponse::ok(req.id, val),
                        Err(err) => LocalIpcResponse::err(
                            req.id,
                            "serialization_failed",
                            err.to_string(),
                        ),
                    }
                }
                "cua.list_apps" => match self.cua_runtime.list_apps() {
                    Ok(apps) => match serde_json::to_value(apps) {
                        Ok(val) => LocalIpcResponse::ok(req.id, val),
                        Err(err) => LocalIpcResponse::err(
                            req.id,
                            "serialization_failed",
                            err.to_string(),
                        ),
                    },
                    Err(err) => LocalIpcResponse::err(req.id, err.error_code(), err.to_string()),
                },
                "cua.list_windows" => {
                    let pid = match optional_u32(p, "pid") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    match self.cua_runtime.list_windows(pid) {
                        Ok(windows) => match serde_json::to_value(windows) {
                            Ok(val) => LocalIpcResponse::ok(req.id, val),
                            Err(err) => LocalIpcResponse::err(
                                req.id,
                                "serialization_failed",
                                err.to_string(),
                            ),
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, err.error_code(), err.to_string())
                        }
                    }
                }
                "cua.get_window_state" => {
                    let session_id = match optional_str(p, "session_id") {
                        Ok(Some(s)) => {
                            let trimmed = s.trim();
                            if trimmed.is_empty() {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    "parameter 'session_id' must not be empty",
                                );
                            }
                            trimmed.to_string()
                        }
                        Ok(None) => "default".to_string(),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let pid = match require_u32(p, "pid") {
                        Ok(v) if v > 0 => v,
                        Ok(_) => {
                            return LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                "parameter 'pid' must be a positive process ID",
                            );
                        }
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let window_id = match optional_u64(p, "window_id") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let max_depth = match optional_u32(p, "max_depth") {
                        Ok(v) => v,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let include_screenshot = match optional_bool(p, "include_screenshot") {
                        Ok(v) => v.unwrap_or(false),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let capture_mode = match optional_str(p, "capture_mode") {
                        Ok(Some(raw)) => {
                            let trimmed = raw.trim();
                            if trimmed.is_empty() {
                                None
                            } else if let Some(parsed) = WindowCaptureMode::parse_opt(trimmed) {
                                Some(parsed)
                            } else {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!(
                                        "invalid 'capture_mode' value '{trimmed}': expected som|ax|vision"
                                    ),
                                );
                            }
                        }
                        Ok(None) => None,
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let crop_bounds = if let Some(cb) =
                        p.get("crop_bounds").filter(|v| !v.is_null())
                    {
                        match serde_json::from_value::<[i32; 4]>(cb.clone()) {
                            Ok(bounds) => Some(bounds),
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'crop_bounds': {err}"),
                                );
                            }
                        }
                    } else {
                        None
                    };
                    let state_req = WindowStateRequest {
                        session_id,
                        pid,
                        window_id,
                        max_depth,
                        include_screenshot,
                        capture_mode,
                        crop_bounds,
                    };
                    match self.cua_runtime.get_window_state(&state_req) {
                        Ok(snapshot) => match serde_json::to_value(snapshot) {
                            Ok(val) => LocalIpcResponse::ok(req.id, val),
                            Err(err) => LocalIpcResponse::err(
                                req.id,
                                "serialization_failed",
                                err.to_string(),
                            ),
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, err.error_code(), err.to_string())
                        }
                    }
                }
                "cua.targeted_action" => {
                    let verified_epoch =
                        match self.enforce_control_lease(&req.id, "cua.targeted_action", p) {
                            Ok(ep) => ep,
                            Err(resp) => return resp,
                        };
                    let session_id = match optional_str(p, "session_id") {
                        Ok(v) => v
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let action = match require_non_empty_str(p, "action") {
                        Ok(s) => s.to_string(),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let target = if let Some(tv) = p.get("target").filter(|v| !v.is_null()) {
                        match serde_json::from_value::<ActionTarget>(tv.clone()) {
                            Ok(t) => t,
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'target': {err}"),
                                );
                            }
                        }
                    } else {
                        let pid_opt = match optional_u32(p, "pid") {
                            Ok(v) => v,
                            Err(msg) => {
                                return LocalIpcResponse::err(req.id, "invalid_params", msg);
                            }
                        };
                        let wid_opt = match optional_u64(p, "window_id") {
                            Ok(v) => v,
                            Err(msg) => {
                                return LocalIpcResponse::err(req.id, "invalid_params", msg);
                            }
                        };
                        match (pid_opt, wid_opt) {
                            (Some(pid), Some(window_id)) => ActionTarget::Window { pid, window_id },
                            _ => ActionTarget::default(),
                        }
                    };
                    let delivery = if let Some(dv) = p
                        .get("delivery")
                        .or_else(|| p.get("delivery_mode"))
                        .filter(|v| !v.is_null())
                    {
                        match serde_json::from_value::<InputDeliveryMode>(dv.clone()) {
                            Ok(d) => d,
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'delivery': {err}"),
                                );
                            }
                        }
                    } else {
                        InputDeliveryMode::Auto
                    };
                    let element_token = match optional_str(p, "element_token") {
                        Ok(v) => v
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        Err(msg) => {
                            return LocalIpcResponse::err(req.id, "invalid_params", msg);
                        }
                    };
                    let parse_opt_i32 = |key: &str| -> Result<Option<i32>, String> {
                        let Some(val) = p.get(key) else {
                            return Ok(None);
                        };
                        if val.is_null() {
                            return Ok(None);
                        }
                        let raw = val.as_i64().ok_or_else(|| {
                            format!("invalid integer parameter '{key}': got {val}")
                        })?;
                        i32::try_from(raw).map(Some).map_err(|_| {
                            format!("parameter '{key}' value {raw} out of i32 range")
                        })
                    };
                    let x = match parse_opt_i32("x") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let y = match parse_opt_i32("y") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let end_x = match parse_opt_i32("end_x") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let end_y = match parse_opt_i32("end_y") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let scroll_x = match parse_opt_i32("scroll_x") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let scroll_y = match parse_opt_i32("scroll_y") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let text = match optional_str(p, "text") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let key = match optional_str(p, "key") {
                        Ok(v) => v
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let modifiers = if let Some(mv) = p.get("modifiers").filter(|v| !v.is_null()) {
                        match serde_json::from_value::<Vec<String>>(mv.clone()) {
                            Ok(m) => m,
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'modifiers': {err}"),
                                );
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    let expected_frame_id = match optional_u64(p, "expected_frame_id") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let action_req = TargetedActionRequest {
                        session_id,
                        expected_override_epoch: Some(verified_epoch),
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
                    };
                    match self.cua_runtime.execute_targeted_action(&action_req).await {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => LocalIpcResponse::ok(req.id, val),
                            Err(err) => LocalIpcResponse::err(
                                req.id,
                                "serialization_failed",
                                err.to_string(),
                            ),
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, err.error_code(), err.to_string())
                        }
                    }
                }
                "cua.verify_state" => {
                    let session_id = match optional_str(p, "session_id") {
                        Ok(v) => v
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let pid = match require_u32(p, "pid") {
                        Ok(v) if v > 0 => v,
                        Ok(_) => {
                            return LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                "parameter 'pid' must be a positive process ID",
                            );
                        }
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let window_id = match require_u64(p, "window_id") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let predicates = match p.get("predicates") {
                        Some(pv) => match serde_json::from_value::<Vec<StatePredicateDto>>(pv.clone())
                        {
                            Ok(preds) => preds,
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'predicates': {err}"),
                                );
                            }
                        },
                        None => {
                            return LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                "missing required 'predicates' array",
                            );
                        }
                    };
                    let timeout_ms = match optional_u64(p, "timeout_ms") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let stable_samples = match optional_u32(p, "stable_samples") {
                        Ok(Some(v)) => match u8::try_from(v) {
                            Ok(s) => Some(s),
                            Err(_) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("parameter 'stable_samples' value {v} exceeds u8::MAX"),
                                );
                            }
                        },
                        Ok(None) => None,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let include_screenshot = match optional_bool(p, "include_screenshot") {
                        Ok(v) => v.unwrap_or(false),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let verify_req = VerifyStateRequest {
                        session_id,
                        pid,
                        window_id,
                        predicates,
                        timeout_ms,
                        stable_samples,
                        include_screenshot,
                    };
                    match self.cua_runtime.verify_state(&verify_req).await {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => LocalIpcResponse::ok(req.id, val),
                            Err(err) => LocalIpcResponse::err(
                                req.id,
                                "serialization_failed",
                                err.to_string(),
                            ),
                        },
                        Err(err) => {
                            LocalIpcResponse::err(req.id, err.error_code(), err.to_string())
                        }
                    }
                }
                "cua.presence" => match serde_json::to_value(self.cua_runtime.list_presence()) {
                    Ok(val) => LocalIpcResponse::ok(req.id, val),
                    Err(err) => {
                        LocalIpcResponse::err(req.id, "serialization_failed", err.to_string())
                    }
                },
                other => LocalIpcResponse::err(
                    req.id,
                    "method_not_found",
                    format!("unknown daemon IPC method '{other}'"),
                ),
            }
        })
    }
}

fn default_transfer_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FABUSHI_TRANSFER_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(home) = std::env::var_os("FABUSHI_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("transfers");
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if !home.is_empty() {
            return PathBuf::from(home).join(".fabushi").join("transfers");
        }
    }
    std::env::temp_dir().join("fabushi-transfers")
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

const STANDBY_REBIND_INTERVAL: Duration = Duration::from_secs(60);

fn is_ipc_endpoint_already_active(err: &RemoteEngineError) -> bool {
    match err {
        RemoteEngineError::Ipc(msg) => msg.contains("is already active"),
        RemoteEngineError::Io(io_err) => io_err.kind() == std::io::ErrorKind::AddrInUse,
        _ => false,
    }
}

async fn bind_ipc_server_with_standby<F>(
    endpoint: PathBuf,
    handler: Arc<dyn LocalIpcHandler>,
    mode: DaemonRunMode,
    standby_interval: Duration,
    shutdown_fut: F,
) -> EngineResult<Option<LocalIpcServer>>
where
    F: std::future::Future<Output = ()>,
{
    tokio::pin!(shutdown_fut);
    let mut logged_standby = false;
    loop {
        match LocalIpcServer::bind(endpoint.clone(), Arc::clone(&handler)).await {
            Ok(server) => {
                if logged_standby {
                    log_daemon_event(
                        "info",
                        "daemon_acquired_endpoint_after_standby",
                        serde_json::json!({
                            "endpoint": endpoint.display().to_string(),
                            "mode": format!("{mode:?}"),
                        }),
                    );
                }
                return Ok(Some(server));
            }
            Err(err)
                if mode != DaemonRunMode::Foreground && is_ipc_endpoint_already_active(&err) =>
            {
                if !logged_standby {
                    logged_standby = true;
                    log_daemon_event(
                        "info",
                        "daemon_standby_endpoint_owned",
                        serde_json::json!({
                            "endpoint": endpoint.display().to_string(),
                            "mode": format!("{mode:?}"),
                            "retry_interval_secs": standby_interval.as_secs(),
                        }),
                    );
                }
                tokio::select! {
                    _ = &mut shutdown_fut => {
                        return Ok(None);
                    }
                    _ = tokio::time::sleep(standby_interval) => {}
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonCliConfig {
    socket_override: Option<PathBuf>,
    mode: DaemonRunMode,
    status_only: bool,
    embedded: bool,
    host_bundle_id: Option<String>,
}

fn env_flag_truthy(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .map(|s| s.eq_ignore_ascii_case("1") || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("yes"))
        .unwrap_or(false)
}

fn parse_daemon_cli_args(
    args: &[String],
    env_embedded: Option<&str>,
    env_host_bundle_id: Option<&str>,
) -> Result<DaemonCliConfig, String> {
    let mut socket_override: Option<PathBuf> = None;
    let mut mode = DaemonRunMode::Foreground;
    let mut status_only = false;
    let mut embedded = env_flag_truthy(env_embedded);
    let mut host_bundle_id = env_host_bundle_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => {
                let Some(path) = args.get(i + 1) else {
                    return Err("--socket requires a path argument".to_string());
                };
                if path.trim().is_empty() {
                    return Err("--socket path must not be empty".to_string());
                }
                socket_override = Some(PathBuf::from(path));
                i += 2;
            }
            "--daemon" => {
                mode = DaemonRunMode::Daemon;
                i += 1;
            }
            "--agent" => {
                mode = DaemonRunMode::Agent;
                i += 1;
            }
            "--status" => {
                status_only = true;
                i += 1;
            }
            "--embedded" => {
                embedded = true;
                i += 1;
            }
            "--host-bundle-id" => {
                let Some(bundle) = args.get(i + 1) else {
                    return Err("--host-bundle-id requires a bundle identifier argument".to_string());
                };
                let trimmed = bundle.trim();
                if trimmed.is_empty() {
                    return Err("--host-bundle-id must not be empty".to_string());
                }
                host_bundle_id = Some(trimmed.to_string());
                i += 2;
            }
            other => {
                return Err(format!(
                    "unrecognized flag '{other}'; supported flags: --socket <path>, --daemon, --agent, --embedded, --host-bundle-id <id>, --status, --version"
                ));
            }
        }
    }

    Ok(DaemonCliConfig {
        socket_override,
        mode,
        status_only,
        embedded,
        host_bundle_id,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("fabushi-remote-daemon {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let env_embedded = std::env::var("FABUSHI_REMOTE_DAEMON_EMBEDDED").ok();
    let env_host_bundle = std::env::var("FABUSHI_REMOTE_DAEMON_HOST_BUNDLE_ID").ok();
    let cli = match parse_daemon_cli_args(&args, env_embedded.as_deref(), env_host_bundle.as_deref()) {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
    };
    let mode = cli.mode;
    let endpoint = cli.socket_override.unwrap_or_else(default_ipc_endpoint);

    if cli.status_only {
        let client = LocalIpcClient::new(endpoint);
        match client.call("status", serde_json::json!({})).await {
            Ok(resp) => {
                println!("{}", serde_json::to_string_pretty(&resp)?);
                return Ok(());
            }
            Err(err) => {
                eprintln!("daemon offline: {err}");
                std::process::exit(1);
            }
        }
    }

    let services: Arc<dyn LocalIpcHandler> = Arc::new(
        DaemonServices::new(mode, default_transfer_state_dir())?
            .with_embedded_context(cli.embedded, cli.host_bundle_id.clone()),
    );
    let Some(server) = bind_ipc_server_with_standby(
        endpoint.clone(),
        services,
        mode,
        STANDBY_REBIND_INTERVAL,
        wait_for_shutdown_signal(),
    )
    .await?
    else {
        log_daemon_event("info", "daemon_stopped_in_standby", serde_json::json!({}));
        return Ok(());
    };
    log_daemon_event(
        "info",
        "daemon_started",
        serde_json::json!({
            "endpoint": endpoint.display().to_string(),
            "mode": format!("{mode:?}"),
            "embedded": cli.embedded,
            "host_bundle_id": cli.host_bundle_id,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    );
    wait_for_shutdown_signal().await;
    server.shutdown();
    server.wait_stopped().await;
    log_daemon_event("info", "daemon_stopped", serde_json::json!({}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_remote_engine::audio::AudioBackend;
    use gpui_telegram_proto::remote_control_contracts::{
        LocalIpcEnvelope, RemoteControlMode, RemoteControllerKind,
    };
    use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;

    struct FailingAudioBackend;
    impl AudioBackend for FailingAudioBackend {
        fn set_mic_passthrough(&self, enabled: bool) -> EngineResult<()> {
            Err(RemoteEngineError::PermissionDenied(format!(
                "OS microphone capture permission denied while setting passthrough={enabled}"
            )))
        }
    }

    fn sample_session(id: &str) -> RemoteSessionDto {
        RemoteSessionDto {
            session_id: id.into(),
            controller_kind: RemoteControllerKind::OwnDevice,
            controller_name: "Alice MacBook".into(),
            controller_platform: "macos".into(),
            controller_id: "dev-alice".into(),
            target_node_id: "local:1".into(),
            target_device_id: "host-1".into(),
            mode: RemoteControlMode::Desktop,
            started_at_ms: 0,
            last_activity_ms: 0,
            active_tool: None,
            relay_mode: TailnetRelayMode::DirectUdp,
            rtt_ms: Some(3),
            fps: Some(60),
            ..Default::default()
        }
    }

    #[test]
    fn default_transfer_state_dir_is_persistent_under_fabushi_home() {
        let dir = default_transfer_state_dir();
        let display = dir.to_string_lossy();
        assert!(
            !display.contains(&format!("fabushi-transfers-{}", std::process::id())),
            "transfer state dir must not be ephemeral per-PID temp path: {display}"
        );
        assert!(
            dir.ends_with("transfers") || display.contains(".fabushi"),
            "expected persistent transfers dir under ~/.fabushi/transfers, got: {display}"
        );
    }

    #[tokio::test]
    async fn daemon_ipc_roundtrip_and_terminal_lifecycle() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("daemon.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Agent, state_dir, hub)
                .expect("services"),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind daemon ipc");
        let client = LocalIpcClient::new(sock);

        let st: LocalIpcEnvelope<serde_json::Value> = client
            .call_typed("status", serde_json::json!({}))
            .await
            .expect("status");
        assert!(st.success);
        assert_eq!(st.data.as_ref().unwrap()["mode"], "agent");

        let created = client
            .call("lterm.new", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.new");
        assert!(created.success);

        let has = client
            .call("lterm.has", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.has");
        assert_eq!(has.data.as_ref().unwrap()["exists"], true);

        let exec_res = client
            .call(
                "lterm.exec",
                serde_json::json!({ "name": "dterm", "command": "echo daemon_ok", "timeout_ms": 5000 }),
            )
            .await
            .expect("lterm.exec");
        assert!(exec_res.success);
        assert_eq!(exec_res.data.as_ref().unwrap()["exit_code"], 0);
        assert!(exec_res.data.as_ref().unwrap()["output"]
            .as_str()
            .unwrap_or("")
            .contains("daemon_ok"));

        let killed = client
            .call("lterm.kill", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.kill");
        assert_eq!(killed.data.as_ref().unwrap()["killed"], true);

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_enforces_kill_switch_preemption_across_all_privileged_methods() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("preempt.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Daemon, state_dir, Arc::clone(&hub))
                .expect("services"),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        let mouse_payload = serde_json::json!({
            "action": "click",
            "x": 100,
            "y": 100,
            "relative": false,
        });
        let keyboard_payload = serde_json::json!({
            "action": "type",
            "text": "hello",
            "modifiers": [],
        });

        // 1. Without an active control session, privileged actions MUST fail closed with "preempted".
        for (method, params) in [
            ("input.mouse", mouse_payload.clone()),
            ("input.keyboard", keyboard_payload.clone()),
            ("power.action", serde_json::json!({ "kind": "lock" })),
            (
                "ax.action",
                serde_json::json!({ "element_id": "headless-root", "action": "focus" }),
            ),
            ("display.privacy", serde_json::json!({ "enabled": true })),
        ] {
            let resp = client.call(method, params).await.expect("ipc call");
            assert!(!resp.success, "{method} must fail without active lease");
            assert_eq!(
                resp.error.as_ref().map(|e| e.code.as_str()),
                Some("preempted"),
                "{method} must return preempted code"
            );
        }

        // 2. Acquire an exclusive lease -> privileged actions succeed.
        let acquired = client
            .call(
                "sessions.acquire_lease",
                serde_json::to_value(sample_session("sess-human-1")).unwrap(),
            )
            .await
            .expect("acquire lease");
        assert!(acquired.success, "acquire_lease failed: {:?}", acquired.error);
        let lease_epoch = acquired.data.as_ref().unwrap()["override_epoch"]
            .as_u64()
            .unwrap();

        let ok_mouse = client
            .call("input.mouse", mouse_payload.clone())
            .await
            .expect("mouse");
        assert!(ok_mouse.success, "mouse should succeed under active lease");
        let ok_priv = client
            .call("display.privacy", serde_json::json!({ "enabled": true }))
            .await
            .expect("privacy");
        assert!(ok_priv.success);
        assert_eq!(ok_priv.data.as_ref().unwrap()["privacy_screen"], true);

        // 3. Stale override_epoch is rejected even while session exists.
        let stale = client
            .call(
                "display.privacy",
                serde_json::json!({ "enabled": false, "override_epoch": lease_epoch + 99 }),
            )
            .await
            .expect("stale epoch");
        assert!(!stale.success);
        assert_eq!(stale.error.as_ref().unwrap().code, "preempted");

        // 4. Local user bumps override epoch (user grabbed local mouse/keyboard) -> blocked immediately!
        hub.bump_user_override();
        let blocked_after_override = client
            .call("input.keyboard", keyboard_payload.clone())
            .await
            .expect("keyboard after override");
        assert!(!blocked_after_override.success);
        assert_eq!(
            blocked_after_override.error.as_ref().unwrap().code,
            "preempted"
        );

        // 5. Re-register, then invoke kill-switch `sessions.disconnect_all` -> ALL privileged actions blocked!
        let rereg = client
            .call(
                "sessions.register",
                serde_json::to_value(sample_session("sess-human-2")).unwrap(),
            )
            .await
            .expect("re-register");
        assert!(rereg.success);

        let kill_resp = client
            .call("sessions.disconnect_all", serde_json::json!({}))
            .await
            .expect("disconnect_all");
        assert!(kill_resp.success);
        assert_eq!(kill_resp.data.as_ref().unwrap()["disconnected"], 2);

        for (method, params) in [
            ("input.mouse", mouse_payload),
            ("input.keyboard", keyboard_payload),
            ("power.action", serde_json::json!({ "kind": "lock" })),
            (
                "ax.action",
                serde_json::json!({ "element_id": "headless-root", "action": "focus" }),
            ),
            ("display.privacy", serde_json::json!({ "enabled": false })),
            ("audio.mic_passthrough", serde_json::json!({ "enabled": true })),
        ] {
            let resp = client.call(method, params).await.expect("post-kill call");
            assert!(
                !resp.success,
                "{method} MUST remain blocked after sessions.disconnect_all"
            );
            assert_eq!(resp.error.as_ref().unwrap().code, "preempted");
        }

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_fails_closed_on_typo_booleans_overflowing_u32_and_mic_errors() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("strict.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let mut svc =
            DaemonServices::with_control_hub(DaemonRunMode::Daemon, state_dir, Arc::clone(&hub))
                .expect("services");
        svc.audio = Arc::new(AudioPipeline::with_backend(Arc::new(FailingAudioBackend)));
        let services = Arc::new(svc);
        let handler: Arc<dyn LocalIpcHandler> = services.clone();
        let server = LocalIpcServer::bind(sock.clone(), handler)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        // Register active session so validation & backend error paths are reached.
        let reg = client
            .call(
                "sessions.register",
                serde_json::to_value(sample_session("sess-strict-1")).unwrap(),
            )
            .await
            .expect("register");
        assert!(reg.success);

        // Turn privacy screen ON cleanly.
        let on_resp = client
            .call("display.privacy", serde_json::json!({ "enabled": true }))
            .await
            .expect("privacy on");
        assert!(on_resp.success);
        assert!(services.display_privacy.is_privacy_screen_enabled());

        // Typo `{"enable": true}` or string `"true"` or missing `enabled` MUST fail closed
        // and MUST NOT silently turn privacy screen OFF!
        for bad_payload in [
            serde_json::json!({ "enable": true }),
            serde_json::json!({ "enabled": "true" }),
            serde_json::json!({ "enabled": 1 }),
            serde_json::json!({}),
        ] {
            let resp = client
                .call("display.privacy", bad_payload)
                .await
                .expect("bad privacy call");
            assert!(!resp.success, "malformed bool must fail closed");
            assert_eq!(resp.error.as_ref().unwrap().code, "invalid_params");
            assert!(
                services.display_privacy.is_privacy_screen_enabled(),
                "privacy screen MUST stay enabled on invalid params"
            );
        }

        // Same strict bool validation for `input.relative_mouse`.
        let bad_rel = client
            .call("input.relative_mouse", serde_json::json!({ "enable": true }))
            .await
            .expect("bad relative_mouse");
        assert!(!bad_rel.success);
        assert_eq!(bad_rel.error.as_ref().unwrap().code, "invalid_params");

        // Overflowing u64 `display_index` (e.g. 2^32) MUST NOT wrap around to display 0!
        let overflow_idx = (u32::MAX as u64) + 1;
        let bad_switch = client
            .call(
                "display.switch",
                serde_json::json!({ "display_index": overflow_idx }),
            )
            .await
            .expect("overflow display.switch");
        assert!(!bad_switch.success);
        assert_eq!(bad_switch.error.as_ref().unwrap().code, "invalid_params");

        let bad_capture = client
            .call(
                "screen.capture",
                serde_json::json!({ "display_index": overflow_idx }),
            )
            .await
            .expect("overflow screen.capture");
        assert!(!bad_capture.success);
        assert_eq!(bad_capture.error.as_ref().unwrap().code, "invalid_params");

        // `audio.mic_passthrough` MUST propagate AudioPipeline errors instead of swallowing them!
        let mic_err = client
            .call("audio.mic_passthrough", serde_json::json!({ "enabled": true }))
            .await
            .expect("mic passthrough");
        assert!(
            !mic_err.success,
            "audio.mic_passthrough MUST propagate backend failure"
        );
        assert_eq!(mic_err.error.as_ref().unwrap().code, "audio_failed");
        assert!(
            mic_err
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("permission denied"),
            "unexpected mic error message: {:?}",
            mic_err.error
        );
        assert!(!services.audio.is_mic_passthrough_enabled());

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_agent_standby_waits_for_owner_release_without_crashing() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("standby.sock");
        let state_dir1 = tmp.path().join("t1");
        let state_dir2 = tmp.path().join("t2");
        let svc1: Arc<dyn LocalIpcHandler> = Arc::new(
            DaemonServices::with_control_hub(
                DaemonRunMode::Foreground,
                state_dir1,
                Arc::new(RemoteControlHub::new()),
            )
            .expect("svc1"),
        );
        let svc2: Arc<dyn LocalIpcHandler> = Arc::new(
            DaemonServices::with_control_hub(
                DaemonRunMode::Agent,
                state_dir2,
                Arc::new(RemoteControlHub::new()),
            )
            .expect("svc2"),
        );

        let owner = LocalIpcServer::bind(sock.clone(), svc1)
            .await
            .expect("owner bind");

        let sock_for_standby = sock.clone();
        let standby_task = tokio::spawn(async move {
            bind_ipc_server_with_standby(
                sock_for_standby,
                svc2,
                DaemonRunMode::Agent,
                Duration::from_millis(25),
                std::future::pending::<()>(),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !standby_task.is_finished(),
            "agent must remain passively parked in standby while desktop owns ipc.sock"
        );

        owner.shutdown();
        owner.wait_stopped().await;

        let acquired = tokio::time::timeout(Duration::from_secs(3), standby_task)
            .await
            .expect("standby should acquire socket once owner exits")
            .expect("join")
            .expect("bind ok")
            .expect("server acquired");

        let client = LocalIpcClient::new(sock);
        let resp = client.call("status", serde_json::json!({})).await.expect("status");
        assert!(resp.success);
        assert_eq!(resp.data.as_ref().unwrap()["mode"], "agent");

        acquired.shutdown();
        acquired.wait_stopped().await;
    }

    #[test]
    fn daemon_cli_parses_embedded_flags_and_env_without_breaking_modes() {
        let args = vec![
            "fabushi-remote-daemon".into(),
            "--agent".into(),
            "--embedded".into(),
            "--host-bundle-id".into(),
            "com.fabushi.desktop".into(),
            "--socket".into(),
            "/tmp/fabushi-test.sock".into(),
        ];
        let cfg = parse_daemon_cli_args(&args, None, None).expect("parse ok");
        assert_eq!(cfg.mode, DaemonRunMode::Agent);
        assert!(cfg.embedded);
        assert_eq!(cfg.host_bundle_id.as_deref(), Some("com.fabushi.desktop"));
        assert_eq!(
            cfg.socket_override.as_deref(),
            Some(std::path::Path::new("/tmp/fabushi-test.sock"))
        );

        let env_cfg = parse_daemon_cli_args(
            &["fabushi-remote-daemon".into(), "--daemon".into()],
            Some("1"),
            Some("com.fabushi.app"),
        )
        .expect("env parse ok");
        assert_eq!(env_cfg.mode, DaemonRunMode::Daemon);
        assert!(env_cfg.embedded);
        assert_eq!(env_cfg.host_bundle_id.as_deref(), Some("com.fabushi.app"));

        assert!(
            parse_daemon_cli_args(
                &["fabushi-remote-daemon".into(), "--host-bundle-id".into()],
                None,
                None
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn daemon_cua_v2_ipc_methods_and_unified_kill_switch() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("cua_v2.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Agent, state_dir, Arc::clone(&hub))
                .expect("services")
                .with_embedded_context(true, Some("com.fabushi.desktop".into())),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        // Status reports embedded TCC context cleanly.
        let status = client.call("status", serde_json::json!({})).await.expect("status");
        assert!(status.success);
        assert_eq!(status.data.as_ref().unwrap()["embedded"], true);
        assert_eq!(
            status.data.as_ref().unwrap()["host_bundle_id"],
            "com.fabushi.desktop"
        );

        // 1. Read-only cua.capabilities / cua.list_apps / cua.list_windows / cua.presence work without a control lease.
        let caps = client
            .call("cua.capabilities", serde_json::json!({}))
            .await
            .expect("cua.capabilities");
        assert!(caps.success, "capabilities failed: {:?}", caps.error);
        assert!(caps.data.as_ref().unwrap().get("os").is_some());

        let apps = client
            .call("cua.list_apps", serde_json::json!({}))
            .await
            .expect("cua.list_apps");
        assert!(apps.success, "list_apps failed: {:?}", apps.error);

        let wins = client
            .call("cua.list_windows", serde_json::json!({}))
            .await
            .expect("cua.list_windows");
        assert!(wins.success, "list_windows failed: {:?}", wins.error);
        let first_win = wins.data.as_ref().unwrap().as_array().unwrap()[0].clone();
        let pid = first_win["pid"].as_u64().unwrap() as u32;
        let window_id = first_win["window_id"].as_u64().unwrap();

        let snap_resp = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "max_depth": 6,
                    "include_screenshot": false
                }),
            )
            .await
            .expect("cua.get_window_state");
        assert!(snap_resp.success, "get_window_state failed: {:?}", snap_resp.error);
        let snap_data = snap_resp.data.as_ref().unwrap();
        let frame_id = snap_data["frame_id"].as_u64().unwrap();
        let token = snap_data["tree"]["element_token"]
            .as_str()
            .expect("element_token minted")
            .to_string();

        let verify_resp = client
            .call(
                "cua.verify_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "predicates": [{ "kind": "window_exists" }],
                    "timeout_ms": 500,
                    "stable_samples": 1
                }),
            )
            .await
            .expect("cua.verify_state");
        assert!(verify_resp.success, "verify_state failed: {:?}", verify_resp.error);
        assert_eq!(verify_resp.data.as_ref().unwrap()["outcome"], "satisfied");

        let presence_resp = client
            .call("cua.presence", serde_json::json!({}))
            .await
            .expect("cua.presence");
        assert!(presence_resp.success);
        assert!(presence_resp.data.as_ref().unwrap().is_array());

        // 2. cua.targeted_action MUST fail closed with "preempted" without an active lease.
        let blocked_no_lease = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id
                }),
            )
            .await
            .expect("targeted without lease");
        assert!(!blocked_no_lease.success);
        assert_eq!(blocked_no_lease.error.as_ref().unwrap().code, "preempted");

        // 3. Acquire lease -> valid semantic targeted_action succeeds, while stale token / frame mismatch / unsupported background pixel delivery return exact error codes!
        let acq = client
            .call(
                "sessions.acquire_lease",
                serde_json::to_value(sample_session("sess-cua-1")).unwrap(),
            )
            .await
            .expect("acquire lease");
        assert!(acq.success);

        let ok_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id
                }),
            )
            .await
            .expect("valid targeted action");
        assert!(ok_act.success, "targeted action failed: {:?}", ok_act.error);

        let stale_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": "sdeadbeef:99"
                }),
            )
            .await
            .expect("stale token");
        assert!(!stale_act.success);
        assert_eq!(
            stale_act.error.as_ref().unwrap().code,
            "stale_element_token"
        );

        let mismatch_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id + 999
                }),
            )
            .await
            .expect("frame mismatch");
        assert!(!mismatch_act.success);
        assert_eq!(mismatch_act.error.as_ref().unwrap().code, "frame_mismatch");

        let unsupported_bg = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "desktop", "display_id": "primary" },
                    "delivery": "background",
                    "action": "click",
                    "x": 100,
                    "y": 100
                }),
            )
            .await
            .expect("unsupported background delivery");
        assert!(!unsupported_bg.success);
        assert_eq!(
            unsupported_bg.error.as_ref().unwrap().code,
            "unsupported_delivery"
        );

        // Verify capture_mode + crop_bounds forwarding and fail-closed validation on cua.get_window_state.
        let vision_snap = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "capture_mode": "vision",
                    "crop_bounds": [0, 0, 120, 80]
                }),
            )
            .await
            .expect("vision get_window_state");
        assert!(
            vision_snap.success,
            "vision capture_mode failed: {:?}",
            vision_snap.error
        );
        let vision_data = vision_snap.data.as_ref().unwrap();
        assert!(vision_data["tree"].is_null());
        assert!(vision_data["frame_data_url"].is_string());

        let bad_capture = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "capture_mode": "unsupported_mode"
                }),
            )
            .await
            .expect("invalid capture_mode");
        assert!(!bad_capture.success);
        assert_eq!(bad_capture.error.as_ref().unwrap().code, "invalid_params");

        // Verify Window + Background raw drag & scroll forwarding via JSON-RPC.
        let bg_drag = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "drag",
                    "x": 15,
                    "y": 25,
                    "end_x": 115,
                    "end_y": 125
                }),
            )
            .await
            .expect("window background drag");
        assert!(
            bg_drag.success,
            "window background drag failed: {:?}",
            bg_drag.error
        );

        let bg_scroll = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "scroll",
                    "x": 40,
                    "y": 50,
                    "scroll_x": 0,
                    "scroll_y": -4
                }),
            )
            .await
            .expect("window background scroll");
        assert!(
            bg_scroll.success,
            "window background scroll failed: {:?}",
            bg_scroll.error
        );

        // 4. Unified Kill-Switch (`sessions.disconnect_all`) immediately blocks cua.targeted_action!
        let kill = client
            .call("sessions.disconnect_all", serde_json::json!({}))
            .await
            .expect("disconnect_all");
        assert!(kill.success);

        let post_kill = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "desktop", "display_id": "primary" },
                    "delivery": "foreground",
                    "action": "click",
                    "x": 100,
                    "y": 100
                }),
            )
            .await
            .expect("post-kill targeted action");
        assert!(!post_kill.success);
        assert_eq!(post_kill.error.as_ref().unwrap().code, "preempted");

        server.shutdown();
        server.wait_stopped().await;
    }
}
