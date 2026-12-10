//! Complete MIT-clean `fabushi-guestd` HTTP control surface and server lifecycle.
//!
//! Endpoints:
//! - `GET  /health`                        (unauthenticated readiness probe -> 200 JSON)
//! - `GET  /media`                         (ticketed WebSocket live frame + cursor + input plane)
//! - `GET  /api/v1/guest/capabilities`     (Bearer auth -> `HostCapabilitiesDto`)
//! - `GET  /api/v1/guest/windows`          (Bearer auth, optional `?pid=` -> `Vec<WindowInfoDto>`)
//! - `POST /api/v1/guest/media/open`       (Bearer auth -> `WindowStreamTicketDto`)
//! - `DELETE /api/v1/guest/media/{session_id}` (Bearer auth -> closes session; future WS -> 410)
//! - `POST /api/v1/guest/cua/exec`         (Bearer auth -> targeted action / verify_state / window_state / lease)
//! - `GET  /api/v1/guest/presence`         (Bearer auth -> `Vec<AgentCursorPresenceDto>`)
//! - `POST /api/v1/guest/presence`         (Bearer auth -> upserts `AgentCursorPresenceDto`)
//! - `GET  /api/v1/guest/trajectories`     (Bearer auth -> `Vec<CuaTrajectoryDto>`)
//! - `GET  /api/v1/guest/clipboard`        (Bearer auth -> `ClipboardPayloadDto`)
//! - `POST /api/v1/guest/clipboard`        (Bearer auth -> sets clipboard text/image)
//! - `POST /api/v1/guest/files/upload`     (Bearer auth -> bounded confined upload + optional SHA-256)
//! - `GET  /api/v1/guest/files/download`   (Bearer auth -> bounded confined download)
//! - `POST /api/v1/guest/teleport/inspect` (Bearer auth -> `TeleportManifestDto`, all `default_selected: false`)
//! - `POST /api/v1/guest/teleport/import`  (Bearer auth -> `TeleportTransferResultDto`)
//! - `POST /api/v1/guest/auth/rotate`      (Bearer auth -> rotates token & revokes all prior media tickets)

