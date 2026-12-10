//! Local IPC daemon services (`DaemonServices`) and passive-standby socket binding.
//!
//! Preserves 100% of existing `fabushi-remote-daemon` Unix Domain Socket / Windows Named Pipe
//! RPC behavior and shares its underlying `RemoteControlHub`, `FabushiCuaRuntime`, capture,
//! input, clipboard, and file transfer engines with the `fabushi-guestd` HTTP/WS server.

use crate::cli::DaemonRunMode;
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
use fabushi_remote_engine::ipc::{BoxFuture, LocalIpcHandler, LocalIpcServer};
use fabushi_remote_engine::power::PowerManager;
use fabushi_remote_engine::terminal::{PtyMuxServer, handle_terminal_ipc_method};
use fabushi_remote_engine::verify_state::VerifyStateRequest;
use fabushi_remote_engine::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, InputDeliveryMode, RichCuaAction, StatePredicateDto, WindowCaptureMode,
};
use gpui_telegram_proto::remote_control_contracts::{
    ClipboardPayloadDto, LocalIpcRequest, LocalIpcResponse, PowerActionKind, RemoteSessionDto,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STANDBY_REBIND_INTERVAL: Duration = Duration::from_secs(60);

pub fn log_daemon_event(level: &str, event: &str, details: Value) {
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

/// Pluggable dispatcher enabling an embedding host (or local browser runtime) to serve all 7
/// canonical `browser.*` IPC methods through [`DaemonServices`].
pub trait DaemonBrowserRpcDispatcher: Send + Sync + 'static {
    fn handle_browser_rpc(
        &self,
        method: &str,
        params: Value,
    ) -> BoxFuture<'_, Result<Value, (String, String)>>;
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
    browser_rpc: parking_lot::RwLock<Option<Arc<dyn DaemonBrowserRpcDispatcher>>>,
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
            browser_rpc: parking_lot::RwLock::new(None),
        })
    }

    pub fn headless(mode: DaemonRunMode, state_dir: PathBuf) -> EngineResult<Self> {
        let control_hub = Arc::new(RemoteControlHub::new());
        let host_id = format!("guest-headless-{}", std::process::id());
        let capture = Arc::new(ScreenCaptureEngine::headless());
        let input = Arc::new(NativeInputEngine::headless());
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
            clipboard: Arc::new(ClipboardSyncEngine::headless(host_id)),
            display_privacy: Arc::new(DisplayPrivacyManager::new()),
            accessibility,
            cua_runtime,
            audio: Arc::new(AudioPipeline::new()),
            file_transfer: Arc::new(FileTransferManager::new(state_dir)?),
            browser_rpc: parking_lot::RwLock::new(None),
        })
    }

    pub fn with_embedded_context(mut self, embedded: bool, host_bundle_id: Option<String>) -> Self {
        self.embedded = embedded;
        self.host_bundle_id = host_bundle_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn with_browser_dispatcher(
        self,
        dispatcher: Arc<dyn DaemonBrowserRpcDispatcher>,
    ) -> Self {
        self.set_browser_dispatcher(Some(dispatcher));
        self
    }

    pub fn set_browser_dispatcher(
        &self,
        dispatcher: Option<Arc<dyn DaemonBrowserRpcDispatcher>>,
    ) {
        *self.browser_rpc.write() = dispatcher;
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
                        Ok(dto) => {
                            match self.control_hub.acquire_exclusive_lease(dto, allow_preempt_ai) {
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
                            }
                        }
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
                    Err(err) => {
                        LocalIpcResponse::err(req.id, "display_list_failed", err.to_string())
                    }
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
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "capture_failed", err.to_string())
                        }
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
                                Err(err) => LocalIpcResponse::err(
                                    req.id,
                                    "clipboard_failed",
                                    err.to_string(),
                                ),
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
                                Err(err) => LocalIpcResponse::err(
                                    req.id,
                                    "clipboard_failed",
                                    err.to_string(),
                                ),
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
                                Err(err) => LocalIpcResponse::err(
                                    req.id,
                                    "clipboard_failed",
                                    err.to_string(),
                                ),
                            }
                        } else {
                            LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                "missing clipboard content",
                            )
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
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "display_failed", err.to_string())
                        }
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
                        Err(err) => {
                            LocalIpcResponse::err(req.id, "privacy_failed", err.to_string())
                        }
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
                    let since = match optional_str(p, "since") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let query = match optional_str(p, "query") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let tree_format = match optional_str(p, "tree_format") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let include_accessibility_tree = p
                        .get("include_accessibility_tree")
                        .and_then(|v| v.as_bool());
                    let max_image_dimension = match optional_u32(p, "max_image_dimension") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let state_req = WindowStateRequest {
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
                    let rich_action = if let Some(rv) = p.get("rich_action").filter(|v| !v.is_null())
                    {
                        match serde_json::from_value::<RichCuaAction>(rv.clone()) {
                            Ok(r) => Some(r),
                            Err(err) => {
                                return LocalIpcResponse::err(
                                    req.id,
                                    "invalid_params",
                                    format!("invalid 'rich_action': {err}"),
                                );
                            }
                        }
                    } else {
                        None
                    };
                    let action = match optional_str(p, "action") {
                        Ok(Some(s)) if !s.trim().is_empty() => s.to_string(),
                        Ok(_) if rich_action.is_some() => "rich_action".to_string(),
                        Ok(_) => {
                            return LocalIpcResponse::err(
                                req.id,
                                "invalid_params",
                                "missing non-empty 'action' or 'rich_action'",
                            );
                        }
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
                        i32::try_from(raw)
                            .map(Some)
                            .map_err(|_| format!("parameter '{key}' value {raw} out of i32 range"))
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
                    let som_id = match optional_u32(p, "som_id") {
                        Ok(v) => v,
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let capture_id = match optional_str(p, "capture_id") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let coord_space = match optional_str(p, "coord_space") {
                        Ok(v) => v.map(ToString::to_string),
                        Err(msg) => return LocalIpcResponse::err(req.id, "invalid_params", msg),
                    };
                    let include_post_screenshot =
                        p.get("include_post_screenshot").and_then(|v| v.as_bool());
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
                        som_id,
                        capture_id,
                        coord_space,
                        include_post_screenshot,
                        rich_action,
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
                "cua.invoke_menu"
                | "cua.window_manage"
                | "cua.launch_app"
                | "cua.kill_app"
                | "cua.clipboard_read"
                | "cua.clipboard_write" => {
                    let verified_epoch = match self.enforce_control_lease(&req.id, &req.method, p) {
                        Ok(ep) => ep,
                        Err(resp) => return resp,
                    };
                    let session_id = optional_str(p, "session_id")
                        .ok()
                        .flatten()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let pid = optional_u32(p, "pid").ok().flatten();
                    let window_id = optional_u64(p, "window_id").ok().flatten();
                    let target = match (pid, window_id) {
                        (Some(p_id), Some(w_id)) => ActionTarget::Window {
                            pid: p_id,
                            window_id: w_id,
                        },
                        _ => ActionTarget::default(),
                    };
                    let rich_action = match req.method.as_str() {
                        "cua.invoke_menu" => RichCuaAction::InvokeMenu {
                            path: p
                                .get("path")
                                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                                .unwrap_or_default(),
                        },
                        "cua.window_manage" => RichCuaAction::WindowManage {
                            op: p
                                .get("op")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            x: p.get("x").and_then(|v| v.as_i64()).and_then(|v| i32::try_from(v).ok()),
                            y: p.get("y").and_then(|v| v.as_i64()).and_then(|v| i32::try_from(v).ok()),
                            width: p.get("width").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok()),
                            height: p.get("height").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok()),
                        },
                        "cua.launch_app" => RichCuaAction::LaunchApp {
                            target: p
                                .get("target")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            args: p
                                .get("args")
                                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                                .unwrap_or_default(),
                            urls: p
                                .get("urls")
                                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                                .unwrap_or_default(),
                        },
                        "cua.kill_app" => RichCuaAction::KillApp {
                            pid,
                            bundle_id: p
                                .get("bundle_id")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                        },
                        "cua.clipboard_read" => RichCuaAction::ClipboardRead {
                            include_text: p
                                .get("include_text")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(true),
                        },
                        _ => RichCuaAction::ClipboardWrite {
                            text: p.get("text").and_then(|v| v.as_str()).map(ToString::to_string),
                            image_path: p
                                .get("image_path")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            file_path: p
                                .get("file_path")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                        },
                    };
                    let action_req = TargetedActionRequest {
                        session_id,
                        expected_override_epoch: Some(verified_epoch),
                        target,
                        delivery: InputDeliveryMode::Auto,
                        action: req.method.trim_start_matches("cua.").to_string(),
                        rich_action: Some(rich_action),
                        ..TargetedActionRequest::default()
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
                        Some(pv) => {
                            match serde_json::from_value::<Vec<StatePredicateDto>>(pv.clone()) {
                                Ok(preds) => preds,
                                Err(err) => {
                                    return LocalIpcResponse::err(
                                        req.id,
                                        "invalid_params",
                                        format!("invalid 'predicates': {err}"),
                                    );
                                }
                            }
                        }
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
                "browser.status"
                | "browser.spaces"
                | "browser.tabs"
                | "browser.snapshot"
                | "browser.run"
                | "browser.js"
                | "browser.code"
                | "browser.emergency_stop" => {
                    self.handle_browser_ipc(&req.id, req.method.as_str(), p)
                        .await
                }
                other => LocalIpcResponse::err(
                    req.id,
                    "method_not_found",
                    format!("unknown daemon IPC method '{other}'"),
                ),
            }
        })
    }
}

