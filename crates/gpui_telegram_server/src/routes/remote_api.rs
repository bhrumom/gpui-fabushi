//! Canonical `/api/v1/fabushi/remote/*` unified remote control API surface.
//!
//! Preserves 100% compatibility with legacy `/api/v1/computers/*`, `/api/v1/tailnet/*`,
//! and `/api/v1/remote/*` paths while exposing new canonical endpoints for graceful offline
//! notifications, dedicated thumbnails, unified audit logs, ephemeral ICE/TURN servers,
//! host assist consent responses, and live session telemetry.

use crate::routes::computers::{
    computers_cloud_upsert, computers_command_approve, computers_command_complete,
    computers_delete, computers_exec, computers_local_poll, computers_local_register,
    computers_policy_patch, computers_test,
};
use crate::routes::remote_assist::{
    assist_allow, assist_info, assist_reset_code, assist_session_respond, assist_set_code,
    assist_start, remote_session_telemetry, remote_sessions_disconnect,
    remote_sessions_disconnect_all, remote_sessions_list, remote_webrtc_signal,
    verify_user_bearer_token,
};
use crate::routes::tailnet::{tailnet_derp_ws, tailnet_netmap, tailnet_register, tailnet_stun};
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};
use crate::webrtc::signaling_hub::generate_turn_token;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, patch, post},
};
use chrono::Utc;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::computer_contracts::ComputerListResponse;
use gpui_telegram_proto::remote_control_contracts::{
    RemoteAuditEntryDto, RemoteAuditListResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const EXEC_BODY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
pub struct RemoteDevicesQuery {
    pub kind: Option<String>,
    pub online_only: Option<bool>,
    pub include_thumbnails: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RemoteAuditQuery {
    pub node_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct IceServersQuery {
    pub session_id: Option<String>,
}

fn header_device_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// `GET /api/v1/fabushi/remote/devices`
pub async fn remote_devices_list(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(query): Query<RemoteDevicesQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let req_dev = header_device_id(&headers);
    let mut computers = match state.computers.list_nodes_with_presence(
        auth.user_id.0,
        req_dev.as_deref(),
        now_ms,
    ) {
        Ok(list) => list,
        Err(e) => return map_telegram_err(e),
    };

    let active_sessions = state.remote_sessions.list_active(&state, auth.user_id.0);
    if !active_sessions.is_empty() {
        for dto in &mut computers {
            let count = active_sessions
                .iter()
                .filter(|s| {
                    s.target_node_id == dto.node_id
                        || dto
                            .device_id
                            .as_deref()
                            .is_some_and(|did| !did.is_empty() && s.target_device_id == did)
                })
                .count();
            dto.active_session_count = count as u32;
        }
    }

    if let Some(ref kind_filter) = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        computers.retain(|c| c.kind.as_str().eq_ignore_ascii_case(kind_filter));
    }
    if query.online_only == Some(true) {
        computers.retain(|c| c.online);
    }
    if query.include_thumbnails == Some(false) {
        for dto in &mut computers {
            dto.latest_frame_data_url = None;
        }
    }

    let pending_approvals = state
        .computers
        .pending_approvals_for_device(auth.user_id.0, req_dev.as_deref());

    (
        StatusCode::OK,
        Json(ComputerListResponse {
            computers,
            pending_approvals,
        }),
    )
        .into_response()
}

/// `POST /api/v1/fabushi/remote/devices/{node_id}/offline`
/// Marks a local device offline immediately on graceful shutdown or toggle-off,
/// drops its active DERP relay entry, and pushes an updated NetMap to peers.
pub async fn remote_device_offline(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(node_id): Path<String>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .mark_local_device_offline(auth.user_id.0, &node_id, now_ms)
    {
        Ok(Some(device_id)) => {
            let _ = state
                .tailnet
                .disconnect_device_sessions(auth.user_id.0, &device_id);
            state.tailnet.broadcast_netmap_for_user(auth.user_id.0);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "node_id": node_id,
                    "device_id": device_id,
                    "online": false,
                })),
            )
                .into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Local device node not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

/// `GET /api/v1/fabushi/remote/devices/{node_id}/thumbnail`
pub async fn remote_device_thumbnail(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(node_id): Path<String>,
) -> Response {
    match state
        .db
        .get_computer_node_thumbnail(auth.user_id.0, &node_id)
    {
        Ok(Some((frame_data_url, updated_at_ms))) => (
            StatusCode::OK,
            Json(json!({
                "node_id": node_id,
                "frame_data_url": frame_data_url,
                "updated_at_ms": updated_at_ms,
            })),
        )
            .into_response(),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Computer node not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

/// `GET /api/v1/fabushi/remote/audit`
pub async fn remote_audit_list(
    auth: AuthBearer,
    Query(query): Query<RemoteAuditQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    match state
        .db
        .list_computer_audit(auth.user_id.0, query.node_id.as_deref(), limit)
    {
        Ok(rows) => {
            let entries: Vec<RemoteAuditEntryDto> = rows
                .into_iter()
                .map(|r| RemoteAuditEntryDto {
                    command_id: r.command_id,
                    node_id: r.node_id,
                    caller_label: r.caller_label,
                    op_summary: r.op_summary,
                    ok: r.ok,
                    exit_code: r.exit_code,
                    created_at_ms: r.created_at_ms,
                    session_id: None,
                    actor_kind: None,
                })
                .collect();
            let total = entries.len();
            (
                StatusCode::OK,
                Json(RemoteAuditListResponse { entries, total }),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

/// `GET /api/v1/fabushi/remote/ice-servers`
/// Issues STUN/TURN ICE server configuration (with ephemeral HMAC-SHA1 TURN credentials when
/// configured) for both authenticated account users AND approved Remote Assist guests (`fbrelay_*`).
pub async fn remote_ice_servers(
    headers: HeaderMap,
    Query(query): Query<IceServersQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "missing_token",
            "Authorization Bearer token is required",
        );
    }

    let now_ms = Utc::now().timestamp_millis();
    let effective_uid = if token.starts_with("fbrelay_") {
        let verified = if let Some(ref sid) = query
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.db.verify_assist_relay_token_at(token, sid, now_ms)
        } else {
            state.db.verify_assist_relay_token_only(token, now_ms)
        };
        match verified {
            Ok(Some(rec)) if rec.consent_status == "approved" => UserId(rec.owner_user_id),
            Ok(Some(_)) => {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "host_consent_pending",
                    "Host has not yet approved this remote assist session",
                );
            }
            _ => {
                return err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_relay_token",
                    "Invalid, expired, or ended assist relay session",
                );
            }
        }
    } else if let Some(uid) = verify_user_bearer_token(token, &state) {
        uid
    } else {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "Session token is invalid, expired, or revoked",
        );
    };

    if state.config.turn_enabled() {
        let mut uris = state.config.stun_urls.clone();
        uris.extend(state.config.turn_urls.iter().cloned());
        let secret = state.config.turn_secret.as_deref().unwrap_or("");
        let turn_tok = generate_turn_token(effective_uid, secret, uris.clone(), 12);
        let ice_servers = vec![
            json!({
                "urls": state.config.stun_urls,
            }),
            json!({
                "urls": state.config.turn_urls,
                "username": turn_tok.username,
                "credential": turn_tok.credential,
            }),
        ];
        (
            StatusCode::OK,
            Json(json!({
                "turn_enabled": true,
                "ice_servers": ice_servers,
                "urls": turn_tok.uris,
                "username": turn_tok.username,
                "credential": turn_tok.credential,
                "ttl_seconds": 43200,
                "expires_at": turn_tok.expires_at.to_rfc3339(),
            })),
        )
            .into_response()
    } else {
        let uris = state.config.stun_urls.clone();
        let ice_servers = vec![json!({ "urls": uris })];
        (
            StatusCode::OK,
            Json(json!({
                "turn_enabled": false,
                "ice_servers": ice_servers,
                "urls": uris,
                "username": "",
                "credential": "",
                "ttl_seconds": 0,
                "expires_at": Value::Null,
            })),
        )
            .into_response()
    }
}

/// Builds the canonical `/api/v1/fabushi/remote/*` router (plus legacy-path aliases for new
/// remote capabilities such as host consent, telemetry, offline, thumbnail, and ICE servers).
pub fn fabushi_remote_router() -> Router<Arc<AppState>> {
    Router::new()
        // --- Canonical Fabushi Remote Devices & Cloud Plane ---
        .route("/api/v1/fabushi/remote/devices", get(remote_devices_list))
        .route(
            "/api/v1/fabushi/remote/devices/register",
            post(computers_local_register),
        )
        .route(
            "/api/v1/fabushi/remote/devices/poll",
            get(computers_local_poll),
        )
        .route(
            "/api/v1/fabushi/remote/devices/exec",
            post(computers_exec).layer(DefaultBodyLimit::max(EXEC_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/v1/fabushi/remote/devices/{node_id}/offline",
            post(remote_device_offline),
        )
        .route(
            "/api/v1/fabushi/remote/devices/{node_id}/thumbnail",
            get(remote_device_thumbnail),
        )
        .route(
            "/api/v1/fabushi/remote/devices/{node_id}/policy",
            patch(computers_policy_patch),
        )
        .route(
            "/api/v1/fabushi/remote/devices/{node_id}/test",
            post(computers_test),
        )
        .route(
            "/api/v1/fabushi/remote/devices/{node_id}",
            delete(computers_delete),
        )
        .route(
            "/api/v1/fabushi/remote/commands/{command_id}/approve",
            post(computers_command_approve),
        )
        .route(
            "/api/v1/fabushi/remote/commands/{command_id}/complete",
            post(computers_command_complete).layer(DefaultBodyLimit::max(EXEC_BODY_LIMIT_BYTES)),
        )
        .route("/api/v1/fabushi/remote/cloud", post(computers_cloud_upsert))
        .route("/api/v1/fabushi/remote/audit", get(remote_audit_list))
        // --- Canonical Fabushi Tailnet / DERP / STUN / ICE ---
        .route(
            "/api/v1/fabushi/remote/tailnet/register",
            post(tailnet_register),
        )
        .route("/api/v1/fabushi/remote/tailnet/netmap", get(tailnet_netmap))
        .route("/api/v1/fabushi/remote/tailnet/stun", get(tailnet_stun))
        .route("/api/v1/fabushi/remote/tailnet/derp", get(tailnet_derp_ws))
        .route("/api/v1/fabushi/remote/ice-servers", get(remote_ice_servers))
        // --- Canonical Fabushi Remote Assist, Sessions & WebRTC Signaling ---
        .route("/api/v1/fabushi/remote/assist/info", get(assist_info))
        .route(
            "/api/v1/fabushi/remote/assist/reset-code",
            post(assist_reset_code),
        )
        .route(
            "/api/v1/fabushi/remote/assist/set-code",
            post(assist_set_code),
        )
        .route("/api/v1/fabushi/remote/assist/allow", post(assist_allow))
        .route("/api/v1/fabushi/remote/assist/start", post(assist_start))
        .route(
            "/api/v1/fabushi/remote/assist/sessions/{session_id}/respond",
            post(assist_session_respond),
        )
        .route("/api/v1/fabushi/remote/sessions", get(remote_sessions_list))
        .route(
            "/api/v1/fabushi/remote/sessions/{session_id}/telemetry",
            post(remote_session_telemetry),
        )
        .route(
            "/api/v1/fabushi/remote/sessions/disconnect",
            post(remote_sessions_disconnect),
        )
        .route(
            "/api/v1/fabushi/remote/sessions/disconnect-all",
            post(remote_sessions_disconnect_all),
        )
        .route(
            "/api/v1/fabushi/remote/webrtc/signal",
            post(remote_webrtc_signal),
        )
        // --- Backward-compatible aliases under /api/v1/computers/* & /api/v1/remote/* ---
        .route(
            "/api/v1/computers/{node_id}/offline",
            post(remote_device_offline),
        )
        .route(
            "/api/v1/computers/{node_id}/thumbnail",
            get(remote_device_thumbnail),
        )
        .route("/api/v1/remote/ice-servers", get(remote_ice_servers))
        .route(
            "/api/v1/remote/assist/sessions/{session_id}/respond",
            post(assist_session_respond),
        )
        .route(
            "/api/v1/remote/sessions/{session_id}/telemetry",
            post(remote_session_telemetry),
        )
        .route("/api/v1/remote/audit", get(remote_audit_list))
}