use crate::auth::GuestAuthState;
use crate::guest_files::{MAX_GUEST_FILE_BYTES, read_confined_file, write_confined_file};
use crate::ipc_daemon::{DaemonServices, log_daemon_event};
use crate::media_ws::{MediaWsContext, handle_media_ws_upgrade};
use crate::teleport::{
    TeleportError, TeleportImportRequest, TeleportInspectRequest, TeleportService,
};
use crate::tickets::{ClockFn, MediaTicketManager, TicketError};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use base64::Engine as _;
use fabushi_remote_engine::RemoteEngineError;
use fabushi_remote_engine::capture::window_stream::WindowStreamHub;
use fabushi_remote_engine::cua_runtime::{TargetedActionRequest, WindowStateRequest};
use fabushi_remote_engine::verify_state::VerifyStateRequest;
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, AgentCursorPresenceDto, CuaTrajectoryDto, InputDeliveryMode, RichCuaAction,
    StatePredicateDto, TeleportTransferResultDto, TeleportTransferStatus, WindowCaptureMode,
};
use gpui_telegram_proto::remote_control_contracts::{
    ClipboardPayloadDto, OpenWindowStreamRequest, RemoteControlMode, RemoteControllerKind,
    RemoteSessionDto,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;

const MAX_CONTROL_BODY_BYTES: usize = 64 * 1024;
const MAX_CUA_EXEC_BODY_BYTES: usize = 512 * 1024;
const MAX_CLIPBOARD_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILE_UPLOAD_BODY_BYTES: usize = 24 * 1024 * 1024;
const MAX_TELEPORT_BODY_BYTES: usize = 48 * 1024 * 1024;
const MAX_UPLOAD_B64_LEN: usize = ((MAX_GUEST_FILE_BYTES + 2) / 3) * 4 + 64;

/// Shared state driving all `fabushi-guestd` HTTP and WebSocket endpoints.
pub struct GuestDaemonState {
    pub listen_addr: SocketAddr,
    pub auth: Arc<GuestAuthState>,
    pub tickets: Arc<MediaTicketManager>,
    pub services: Arc<DaemonServices>,
    pub stream_hub: Arc<WindowStreamHub>,
    pub teleport: Arc<TeleportService>,
    pub workspace_dir: PathBuf,
    shutdown_rx: watch::Receiver<bool>,
}

impl GuestDaemonState {
    pub fn new(
        listen_addr: SocketAddr,
        auth: Arc<GuestAuthState>,
        tickets: Arc<MediaTicketManager>,
        services: Arc<DaemonServices>,
        workspace_dir: PathBuf,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        let stream_hub = Arc::clone(services.cua_runtime.window_streams());
        let teleport = Arc::new(TeleportService::new(&workspace_dir));
        Self {
            listen_addr,
            auth,
            tickets,
            services,
            stream_hub,
            teleport,
            workspace_dir,
            shutdown_rx,
        }
    }

    pub fn export_trajectories(
        &self,
        trajectory_id: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<CuaTrajectoryDto> {
        let traj = self.services.cua_runtime.trajectory();
        if let Some(tid) = trajectory_id.map(str::trim).filter(|s| !s.is_empty()) {
            return traj.get_trajectory(tid).into_iter().collect();
        }
        let mut list = traj.list_trajectories();
        if let Some(cap) = limit {
            list.truncate(cap);
        }
        list
    }
}

/// Running `fabushi-guestd` HTTP + WebSocket server handle.
pub struct GuestDaemonServer {
    local_addr: SocketAddr,
    state: Arc<GuestDaemonState>,
    shutdown_tx: watch::Sender<bool>,
    stopped_rx: watch::Receiver<bool>,
}

impl GuestDaemonServer {
    /// Binds and starts `fabushi-guestd` on `listen_addr` (failing closed if non-loopback without token).
    pub async fn bind(
        listen_addr: SocketAddr,
        token: Option<&str>,
        services: Arc<DaemonServices>,
        workspace_dir: PathBuf,
    ) -> Result<Self, String> {
        let clock: ClockFn = Arc::new(|| chrono::Utc::now().timestamp_millis());
        Self::bind_with_clock(listen_addr, token, services, workspace_dir, clock).await
    }

    /// Binds and starts `fabushi-guestd` with a custom deterministic clock for ticket TTL testing.
    pub async fn bind_with_clock(
        listen_addr: SocketAddr,
        token: Option<&str>,
        services: Arc<DaemonServices>,
        workspace_dir: PathBuf,
        clock: ClockFn,
    ) -> Result<Self, String> {
        // Validate fail-closed auth policy BEFORE binding the TCP socket.
        let _ = GuestAuthState::new(listen_addr, token)?;

        let listener = TcpListener::bind(listen_addr)
            .await
            .map_err(|err| format!("failed to bind fabushi-guestd on '{listen_addr}': {err}"))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|err| format!("failed to resolve bound local_addr: {err}"))?;

        let auth = Arc::new(GuestAuthState::new(bound_addr, token)?);
        let tickets = Arc::new(MediaTicketManager::with_clock(clock)?);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (stopped_tx, stopped_rx) = watch::channel(false);

        let state = Arc::new(GuestDaemonState::new(
            bound_addr,
            auth,
            tickets,
            services,
            workspace_dir,
            shutdown_rx.clone(),
        ));
        let router = build_guest_router(Arc::clone(&state));

        let state_for_cleanup = Arc::clone(&state);
        let mut shutdown_wait = shutdown_rx;
        tokio::spawn(async move {
            let server_res = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    while !*shutdown_wait.borrow() {
                        if shutdown_wait.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
            if let Err(err) = server_res {
                log_daemon_event(
                    "error",
                    "guestd_http_serve_error",
                    serde_json::json!({ "error": err.to_string() }),
                );
            }
            state_for_cleanup.stream_hub.close_all();
            let _ = stopped_tx.send(true);
        });

        Ok(Self {
            local_addr: bound_addr,
            state,
            shutdown_tx,
            stopped_rx,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn state(&self) -> Arc<GuestDaemonState> {
        Arc::clone(&self.state)
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub async fn wait_stopped(&self) {
        let mut rx = self.stopped_rx.clone();
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }
}

impl Drop for GuestDaemonServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Constructs the complete Axum router for `fabushi-guestd` with per-route strict body limits.
pub fn build_guest_router(state: Arc<GuestDaemonState>) -> Router {
    Router::new()
        .route("/health", get(guest_health))
        .route("/media", get(guest_media_ws))
        .route("/api/v1/guest/capabilities", get(guest_capabilities))
        .route("/api/v1/guest/windows", get(guest_windows))
        .route(
            "/api/v1/guest/media/open",
            post(guest_media_open).layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/guest/media/{session_id}",
            delete(guest_media_close),
        )
        .route(
            "/api/v1/guest/cua/exec",
            post(guest_cua_exec).layer(DefaultBodyLimit::max(MAX_CUA_EXEC_BODY_BYTES)),
        )
        .route(
            "/api/v1/guest/presence",
            get(guest_presence_list)
                .post(guest_presence_update)
                .layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES)),
        )
        .route("/api/v1/guest/trajectories", get(guest_trajectories_list))
        .route(
            "/api/v1/guest/clipboard",
            get(guest_clipboard_get)
                .post(guest_clipboard_set)
                .layer(DefaultBodyLimit::max(MAX_CLIPBOARD_BODY_BYTES)),
        )
        .route(
            "/api/v1/guest/files/upload",
            post(guest_file_upload).layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_BYTES)),
        )
        .route("/api/v1/guest/files/download", get(guest_file_download))
        .route(
            "/api/v1/guest/teleport/inspect",
            post(guest_teleport_inspect).layer(DefaultBodyLimit::max(MAX_TELEPORT_BODY_BYTES)),
        )
        .route(
            "/api/v1/guest/teleport/import",
            post(guest_teleport_import).layer(DefaultBodyLimit::max(MAX_TELEPORT_BODY_BYTES)),
        )
        .route(
            "/api/v1/guest/auth/rotate",
            post(guest_auth_rotate).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(state)
}

fn json_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(serde_json::json!({
            "error": {
                "code": code,
                "message": message.into(),
            }
        })),
    )
        .into_response()
}

fn require_guest_auth(state: &GuestDaemonState, headers: &HeaderMap) -> Result<(), Response> {
    state
        .auth
        .verify_http_request(headers)
        .map_err(|reason| json_error(StatusCode::UNAUTHORIZED, "unauthorized", reason))
}

fn map_engine_error(err: RemoteEngineError) -> Response {
    let status = match &err {
        RemoteEngineError::InvalidArgument(_)
        | RemoteEngineError::InvalidPredicate(_)
        | RemoteEngineError::ChecksumMismatch { .. } => StatusCode::BAD_REQUEST,
        RemoteEngineError::PermissionDenied(_) => StatusCode::FORBIDDEN,
        RemoteEngineError::NotFound(_) => StatusCode::NOT_FOUND,
        RemoteEngineError::Preempted(_)
        | RemoteEngineError::SessionRejected(_)
        | RemoteEngineError::FrameMismatch { .. }
        | RemoteEngineError::StaleElementToken { .. } => StatusCode::CONFLICT,
        RemoteEngineError::UnsupportedDelivery(_) => StatusCode::UNPROCESSABLE_ENTITY,
        RemoteEngineError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        RemoteEngineError::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_error(status, err.error_code(), err.to_string())
}

// ---------------------------------------------------------------------------
// Health & Media Plane Routes
// ---------------------------------------------------------------------------

async fn guest_health(State(state): State<Arc<GuestDaemonState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "service": "fabushi-guestd",
            "guest_mode": true,
            "version": env!("CARGO_PKG_VERSION"),
            "timestamp_ms": state.tickets.now_ms(),
        })),
    )
}

