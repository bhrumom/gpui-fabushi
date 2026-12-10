//! Ticketed WebSocket `/media` live streaming plane for `fabushi-guestd`.
//!
//! Protocol guarantees:
//! - Ticket validated in constant time BEFORE WebSocket upgrade (`?ticket=` or
//!   `Sec-WebSocket-Protocol: fabushi.ticket.<ticket>`): HTTP 401 on invalid/expired/revoked,
//!   HTTP 410 on explicitly closed session, HTTP 409 on viewer-limit exhaustion.
//! - Server-first handshake: `hello` followed immediately by `session_opened`.
//! - Bounded latest-frame video push via `WindowStreamHub` (`tokio::sync::watch`, zero unbounded
//!   queuing) with `AgentCursorPresenceDto` multi-cursor broadcasts.
//! - Interactive pointer/keyboard/scroll/takeover forwarding strictly gated by
//!   `ticket.interactive`, bound to `ticket.target`, and bounded to `MAX_WS_CLIENT_MESSAGE_BYTES`.

use crate::tickets::{
    MediaSessionSignal, MediaTicketManager, MediaViewerGuard, TicketError, ValidatedMediaTicket,
    extract_ws_ticket_and_subprotocol,
};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use fabushi_remote_engine::capture::window_stream::{
    WindowStreamCodec, WindowStreamConfig, WindowStreamHub,
};
use fabushi_remote_engine::cua_runtime::{FabushiCuaRuntime, TargetedActionRequest};
use futures::{SinkExt, StreamExt};
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, InputDeliveryMode, TakeoverController,
};
use gpui_telegram_proto::remote_control_contracts::{
    CursorShape, RemoteControlMode, RemoteControllerKind, RemoteSessionDto, StreamTargetKind,
    WindowStreamFrameDto, WindowStreamPolicyDto,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// Maximum inbound client control WebSocket message/frame size (64 KiB).
pub const MAX_WS_CLIENT_MESSAGE_BYTES: usize = 64 * 1024;

/// Maximum serialized outbound WebSocket JSON text frame size (6 MiB — accommodates base64 of <=4 MiB frame).
pub const MAX_WS_OUTBOUND_JSON_BYTES: usize = 6 * 1024 * 1024;

/// Server-to-client WebSocket `/media` protocol messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaServerMessage {
    Hello {
        protocol_version: u32,
        service: String,
        version: String,
        session_id: String,
        codecs: Vec<String>,
        max_frame_bytes: u32,
        max_client_message_bytes: usize,
        timestamp_ms: i64,
    },
    SessionOpened {
        session_id: String,
        target: StreamTargetKind,
        interactive: bool,
        max_fps: u32,
        max_dimension: u32,
        expires_at_ms: i64,
        policy: WindowStreamPolicyDto,
    },
    Frame {
        frame: WindowStreamFrameDto,
    },
    Presence {
        cursors: Vec<AgentCursorPresenceDto>,
        timestamp_ms: i64,
    },
    Stats {
        session_id: String,
        frames_since_attach: u64,
        last_frame_age_ms: u64,
        target_idle: bool,
        timestamp_ms: i64,
    },
    InputAck {
        action: String,
        delivered_mode: InputDeliveryMode,
        override_epoch: u64,
    },
    TakeoverState {
        controller: TakeoverController,
        override_epoch: u64,
    },
    Pong {
        seq: u64,
        timestamp_ms: i64,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Client-to-server WebSocket `/media` control messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaClientMessage {
    Pointer {
        action: String,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        end_x: Option<i32>,
        #[serde(default)]
        end_y: Option<i32>,
        #[serde(default)]
        scroll_x: Option<i32>,
        #[serde(default)]
        scroll_y: Option<i32>,
        #[serde(default)]
        nx: Option<f32>,
        #[serde(default)]
        ny: Option<f32>,
        #[serde(default)]
        delivery: Option<InputDeliveryMode>,
    },
    Keyboard {
        action: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default)]
        delivery: Option<InputDeliveryMode>,
    },
    Takeover,
    Handback,
    RequestKeyframe,
    GetStats,
    UpdateTuning {
        #[serde(default)]
        max_fps: Option<u32>,
        #[serde(default)]
        max_dimension: Option<u32>,
        #[serde(default)]
        codec: Option<String>,
    },
    Ping {
        #[serde(default)]
        seq: u64,
    },
    Close,
}