const DAEMON_UNTRUSTED_BROWSER_FIELDS: &[&str] = &[
    "allowedRoots",
    "allowed_roots",
    "approveNode",
    "approve_node",
    "rejectNode",
    "reject_node",
    "activeTurnOwner",
    "active_turn_owner",
    "userControlled",
    "user_controlled",
    "costCredits",
    "cost_credits",
    "walletBalance",
    "wallet_balance",
    "approvalThreshold",
    "approval_threshold",
    "agentsCreditsAllowed",
    "agents_credits_allowed",
    "permissionSet",
    "permission_set",
    "permissions",
    "grantPermissions",
    "grant_permissions",
    "preApproved",
    "pre_approved",
    "preApprovedByCaller",
    "pre_approved_by_caller",
    "approvalDecision",
    "approval_decision",
    "bypassPolicy",
    "bypass_policy",
    "skipGuard",
    "skip_guard",
    "allowlistOverride",
    "allowlist_override",
    "originPolicyOverride",
    "origin_policy_override",
    "ownershipOverride",
    "ownership_override",
];

fn scan_daemon_untrusted_browser_keys(val: &Value, path: &str) -> Result<(), (String, String)> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if DAEMON_UNTRUSTED_BROWSER_FIELDS
                    .iter()
                    .any(|forbidden| forbidden.eq_ignore_ascii_case(k))
                {
                    return Err((
                        "permission_denied".to_string(),
                        format!(
                            "rejected untrusted privilege/ownership field '{k}' at '{path}'"
                        ),
                    ));
                }
                let next = format!("{path}.{k}");
                scan_daemon_untrusted_browser_keys(v, &next)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                scan_daemon_untrusted_browser_keys(item, &format!("{path}[{idx}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn probe_daemon_extension_bridge_discovery() -> Value {
    let path = std::env::var_os("FABUSHI_CONFIG_DIR")
        .or_else(|| std::env::var_os("FABUSHI_HOME"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".fabushi"))
        })
        .map(|dir| dir.join("extension_bridge.json"));
    let Some(path) = path else {
        return serde_json::json!({ "present": false });
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return serde_json::json!({ "present": false, "path": path.display().to_string() });
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return serde_json::json!({
            "present": true,
            "valid": false,
            "path": path.display().to_string()
        });
    };
    serde_json::json!({
        "present": true,
        "valid": true,
        "path": path.display().to_string(),
        "port": parsed.get("port").cloned().unwrap_or(Value::Null),
        "ws_url": parsed.get("ws_url").cloned().unwrap_or(Value::Null),
        "host_id": parsed.get("host_id").cloned().unwrap_or(Value::Null),
        "updated_at": parsed.get("updated_at").cloned().unwrap_or(Value::Null),
    })
}