#[derive(Debug, Deserialize, Default)]
struct MediaWsQuery {
    #[serde(default)]
    ticket: Option<String>,
}

async fn guest_media_ws(
    State(state): State<Arc<GuestDaemonState>>,
    Query(query): Query<MediaWsQuery>,
    headers: HeaderMap,
    ws_res: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let ctx = Arc::new(MediaWsContext {
        tickets: Arc::clone(&state.tickets),
        stream_hub: Arc::clone(&state.stream_hub),
        cua_runtime: Arc::clone(&state.services.cua_runtime),
        shutdown_rx: state.shutdown_rx.clone(),
    });
    handle_media_ws_upgrade(
        ctx,
        state.auth.token_generation(),
        query.ticket.as_deref(),
        &headers,
        ws_res,
    )
}

async fn guest_media_open(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<OpenWindowStreamRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state
        .tickets
        .mint_ticket(&req, state.listen_addr, state.auth.token_generation())
    {
        Ok(ticket) => (StatusCode::OK, Json(ticket)).into_response(),
        Err(err) => {
            let status = match err {
                TicketError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
                TicketError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
                TicketError::Closed(_) => StatusCode::GONE,
                TicketError::TooManyViewers(_) => StatusCode::CONFLICT,
                TicketError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json_error(status, err.code(), err.message())
        }
    }
}

async fn guest_media_close(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let closed_ticket = state.tickets.close_session(&session_id);
    let closed_stream = state.stream_hub.close_session(&session_id);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "closed": closed_ticket || closed_stream,
            "session_id": session_id,
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Capabilities, Windows, Presence, Trajectories, CUA Exec
// ---------------------------------------------------------------------------

async fn guest_capabilities(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let caps = state.services.cua_runtime.get_capabilities();
    (StatusCode::OK, Json(caps)).into_response()
}

#[derive(Debug, Deserialize, Default)]
struct WindowsQuery {
    #[serde(default)]
    pid: Option<u32>,
}

async fn guest_windows(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Query(query): Query<WindowsQuery>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state.services.cua_runtime.list_windows(query.pid) {
        Ok(windows) => (StatusCode::OK, Json(windows)).into_response(),
        Err(err) => map_engine_error(err),
    }
}

async fn guest_presence_list(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let presence = state.services.cua_runtime.list_presence();
    (StatusCode::OK, Json(presence)).into_response()
}

async fn guest_presence_update(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(cursor): Json<AgentCursorPresenceDto>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state.services.cua_runtime.update_presence(cursor) {
        Ok(updated) => (StatusCode::OK, Json(updated)).into_response(),
        Err(err) => map_engine_error(err),
    }
}

#[derive(Debug, Deserialize, Default)]
struct TrajectoriesQuery {
    #[serde(default)]
    trajectory_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn guest_trajectories_list(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Query(query): Query<TrajectoriesQuery>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let list = state.export_trajectories(query.trajectory_id.as_deref(), query.limit);
    (StatusCode::OK, Json(list)).into_response()
}

/// Unified request payload for `POST /api/v1/guest/cua/exec`.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct GuestCuaExecRequest {
    /// Operation selector: `"targeted_action"` (default), `"verify_state"`, `"get_window_state"`,
    /// `"acquire_lease"`, `"register_session"`, `"disconnect_session"`, or `"disconnect_all"`.
    #[serde(default)]
    pub operation: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub override_epoch: Option<u64>,
    #[serde(default)]
    pub allow_preempt_ai: Option<bool>,
    #[serde(default)]
    pub session: Option<RemoteSessionDto>,
    #[serde(default)]
    pub target: Option<ActionTarget>,
    #[serde(default)]
    pub delivery: Option<InputDeliveryMode>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub element_token: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub window_id: Option<u64>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub end_x: Option<i32>,
    #[serde(default)]
    pub end_y: Option<i32>,
    #[serde(default)]
    pub scroll_x: Option<i32>,
    #[serde(default)]
    pub scroll_y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub expected_frame_id: Option<u64>,
    #[serde(default)]
    pub predicates: Option<Vec<StatePredicateDto>>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub stable_samples: Option<u8>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub include_screenshot: Option<bool>,
    #[serde(default)]
    pub capture_mode: Option<WindowCaptureMode>,
    #[serde(default)]
    pub crop_bounds: Option<[i32; 4]>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub tree_format: Option<String>,
    #[serde(default)]
    pub include_accessibility_tree: Option<bool>,
    #[serde(default)]
    pub max_image_dimension: Option<u32>,
    #[serde(default)]
    pub som_id: Option<u32>,
    #[serde(default)]
    pub capture_id: Option<String>,
    #[serde(default)]
    pub coord_space: Option<String>,
    #[serde(default)]
    pub include_post_screenshot: Option<bool>,
    #[serde(default)]
    pub rich_action: Option<RichCuaAction>,
    #[serde(default)]
    pub path: Option<Vec<String>>,
    #[serde(default)]
    pub window_op: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub target_app: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub bundle_id: Option<String>,
    #[serde(default)]
    pub include_text: Option<bool>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub trajectory_id: Option<String>,
}

async fn guest_cua_exec(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<GuestCuaExecRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }

    let op = req
        .operation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if req.predicates.is_some() {
                "verify_state".to_string()
            } else {
                "targeted_action".to_string()
            }
        });

    match op.as_str() {
        "acquire_lease" => {
            let allow_preempt_ai = req.allow_preempt_ai.unwrap_or(true);
            let dto = req.session.unwrap_or_else(|| RemoteSessionDto {
                session_id: req
                    .session_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("guest-{}", uuid::Uuid::new_v4().simple())),
                controller_kind: RemoteControllerKind::AiMcp,
                controller_name: "Fabushi Guest CUA".to_string(),
                controller_platform: std::env::consts::OS.to_string(),
                controller_id: "fabushi-guestd".to_string(),
                target_node_id: "guest:local".to_string(),
                target_device_id: "fabushi-guestd".to_string(),
                mode: RemoteControlMode::AiControl,
                ..Default::default()
            });
            match state
                .services
                .control_hub
                .acquire_exclusive_lease(dto, allow_preempt_ai)
            {
                Ok(session) => (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "session": session,
                        "override_epoch": state.services.control_hub.override_epoch(),
                    })),
                )
                    .into_response(),
                Err(err) => map_engine_error(err),
            }
        }
        "register_session" => {
            let Some(dto) = req.session else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "register_session requires 'session' RemoteSessionDto",
                );
            };
            if dto.session_id.trim().is_empty() {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "session_id must not be empty",
                );
            }
            let registered = state.services.control_hub.register_session(dto);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "session": registered,
                    "override_epoch": state.services.control_hub.override_epoch(),
                })),
            )
                .into_response()
        }
        "release_lease" | "disconnect_session" => {
            let Some(sid) = req
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "disconnect_session requires non-empty 'session_id'",
                );
            };
            let disconnected = state.services.control_hub.disconnect_session(sid);
            state.services.cua_runtime.leave_session(sid);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "disconnected": disconnected,
                    "session_id": sid,
                    "override_epoch": state.services.control_hub.override_epoch(),
                })),
            )
                .into_response()
        }
        "disconnect_all" => {
            let active_ids: Vec<String> = state
                .services
                .control_hub
                .list_sessions()
                .into_iter()
                .map(|s| s.session_id)
                .collect();
            let count = state.services.control_hub.disconnect_all();
            for sid in active_ids {
                state.services.cua_runtime.leave_session(&sid);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "disconnected": count,
                    "override_epoch": state.services.control_hub.override_epoch(),
                })),
            )
                .into_response()
        }
        "get_window_state" => {
            let Some(pid) = req.pid.filter(|&p| p > 0) else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "get_window_state requires positive 'pid'",
                );
            };
            let state_req = WindowStateRequest {
                session_id: req
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_string(),
                pid,
                window_id: req.window_id,
                max_depth: req.max_depth,
                include_screenshot: req.include_screenshot.unwrap_or(true),
                capture_mode: req.capture_mode,
                crop_bounds: req.crop_bounds,
                since: req.since.clone(),
                query: req.query.clone(),
                tree_format: req.tree_format.clone(),
                include_accessibility_tree: req.include_accessibility_tree,
                max_image_dimension: req.max_image_dimension,
            };
            match state.services.cua_runtime.get_window_state(&state_req) {
                Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
                Err(err) => map_engine_error(err),
            }
        }
        "verify_state" => {
            let Some(pid) = req.pid.filter(|&p| p > 0) else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "verify_state requires positive 'pid'",
                );
            };
            let Some(window_id) = req.window_id else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "verify_state requires 'window_id'",
                );
            };
            let Some(predicates) = req.predicates else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "verify_state requires 'predicates'",
                );
            };
            let verify_req = VerifyStateRequest {
                session_id: req.session_id.clone().or(req.trajectory_id.clone()),
                pid,
                window_id,
                predicates,
                timeout_ms: req.timeout_ms,
                stable_samples: req.stable_samples,
                include_screenshot: req.include_screenshot.unwrap_or(false),
            };
            match state.services.cua_runtime.verify_state(&verify_req).await {
                Ok(result) => (StatusCode::OK, Json(result)).into_response(),
                Err(err) => map_engine_error(err),
            }
        }
        "targeted_action" => {
            let action = req
                .action
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| req.rich_action.as_ref().map(|_| "rich_action".to_string()));
            let Some(action) = action else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_params",
                    "targeted_action requires non-empty 'action' or 'rich_action'",
                );
            };
            let target = match req.target {
                Some(t) => t,
                None => match (req.pid, req.window_id) {
                    (Some(pid), Some(window_id)) => ActionTarget::Window { pid, window_id },
                    _ => ActionTarget::default(),
                },
            };
            let delivery = req.delivery.unwrap_or(InputDeliveryMode::Auto);
            let action_req = TargetedActionRequest {
                session_id: req.session_id.clone(),
                expected_override_epoch: req.override_epoch,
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
            };
            match state
                .services
                .cua_runtime
                .execute_targeted_action(&action_req)
                .await
            {
                Ok(res) => (StatusCode::OK, Json(res)).into_response(),
                Err(err) => map_engine_error(err),
            }
        }
        "invoke_menu" | "window_manage" | "launch_app" | "kill_app" | "clipboard_read"
        | "clipboard_write" => {
            let rich_action = match op.as_str() {
                "invoke_menu" => RichCuaAction::InvokeMenu {
                    path: req.path.clone().unwrap_or_default(),
                },
                "window_manage" => RichCuaAction::WindowManage {
                    op: req
                        .window_op
                        .clone()
                        .or_else(|| req.action.clone())
                        .unwrap_or_default(),
                    x: req.x,
                    y: req.y,
                    width: req.width,
                    height: req.height,
                },
                "launch_app" => RichCuaAction::LaunchApp {
                    target: req
                        .target_app
                        .clone()
                        .or_else(|| req.text.clone())
                        .unwrap_or_default(),
                    args: req.args.clone(),
                    urls: req.urls.clone(),
                },
                "kill_app" => RichCuaAction::KillApp {
                    pid: req.pid,
                    bundle_id: req.bundle_id.clone(),
                },
                "clipboard_read" => RichCuaAction::ClipboardRead {
                    include_text: req.include_text.unwrap_or(true),
                },
                _ => RichCuaAction::ClipboardWrite {
                    text: req.text.clone(),
                    image_path: req.image_path.clone(),
                    file_path: req.file_path.clone(),
                },
            };
            let target = match req.target {
                Some(t) => t,
                None => match (req.pid, req.window_id) {
                    (Some(pid), Some(window_id)) => ActionTarget::Window { pid, window_id },
                    _ => ActionTarget::default(),
                },
            };
            let action_req = TargetedActionRequest {
                session_id: req.session_id.clone(),
                expected_override_epoch: req.override_epoch,
                target,
                delivery: req.delivery.unwrap_or(InputDeliveryMode::Auto),
                action: op,
                rich_action: Some(rich_action),
                include_post_screenshot: req.include_post_screenshot,
                ..TargetedActionRequest::default()
            };
            match state
                .services
                .cua_runtime
                .execute_targeted_action(&action_req)
                .await
            {
                Ok(res) => (StatusCode::OK, Json(res)).into_response(),
                Err(err) => map_engine_error(err),
            }
        }
        other => json_error(
            StatusCode::BAD_REQUEST,
            "unsupported_operation",
            format!(
                "unsupported guest cua exec operation '{other}'; expected targeted_action|invoke_menu|window_manage|launch_app|kill_app|clipboard_read|clipboard_write|verify_state|get_window_state|acquire_lease|register_session|disconnect_session|disconnect_all"
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// Clipboard & Bounded Confined File Transfer
// ---------------------------------------------------------------------------

async fn guest_clipboard_get(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state.services.clipboard.get_local() {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(err) => map_engine_error(err),
    }
}

async fn guest_clipboard_set(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(payload): Json<ClipboardPayloadDto>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    if !payload.origin_id.is_empty() && payload.seq > 0 {
        match state.services.clipboard.apply_remote(&payload) {
            Ok(applied) => (
                StatusCode::OK,
                Json(serde_json::json!({ "applied": applied })),
            )
                .into_response(),
            Err(err) => map_engine_error(err),
        }
    } else if let Some(text) = payload.text.as_deref() {
        match state.services.clipboard.set_local_text(text) {
            Ok(updated) => (StatusCode::OK, Json(updated)).into_response(),
            Err(err) => map_engine_error(err),
        }
    } else if let Some(img_b64) = payload.image_b64.as_deref() {
        match state.services.clipboard.set_local_image_png_b64(img_b64) {
            Ok(updated) => (StatusCode::OK, Json(updated)).into_response(),
            Err(err) => map_engine_error(err),
        }
    } else {
        json_error(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "clipboard payload must provide 'text' or 'image_b64'",
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GuestFileUploadRequest {
    pub path: String,
    pub content_b64: String,
    #[serde(default)]
    pub sha256_hex: Option<String>,
}

async fn guest_file_upload(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<GuestFileUploadRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let trimmed_b64 = req.content_b64.trim();
    if trimmed_b64.len() > MAX_UPLOAD_B64_LEN {
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            format!("upload exceeds maximum {MAX_GUEST_FILE_BYTES} bytes"),
        );
    }
    let bytes = match base64::engine::general_purpose::STANDARD.decode(trimmed_b64) {
        Ok(b) => b,
        Err(err) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_base64",
                format!("invalid content_b64: {err}"),
            );
        }
    };
    let root = state.workspace_dir.join("files");
    match write_confined_file(&root, &req.path, &bytes, req.sha256_hex.as_deref()) {
        Ok(info) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "path": info.relative_path,
                "size_bytes": info.size_bytes,
                "sha256_hex": info.sha256_hex,
            })),
        )
            .into_response(),
        Err(msg) => json_error(StatusCode::BAD_REQUEST, "file_upload_rejected", msg),
    }
}