/// Shared dependencies needed by the `/media` WebSocket handler.
pub struct MediaWsContext {
    pub tickets: Arc<MediaTicketManager>,
    pub stream_hub: Arc<WindowStreamHub>,
    pub cua_runtime: Arc<FabushiCuaRuntime>,
    pub shutdown_rx: watch::Receiver<bool>,
}

/// Validates a media ticket during the HTTP Upgrade request and upgrades to `/media` WebSocket.
pub fn handle_media_ws_upgrade(
    ctx: Arc<MediaWsContext>,
    current_token_generation: u64,
    query_ticket: Option<&str>,
    headers: &HeaderMap,
    ws_res: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let proto_headers: Vec<&str> = headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();

    let (raw_ticket, selected_subproto) =
        match extract_ws_ticket_and_subprotocol(query_ticket, &proto_headers) {
            Ok(pair) => pair,
            Err(err) => return ticket_error_response(&err),
        };

    let (validated, viewer_guard) = match ctx
        .tickets
        .validate_and_acquire_viewer(&raw_ticket, current_token_generation)
    {
        Ok(ok) => ok,
        Err(err) => return ticket_error_response(&err),
    };

    let mut ws = match ws_res {
        Ok(upgrade) => upgrade,
        Err(rej) => return rej.into_response(),
    };

    if let Some(proto) = selected_subproto {
        ws = ws.protocols([proto]);
    }

    ws.max_message_size(MAX_WS_CLIENT_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| run_media_ws_session(ctx, validated, viewer_guard, socket))
}

fn ticket_error_response(err: &TicketError) -> Response {
    let status = match err {
        TicketError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        TicketError::Closed(_) => StatusCode::GONE,
        TicketError::TooManyViewers(_) => StatusCode::CONFLICT,
        TicketError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
        TicketError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({
            "error": {
                "code": err.code(),
                "message": err.message(),
            }
        })),
    )
        .into_response()
}

fn select_stream_codec(codecs: &[String]) -> WindowStreamCodec {
    for c in codecs {
        if let Some(parsed) = WindowStreamCodec::from_codec_name(c) {
            return parsed;
        }
    }
    WindowStreamCodec::Png
}

async fn send_server_msg(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    msg: &MediaServerMessage,
) -> bool {
    let Ok(payload) = serde_json::to_string(msg) else {
        return false;
    };
    if payload.len() > MAX_WS_OUTBOUND_JSON_BYTES {
        tracing::warn!(
            bytes = payload.len(),
            max = MAX_WS_OUTBOUND_JSON_BYTES,
            "dropping oversized outbound /media WebSocket frame"
        );
        return true;
    }
    ws_tx.send(Message::Text(payload.into())).await.is_ok()
}