impl DaemonServices {
    async fn handle_browser_ipc(
        &self,
        req_id: &str,
        method: &str,
        params: &Value,
    ) -> LocalIpcResponse {
        let normalized = match params {
            Value::Null => serde_json::json!({}),
            Value::Object(_) => params.clone(),
            _ => {
                return LocalIpcResponse::err(
                    req_id,
                    "invalid_params",
                    format!("method '{method}' requires a JSON object payload"),
                );
            }
        };
        if let Err((code, msg)) = scan_daemon_untrusted_browser_keys(&normalized, method) {
            return LocalIpcResponse::err(req_id, code, msg);
        }

        let attached = self.browser_rpc.read().clone();
        if let Some(dispatcher) = attached {
            return match dispatcher.handle_browser_rpc(method, normalized).await {
                Ok(val) => LocalIpcResponse::ok(req_id, val),
                Err((code, msg)) => LocalIpcResponse::err(req_id, code, msg),
            };
        }

        const DAEMON_BROWSER_REMEDIATION: &str = "No local Fabushi Browser runtime is attached to standalone fabushi-remote-daemon. Start Fabushi Desktop (which hosts built-in CEF + TaskSpaces + ExtensionHub on the local IPC socket), attach a DaemonBrowserRpcDispatcher, or pass '--remote' to route through /api/v1/fabushi/rpc.";

        match method {
            "browser.status" => LocalIpcResponse::ok(
                req_id,
                serde_json::json!({
                    "ok": true,
                    "version": "2.41.0",
                    "service": "fabushi-remote-daemon",
                    "backend": "daemon_standalone",
                    "cef_available": false,
                    "connected": false,
                    "shared_tabs": [],
                    "spaces": [],
                    "local_discovery": probe_daemon_extension_bridge_discovery(),
                    "remediation": DAEMON_BROWSER_REMEDIATION,
                }),
            ),
            "browser.emergency_stop" => {
                let reason = optional_str(&normalized, "reason")
                    .ok()
                    .flatten()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Emergency stop triggered via daemon local IPC")
                    .chars()
                    .take(256)
                    .collect::<String>();
                log_daemon_event(
                    "warn",
                    "browser_emergency_stop",
                    serde_json::json!({
                        "req_id": req_id,
                        "reason": reason,
                        "cef_available": false,
                    }),
                );
                LocalIpcResponse::ok(
                    req_id,
                    serde_json::json!({
                        "ok": true,
                        "affected_sessions": 0,
                        "affected_extension_sessions": 0,
                        "affected_cef_sessions": 0,
                        "cef_available": false,
                        "reason": reason,
                    }),
                )
            }
            "browser.spaces" => {
                let action = optional_str(&normalized, "action")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "list".to_string());
                if !matches!(
                    action.as_str(),
                    "list" | "create" | "claim" | "hand_off" | "hand-off" | "handoff"
                        | "take_over" | "take-over" | "takeover" | "finish" | "close"
                ) {
                    return LocalIpcResponse::err(
                        req_id,
                        "invalid_params",
                        format!("unknown browser.spaces action '{action}'"),
                    );
                }
                LocalIpcResponse::err(
                    req_id,
                    "browser_unavailable",
                    format!("cannot execute 'browser.spaces' ({action}): {DAEMON_BROWSER_REMEDIATION}"),
                )
            }
            "browser.tabs" => LocalIpcResponse::err(
                req_id,
                "browser_unavailable",
                format!("cannot execute 'browser.tabs': {DAEMON_BROWSER_REMEDIATION}"),
            ),
            "browser.snapshot" => {
                let scope = optional_str(&normalized, "scope")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_ascii_lowercase().replace('-', "_"))
                    .unwrap_or_else(|| "viewport".to_string());
                if !matches!(scope.as_str(), "viewport" | "full_page" | "subtree") {
                    return LocalIpcResponse::err(
                        req_id,
                        "invalid_params",
                        format!("invalid browser.snapshot scope '{scope}'"),
                    );
                }
                if scope == "subtree"
                    && optional_str(&normalized, "root_ref")
                        .ok()
                        .flatten()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                {
                    return LocalIpcResponse::err(
                        req_id,
                        "invalid_params",
                        "browser.snapshot with scope='subtree' requires non-empty 'root_ref'",
                    );
                }
                LocalIpcResponse::err(
                    req_id,
                    "browser_unavailable",
                    format!("cannot execute 'browser.snapshot': {DAEMON_BROWSER_REMEDIATION}"),
                )
            }
            "browser.run" => {
                let raw = normalized.get("request").unwrap_or(&normalized);
                let has_steps = raw
                    .get("steps")
                    .and_then(Value::as_array)
                    .is_some_and(|s| !s.is_empty())
                    || raw.as_array().is_some_and(|s| !s.is_empty());
                if !has_steps {
                    return LocalIpcResponse::err(
                        req_id,
                        "invalid_params",
                        "browser.run requires a non-empty 'steps' array",
                    );
                }
                LocalIpcResponse::err(
                    req_id,
                    "browser_unavailable",
                    format!("cannot execute 'browser.run': {DAEMON_BROWSER_REMEDIATION}"),
                )
            }
            "browser.js" | "browser.code" => {
                let code = normalized
                    .get("code")
                    .or_else(|| normalized.get("script"))
                    .or_else(|| normalized.get("source"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if code.is_empty() {
                    return LocalIpcResponse::err(
                        req_id,
                        "invalid_params",
                        "browser.js requires a non-empty 'code' (or 'script') string",
                    );
                }
                LocalIpcResponse::err(
                    req_id,
                    "browser_unavailable",
                    format!("cannot execute '{method}': {DAEMON_BROWSER_REMEDIATION}"),
                )
            }
            _ => LocalIpcResponse::err(
                req_id,
                "method_not_found",
                format!("unknown browser IPC method '{method}'"),
            ),
        }
    }
}