#[derive(Debug, Deserialize, Default)]
struct FileDownloadQuery {
    #[serde(default)]
    path: String,
}

async fn guest_file_download(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Query(query): Query<FileDownloadQuery>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let root = state.workspace_dir.join("files");
    match read_confined_file(&root, &query.path) {
        Ok((bytes, info)) => {
            let content_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "path": info.relative_path,
                    "size_bytes": info.size_bytes,
                    "sha256_hex": info.sha256_hex,
                    "content_b64": content_b64,
                })),
            )
                .into_response()
        }
        Err(msg) => {
            let status = if msg.starts_with("not_found:") {
                StatusCode::NOT_FOUND
            } else if msg.contains("exceeds maximum") {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            };
            json_error(status, "file_download_rejected", msg)
        }
    }
}

// ---------------------------------------------------------------------------
// Consented Session Teleport & Token Rotation
// ---------------------------------------------------------------------------

async fn guest_teleport_inspect(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<TeleportInspectRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state.teleport.inspect(&req) {
        Ok(manifest) => (StatusCode::OK, Json(manifest)).into_response(),
        Err(err) => {
            let status = match err {
                TeleportError::SensitiveConsentRequired(_) => StatusCode::FORBIDDEN,
                TeleportError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
                TeleportError::ManifestNotFound(_) => StatusCode::NOT_FOUND,
                TeleportError::Rejected { .. } => StatusCode::BAD_REQUEST,
            };
            json_error(status, "teleport_inspect_rejected", err.message())
        }
    }
}