async fn send_close(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    code: u16,
    reason: &'static str,
) {
    let _ = ws_tx
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

async fn run_media_ws_session(
    ctx: Arc<MediaWsContext>,
    ticket: ValidatedMediaTicket,
    viewer_guard: MediaViewerGuard,
    socket: WebSocket,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let now_ms = ctx.tickets.now_ms();
    // Subscribe to revocation / close signals BEFORE handshake & initial keyframe capture so
    // immediate token rotations never race ahead of the broadcast subscription.
    let mut signal_rx = ctx.tickets.subscribe_signals();
    let mut shutdown_rx = ctx.shutdown_rx.clone();

    // 1. Server-first handshake: `hello` -> `session_opened`.
    let hello = MediaServerMessage::Hello {
        protocol_version: 1,
        service: "fabushi-guestd".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        session_id: ticket.session_id.clone(),
        codecs: ticket.codecs.clone(),
        max_frame_bytes: ticket.policy.max_frame_bytes,
        max_client_message_bytes: MAX_WS_CLIENT_MESSAGE_BYTES,
        timestamp_ms: now_ms,
    };
    if !send_server_msg(&mut ws_tx, &hello).await {
        return;
    }

    let opened = MediaServerMessage::SessionOpened {
        session_id: ticket.session_id.clone(),
        target: ticket.target.clone(),
        interactive: ticket.interactive,
        max_fps: ticket.max_fps,
        max_dimension: ticket.max_dimension,
        expires_at_ms: ticket.expires_at_ms,
        policy: ticket.policy.clone(),
    };
    if !send_server_msg(&mut ws_tx, &opened).await {
        return;
    }

    // 2. Open or attach bounded latest-frame `WindowStreamSession` bound strictly to `ticket.target`.
    let stream_cfg = WindowStreamConfig {
        target: ticket.target.clone(),
        max_fps: ticket.max_fps,
        max_dimension: ticket.max_dimension,
        codec: select_stream_codec(&ticket.codecs),
        ring_capacity: 2,
        skip_identical_frames: true,
        include_cursor_overlay: true,
        max_frame_bytes: ticket.policy.max_frame_bytes as usize,
        fallback_bounds: None,
    };

    let (stream_session, newly_opened) = match ctx.stream_hub.get_session(&ticket.session_id) {
        Some(existing) => (existing, false),
        None => match ctx
            .stream_hub
            .open_session_with_id(ticket.session_id.clone(), stream_cfg)
        {
            Ok(sess) => (sess, true),
            Err(err) => {
                let _ = send_server_msg(
                    &mut ws_tx,
                    &MediaServerMessage::Error {
                        code: err.error_code().to_string(),
                        message: err.to_string(),
                    },
                )
                .await;
                send_close(&mut ws_tx, 1011, "stream unavailable").await;
                return;
            }
        },
    };

    let mut frame_rx = stream_session.subscribe_latest();
    let mut last_sent_seq: u64 = 0;
    let mut frames_since_attach: u64 = 0;

    // Keyframe-on-attach guarantee: deliver an immediate initial keyframe right after
    // `session_opened` so viewers decode immediately without waiting for `RequestKeyframe`.
    if newly_opened {
        let sess_init = Arc::clone(&stream_session);
        let initial_frame =
            tokio::task::spawn_blocking(move || sess_init.capture_next_frame()).await;
        if let Ok(Ok(Some(frame))) = initial_frame {
            last_sent_seq = frame.seq;
            frames_since_attach = frames_since_attach.saturating_add(1);
            let mut dto = frame.to_proto_dto();
            dto.is_keyframe = true;
            if !send_server_msg(&mut ws_tx, &MediaServerMessage::Frame { frame: dto }).await {
                return;
            }
        }
        let _ = stream_session.spawn_background_pump();
    } else if let Some(latest) = stream_session.latest_frame() {
        last_sent_seq = latest.seq;
        frames_since_attach = frames_since_attach.saturating_add(1);
        let mut dto = latest.to_proto_dto();
        dto.is_keyframe = true;
        if !send_server_msg(&mut ws_tx, &MediaServerMessage::Frame { frame: dto }).await {
            return;
        }
    }

    // Send initial presence snapshot if any cursors are already active.
    let mut last_presence = ctx.cua_runtime.list_presence();
    if !last_presence.is_empty() {
        let _ = send_server_msg(
            &mut ws_tx,
            &MediaServerMessage::Presence {
                cursors: last_presence.clone(),
                timestamp_ms: ctx.tickets.now_ms(),
            },
        )
        .await;
    }

    let mut presence_tick = tokio::time::interval(Duration::from_millis(250));
    presence_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let remaining_ms = (ticket.expires_at_ms - ctx.tickets.now_ms()).max(1) as u64;
    let expiry_sleep = tokio::time::sleep(Duration::from_millis(remaining_ms));
    tokio::pin!(expiry_sleep);

    let viewer_control_sid = format!("media-viewer-{}", ticket.session_id);
    let mut viewer_lease_acquired = false;

    loop {
        tokio::select! {
            biased;
            _ = &mut expiry_sleep => {
                send_close(&mut ws_tx, 4002, "ticket expired").await;
                break;
            }
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    send_close(&mut ws_tx, 1001, "server shutting down").await;
                    break;
                }
            }
            sig = signal_rx.recv() => {
                match sig {
                    Ok(MediaSessionSignal::SessionClosed { session_id })
                        if session_id == ticket.session_id =>
                    {
                        send_close(&mut ws_tx, 1000, "session closed").await;
                        break;
                    }
                    Ok(MediaSessionSignal::TokenRotated { new_generation })
                        if ticket.policy.revoke_on_token_rotation
                            && new_generation > ticket.token_generation =>
                    {
                        send_close(&mut ws_tx, 4001, "token rotated").await;
                        break;
                    }
                    _ => {}
                }
            }
            changed = frame_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let maybe_frame = frame_rx.borrow_and_update().clone();
                if let Some(frame) = maybe_frame {
                    if frame.seq > last_sent_seq {
                        last_sent_seq = frame.seq;
                        frames_since_attach = frames_since_attach.saturating_add(1);
                        let dto = frame.to_proto_dto();
                        if !send_server_msg(&mut ws_tx, &MediaServerMessage::Frame { frame: dto }).await {
                            break;
                        }
                    }
                }
            }
            _ = presence_tick.tick() => {
                let current = ctx.cua_runtime.list_presence();
                if current != last_presence {
                    last_presence = current.clone();
                    if !send_server_msg(
                        &mut ws_tx,
                        &MediaServerMessage::Presence {
                            cursors: current,
                            timestamp_ms: ctx.tickets.now_ms(),
                        },
                    ).await {
                        break;
                    }
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        if txt.len() > MAX_WS_CLIENT_MESSAGE_BYTES {
                            let _ = send_server_msg(
                                &mut ws_tx,
                                &MediaServerMessage::Error {
                                    code: "message_too_large".to_string(),
                                    message: format!(
                                        "client message exceeds {MAX_WS_CLIENT_MESSAGE_BYTES} byte limit"
                                    ),
                                },
                            ).await;
                            send_close(&mut ws_tx, 1009, "message too large").await;
                            break;
                        }
                        let parsed = match serde_json::from_str::<MediaClientMessage>(&txt) {
                            Ok(m) => m,
                            Err(err) => {
                                let _ = send_server_msg(
                                    &mut ws_tx,
                                    &MediaServerMessage::Error {
                                        code: "invalid_message".to_string(),
                                        message: format!("invalid client media message: {err}"),
                                    },
                                ).await;
                                continue;
                            }
                        };

                        match parsed {
                            MediaClientMessage::Ping { seq } => {
                                if !send_server_msg(
                                    &mut ws_tx,
                                    &MediaServerMessage::Pong {
                                        seq,
                                        timestamp_ms: ctx.tickets.now_ms(),
                                    },
                                ).await {
                                    break;
                                }
                            }
                            MediaClientMessage::Close => {
                                send_close(&mut ws_tx, 1000, "client requested close").await;
                                break;
                            }
                            MediaClientMessage::RequestKeyframe => {
                                let sess = Arc::clone(&stream_session);
                                if let Ok(Ok(Some(frame))) =
                                    tokio::task::spawn_blocking(move || sess.capture_next_frame())
                                        .await
                                {
                                    last_sent_seq = frame.seq;
                                    frames_since_attach = frames_since_attach.saturating_add(1);
                                    let mut dto = frame.to_proto_dto();
                                    dto.is_keyframe = true;
                                    let _ = send_server_msg(
                                        &mut ws_tx,
                                        &MediaServerMessage::Frame { frame: dto },
                                    )
                                    .await;
                                }
                            }
                            MediaClientMessage::GetStats => {
                                let m = stream_session.metrics();
                                if !send_server_msg(
                                    &mut ws_tx,
                                    &MediaServerMessage::Stats {
                                        session_id: ticket.session_id.clone(),
                                        frames_since_attach,
                                        last_frame_age_ms: m.last_frame_age_ms,
                                        target_idle: m.target_idle,
                                        timestamp_ms: ctx.tickets.now_ms(),
                                    },
                                )
                                .await
                                {
                                    break;
                                }
                            }
                            MediaClientMessage::UpdateTuning { max_fps, max_dimension, codec } => {
                                let clamped_fps = max_fps.map(|f| f.min(ticket.max_fps));
                                let clamped_dim = max_dimension.map(|d| d.min(ticket.max_dimension));
                                let parsed_codec = codec.as_deref().and_then(WindowStreamCodec::from_codec_name);
                                stream_session.update_tuning(clamped_fps, clamped_dim, parsed_codec);
                            }
                            MediaClientMessage::Takeover => {
                                if !ticket.interactive {
                                    let _ = send_server_msg(
                                        &mut ws_tx,
                                        &MediaServerMessage::Error {
                                            code: "read_only_stream".to_string(),
                                            message: "stream ticket is watch-only (interactive=false)".to_string(),
                                        },
                                    ).await;
                                    continue;
                                }
                                let lease_dto = make_viewer_session(&viewer_control_sid);
                                match ctx.cua_runtime.control_hub().acquire_exclusive_lease(lease_dto, true) {
                                    Ok(_) => {
                                        viewer_lease_acquired = true;
                                        let epoch = ctx.cua_runtime.control_hub().override_epoch();
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::TakeoverState {
                                                controller: TakeoverController::User,
                                                override_epoch: epoch,
                                            },
                                        ).await;
                                    }
                                    Err(err) => {
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::Error {
                                                code: err.error_code().to_string(),
                                                message: err.to_string(),
                                            },
                                        ).await;
                                    }
                                }
                            }
                            MediaClientMessage::Handback => {
                                if viewer_lease_acquired {
                                    ctx.cua_runtime
                                        .control_hub()
                                        .finish_ephemeral_session(&viewer_control_sid);
                                    ctx.cua_runtime.leave_session(&viewer_control_sid);
                                    viewer_lease_acquired = false;
                                }
                                let epoch = ctx.cua_runtime.control_hub().override_epoch();
                                let _ = send_server_msg(
                                    &mut ws_tx,
                                    &MediaServerMessage::TakeoverState {
                                        controller: TakeoverController::Agent,
                                        override_epoch: epoch,
                                    },
                                ).await;
                            }
                            MediaClientMessage::Pointer {
                                action,
                                x,
                                y,
                                end_x,
                                end_y,
                                scroll_x,
                                scroll_y,
                                nx,
                                ny,
                                delivery,
                            } => {
                                if !ticket.interactive {
                                    let _ = send_server_msg(
                                        &mut ws_tx,
                                        &MediaServerMessage::Error {
                                            code: "read_only_stream".to_string(),
                                            message: "pointer input rejected: stream ticket is read-only".to_string(),
                                        },
                                    ).await;
                                    continue;
                                }
                                if !viewer_lease_acquired {
                                    if ctx
                                        .cua_runtime
                                        .control_hub()
                                        .acquire_exclusive_lease(
                                            make_viewer_session(&viewer_control_sid),
                                            true,
                                        )
                                        .is_ok()
                                    {
                                        viewer_lease_acquired = true;
                                    }
                                }
                                let req = TargetedActionRequest {
                                    session_id: Some(viewer_control_sid.clone()),
                                    expected_override_epoch: None,
                                    target: ticket.target.to_action_target(),
                                    delivery: delivery.unwrap_or(InputDeliveryMode::Auto),
                                    action: action.clone(),
                                    element_token: None,
                                    x,
                                    y,
                                    end_x,
                                    end_y,
                                    scroll_x,
                                    scroll_y,
                                    text: None,
                                    key: None,
                                    modifiers: Vec::new(),
                                    expected_frame_id: None,
                                    ..TargetedActionRequest::default()
                                };
                                let exec_res = ctx.cua_runtime.execute_targeted_action(&req).await;
                                // Record human presence AFTER execute_targeted_action so the CUA
                                // runtime's internal presence write cannot overwrite `is_human: true`.
                                if let (Some(cx), Some(cy)) = (nx, ny) {
                                    let inferred_shape = match action.trim().to_ascii_lowercase().as_str() {
                                        "drag" => CursorShape::Grabbing,
                                        "click" | "left_click" | "double_click" | "right_click" => {
                                            CursorShape::Pointer
                                        }
                                        "scroll" => CursorShape::Move,
                                        _ => CursorShape::Arrow,
                                    };
                                    let _ = ctx.cua_runtime.update_presence(AgentCursorPresenceDto {
                                        session_id: viewer_control_sid.clone(),
                                        label: "User".to_string(),
                                        x: x.unwrap_or(0),
                                        y: y.unwrap_or(0),
                                        nx: cx,
                                        ny: cy,
                                        shape: inferred_shape.as_str().to_string(),
                                        badge: Some("Human".to_string()),
                                        active_action: Some(action.clone()),
                                        is_human: true,
                                        updated_at_ms: chrono::Utc::now().timestamp_millis(),
                                        cursor_shape: Some(inferred_shape),
                                        ..AgentCursorPresenceDto::default()
                                    });
                                }
                                match exec_res {
                                    Ok(res) => {
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::InputAck {
                                                action: res.action,
                                                delivered_mode: res.delivered_mode,
                                                override_epoch: res.override_epoch,
                                            },
                                        ).await;
                                    }
                                    Err(err) => {
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::Error {
                                                code: err.error_code().to_string(),
                                                message: err.to_string(),
                                            },
                                        ).await;
                                    }
                                }
                            }
                            MediaClientMessage::Keyboard {
                                action,
                                text,
                                key,
                                modifiers,
                                delivery,
                            } => {
                                if !ticket.interactive {
                                    let _ = send_server_msg(
                                        &mut ws_tx,
                                        &MediaServerMessage::Error {
                                            code: "read_only_stream".to_string(),
                                            message: "keyboard input rejected: stream ticket is read-only".to_string(),
                                        },
                                    ).await;
                                    continue;
                                }
                                if !viewer_lease_acquired {
                                    if ctx
                                        .cua_runtime
                                        .control_hub()
                                        .acquire_exclusive_lease(
                                            make_viewer_session(&viewer_control_sid),
                                            true,
                                        )
                                        .is_ok()
                                    {
                                        viewer_lease_acquired = true;
                                    }
                                }
                                let req = TargetedActionRequest {
                                    session_id: Some(viewer_control_sid.clone()),
                                    expected_override_epoch: None,
                                    target: ticket.target.to_action_target(),
                                    delivery: delivery.unwrap_or(InputDeliveryMode::Auto),
                                    action: action.clone(),
                                    element_token: None,
                                    x: None,
                                    y: None,
                                    end_x: None,
                                    end_y: None,
                                    scroll_x: None,
                                    scroll_y: None,
                                    text,
                                    key,
                                    modifiers,
                                    expected_frame_id: None,
                                    ..TargetedActionRequest::default()
                                };
                                match ctx.cua_runtime.execute_targeted_action(&req).await {
                                    Ok(res) => {
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::InputAck {
                                                action: res.action,
                                                delivered_mode: res.delivered_mode,
                                                override_epoch: res.override_epoch,
                                            },
                                        ).await;
                                    }
                                    Err(err) => {
                                        let _ = send_server_msg(
                                            &mut ws_tx,
                                            &MediaServerMessage::Error {
                                                code: err.error_code().to_string(),
                                                message: err.to_string(),
                                            },
                                        ).await;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {
                        let _ = send_server_msg(
                            &mut ws_tx,
                            &MediaServerMessage::Error {
                                code: "unsupported_binary_frame".to_string(),
                                message: "binary client frames are unsupported; send bounded JSON control frames".to_string(),
                            },
                        ).await;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }

    if viewer_lease_acquired {
        ctx.cua_runtime
            .control_hub()
            .finish_ephemeral_session(&viewer_control_sid);
        ctx.cua_runtime.leave_session(&viewer_control_sid);
    }
    if viewer_guard.release() == 0 {
        ctx.stream_hub.close_session(&ticket.session_id);
    }
}

fn make_viewer_session(session_id: &str) -> RemoteSessionDto {
    RemoteSessionDto {
        session_id: session_id.to_string(),
        controller_kind: RemoteControllerKind::OwnDevice,
        controller_name: "Fabushi Media Viewer".to_string(),
        controller_platform: std::env::consts::OS.to_string(),
        controller_id: format!("guest-media:{session_id}"),
        target_node_id: "guest:local".to_string(),
        target_device_id: "fabushi-guestd".to_string(),
        mode: RemoteControlMode::Desktop,
        ..Default::default()
    }
}