pub fn default_transfer_state_dir() -> PathBuf {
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

pub fn default_guest_workspace_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(crate::auth::GUESTD_WORKSPACE_ENV) {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(home) = std::env::var_os("FABUSHI_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("guest-workspace");
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if !home.is_empty() {
            return PathBuf::from(home).join(".fabushi").join("guest-workspace");
        }
    }
    std::env::temp_dir().join("fabushi-guest-workspace")
}

pub async fn wait_for_shutdown_signal() {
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

fn is_ipc_endpoint_already_active(err: &RemoteEngineError) -> bool {
    match err {
        RemoteEngineError::Ipc(msg) => msg.contains("is already active"),
        RemoteEngineError::Io(io_err) => io_err.kind() == std::io::ErrorKind::AddrInUse,
        _ => false,
    }
}

pub async fn bind_ipc_server_with_standby<F>(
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

#[cfg(test)]
mod browser_ipc_tests {
    use super::*;

    struct TestBrowserDispatcher;

    impl DaemonBrowserRpcDispatcher for TestBrowserDispatcher {
        fn handle_browser_rpc(
            &self,
            method: &str,
            params: Value,
        ) -> BoxFuture<'_, Result<Value, (String, String)>> {
            let method = method.to_string();
            Box::pin(async move {
                Ok(serde_json::json!({
                    "ok": true,
                    "dispatched_method": method,
                    "params": params,
                }))
            })
        }
    }

    #[tokio::test]
    async fn daemon_handles_all_seven_browser_methods_and_rejects_untrusted_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = DaemonServices::headless(DaemonRunMode::Foreground, dir.path().to_path_buf())
            .expect("daemon services");

        // 1. Standalone status & emergency_stop succeed honestly; engine methods fail closed with browser_unavailable (never method_not_found).
        let st = svc
            .handle(LocalIpcRequest {
                jsonrpc: "2.0".to_string(),
                id: "1".into(),
                method: "browser.status".into(),
                params: serde_json::json!({}),
            })
            .await;
        assert!(st.success);
        assert_eq!(st.data.as_ref().unwrap()["cef_available"], false);

        for (method, params) in [
            ("browser.spaces", serde_json::json!({ "action": "list" })),
            ("browser.tabs", serde_json::json!({ "action": "list" })),
            ("browser.snapshot", serde_json::json!({ "scope": "viewport" })),
            (
                "browser.run",
                serde_json::json!({ "steps": [{ "action": "snapshot" }] }),
            ),
            ("browser.js", serde_json::json!({ "code": "console.log(1)" })),
            ("browser.code", serde_json::json!({ "script": "console.log(1)" })),
        ] {
            let resp = svc
                .handle(LocalIpcRequest {
                    jsonrpc: "2.0".to_string(),
                    id: "2".into(),
                    method: method.into(),
                    params,
                })
                .await;
            assert!(!resp.success, "expected unavailable for {method}");
            assert_eq!(
                resp.error.as_ref().map(|e| e.code.as_str()),
                Some("browser_unavailable"),
                "method={method}"
            );
        }

        let stop = svc
            .handle(LocalIpcRequest {
                jsonrpc: "2.0".to_string(),
                id: "3".into(),
                method: "browser.emergency_stop".into(),
                params: serde_json::json!({ "reason": "daemon test stop" }),
            })
            .await;
        assert!(stop.success);
        assert_eq!(stop.data.as_ref().unwrap()["reason"], "daemon test stop");

        // 2. Untrusted privilege/ownership override fields are rejected fail-closed.
        let rejected = svc
            .handle(LocalIpcRequest {
                jsonrpc: "2.0".to_string(),
                id: "4".into(),
                method: "browser.js".into(),
                params: serde_json::json!({ "code": "1+1", "allowedRoots": ["/"] }),
            })
            .await;
        assert!(!rejected.success);
        assert_eq!(
            rejected.error.as_ref().map(|e| e.code.as_str()),
            Some("permission_denied")
        );

        // 3. Attached DaemonBrowserRpcDispatcher handles all 7 methods live.
        svc.set_browser_dispatcher(Some(Arc::new(TestBrowserDispatcher)));
        let delegated = svc
            .handle(LocalIpcRequest {
                jsonrpc: "2.0".to_string(),
                id: "5".into(),
                method: "browser.js".into(),
                params: serde_json::json!({ "code": "console.log('live')" }),
            })
            .await;
        assert!(delegated.success);
        assert_eq!(
            delegated.data.as_ref().unwrap()["dispatched_method"],
            "browser.js"
        );
    }
}