async fn guest_teleport_import(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<TeleportImportRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    let manifest_id = req.approval.manifest_id.clone();
    match state.teleport.import(&req) {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(err) => {
            let (status, sha_ok) = match &err {
                TeleportError::SensitiveConsentRequired(_) => (StatusCode::FORBIDDEN, false),
                TeleportError::PayloadTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, false),
                TeleportError::ManifestNotFound(_) => (StatusCode::NOT_FOUND, false),
                TeleportError::Rejected { sha256_verified, .. } => {
                    (StatusCode::BAD_REQUEST, *sha256_verified)
                }
            };
            let result = TeleportTransferResultDto {
                manifest_id,
                status: TeleportTransferStatus::Rejected,
                imported_count: 0,
                sha256_verified: sha_ok,
                destination_hint: String::new(),
                error: Some(err.message().to_string()),
            };
            (status, Json(result)).into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct RotateTokenRequest {
    new_token: String,
}

async fn guest_auth_rotate(
    State(state): State<Arc<GuestDaemonState>>,
    headers: HeaderMap,
    Json(req): Json<RotateTokenRequest>,
) -> Response {
    if let Err(resp) = require_guest_auth(&state, &headers) {
        return resp;
    }
    match state.auth.rotate_token(&req.new_token) {
        Ok(next_gen) => {
            let revoked = state.tickets.revoke_on_token_rotation(next_gen);
            state.stream_hub.close_all();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "token_generation": next_gen,
                    "revoked_tickets": revoked,
                })),
            )
                .into_response()
        }
        Err(msg) => json_error(StatusCode::BAD_REQUEST, "invalid_token", msg),
    }
}

/// Helper resolving canonical teleport root path for external callers/tests.
pub fn guest_teleport_root(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("teleports")
}
