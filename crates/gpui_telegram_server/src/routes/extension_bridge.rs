//! Remote Chrome Extension WebSocket relay & REST control endpoints (`/api/v1/fabushi/browser/*`).
//!
//! Security invariants:
//! - Zero query-string tokens on `GET /api/v1/fabushi/browser/bridge` (`?token=` rejected with 400).
//! - HTTP `Origin` validation (`chrome-extension://<id>`, or loopback/empty ONLY when explicit
//!   `FABUSHI_EXTENSION_ALLOW_TEST_ORIGINS=1` is set) stops DNS-rebinding & CSWSH.
//! - First-frame `AuthChallenge` -> `AuthHello { auth: Bearer { token } }` -> `AuthOk` handshake
//!   validated against the exact same persistent + in-memory session verifier as `AuthBearer`.
//! - Inbound & outbound WebSocket frames strictly bounded to `<= 2 MiB` (`EXTENSION_MAX_WIRE_FRAME_BYTES`).
//! - All REST endpoints (`/extension/status`, `/extension/exec`, `/extension/emergency-stop`) are
//!   strictly scoped to `auth.user_id` and validate navigation URLs through `browser_policy` SSRF /
//!   origin guards before dispatching to `state.extension_hub`.

use crate::auth::session_store::TokenVerifyOutcome;
use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use bot_browser::{
    BotBrowserError, EXTENSION_CLIENT_KIND, EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS,
    EXTENSION_DEFAULT_HEARTBEAT_MS, EXTENSION_DEFAULT_PRESENCE_TTL_MS, EXTENSION_HOST_CAPABILITIES,
    EXTENSION_MAX_WIRE_FRAME_BYTES, EXTENSION_PROTOCOL_VERSION, ExtAuthProof, ExtBrowserCommand,
    ExtWireFrame, ExtensionHub, ExtensionSessionRegistration, NormalizedOrigin,
    OriginValidationPolicy, ValidatedWsOrigin, generate_random_hex_bytes, is_valid_extension_id,
    validate_and_canonicalize_navigation_url, validate_extension_ws_origin,
    validate_navigation_dns_ips, validate_ws_request_no_query_tokens,
};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use gpui_telegram_core::types::UserId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const WS_AUTH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_EXEC_TIMEOUT_MS: u64 = 1_000;
const MAX_DEVICE_ID_LEN: usize = 128;

/// Request body for `POST /api/v1/fabushi/browser/extension/exec`.
#[derive(Debug, Clone, Deserialize)]
pub struct ExtensionExecRequest {
    pub command: ExtBrowserCommand,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub namespaced_tab_id: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Optional request body for `POST /api/v1/fabushi/browser/extension/emergency-stop`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExtensionEmergencyStopRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/browser/extension/emergency-stop`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionEmergencyStopResponse {
    pub ok: bool,
    pub affected_sessions: usize,
    pub reason: String,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/browser/bridge", get(extension_bridge_ws))
        .route(
            "/api/v1/fabushi/browser/extension/status",
            get(extension_status),
        )
        .route("/api/v1/fabushi/browser/extension/exec", post(extension_exec))
        .route(
            "/api/v1/fabushi/browser/extension/emergency-stop",
            post(extension_emergency_stop),
        )
}

fn build_origin_policy() -> OriginValidationPolicy {
    let allowed_extension_ids = std::env::var("FABUSHI_EXTENSION_ALLOWED_IDS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let allow_loopback_or_empty_for_tests = std::env::var("FABUSHI_EXTENSION_ALLOW_TEST_ORIGINS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    OriginValidationPolicy {
        allowed_extension_ids,
        allow_loopback_or_empty_for_tests,
    }
}

/// `GET /api/v1/fabushi/browser/bridge` (WebSocket upgrade, first-frame Bearer auth).
pub async fn extension_bridge_ws(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
    ws_res: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Err(err) = validate_ws_request_no_query_tokens(uri.query()) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "query_tokens_forbidden",
            &err.to_string(),
        );
    }

    let origin_policy = build_origin_policy();
    let origin_header = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let validated_origin = match validate_extension_ws_origin(origin_header, &origin_policy) {
        Ok(origin) => origin,
        Err(err) => {
            return err_resp(StatusCode::FORBIDDEN, "disallowed_origin", &err.to_string());
        }
    };

    let ws = match ws_res {
        Ok(upgrade) => upgrade,
        Err(rej) => return rej.into_response(),
    };

    ws.max_message_size(EXTENSION_MAX_WIRE_FRAME_BYTES)
        .max_frame_size(EXTENSION_MAX_WIRE_FRAME_BYTES)
        .on_upgrade(move |socket| {
            handle_extension_ws_socket(state, validated_origin, origin_policy, socket)
        })
}

enum VerifyBearerOutcome {
    Authenticated(UserId),
    Invalid,
    StoreUnavailable,
}

fn verify_extension_bearer_token(state: &AppState, token: &str) -> VerifyBearerOutcome {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return VerifyBearerOutcome::Invalid;
    }
    match state.session_store.verify_token_with_status(trimmed) {
        Ok(TokenVerifyOutcome::Valid(rec)) => {
            VerifyBearerOutcome::Authenticated(UserId(rec.user_id))
        }
        Ok(TokenVerifyOutcome::Rejected) => VerifyBearerOutcome::Invalid,
        Ok(TokenVerifyOutcome::NotFound) => match state.session_manager.verify_token(trimmed) {
            Some(sess) => VerifyBearerOutcome::Authenticated(sess.user_id),
            None => VerifyBearerOutcome::Invalid,
        },
        Err(err) => {
            tracing::error!(
                phase = "extension_bridge_auth",
                error = %err,
                "Session store failed while verifying extension bridge Bearer token"
            );
            VerifyBearerOutcome::StoreUnavailable
        }
    }
}

struct SessionCleanupGuard {
    hub: Arc<ExtensionHub>,
    session_id: String,
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        self.hub.unregister_session(&self.session_id);
    }
}

async fn send_wire_frame(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    frame: &ExtWireFrame,
) -> bool {
    let Ok(payload) = frame.to_json_bounded() else {
        return false;
    };
    ws_tx.send(Message::Text(payload.into())).await.is_ok()
}

async fn send_auth_error_and_close(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    code: &str,
    message: &str,
) {
    let frame = ExtWireFrame::AuthError {
        code: code.to_string(),
        message: message.to_string(),
    };
    let _ = send_wire_frame(ws_tx, &frame).await;
    let _ = ws_tx
        .send(Message::Close(Some(CloseFrame {
            code: 4001,
            reason: code.to_string().into(),
        })))
        .await;
    let _ = ws_tx.flush().await;
}

async fn handle_extension_ws_socket(
    state: Arc<AppState>,
    validated_origin: ValidatedWsOrigin,
    origin_policy: OriginValidationPolicy,
    socket: WebSocket,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let Ok(nonce) = generate_random_hex_bytes(32) else {
        send_auth_error_and_close(&mut ws_tx, "entropy_error", "Failed generating auth nonce")
            .await;
        return;
    };
    let challenge = ExtWireFrame::AuthChallenge {
        nonce,
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        host_id: "fabushi-server".to_string(),
    };
    if !send_wire_frame(&mut ws_tx, &challenge).await {
        return;
    }

    let first_msg = match tokio::time::timeout(WS_AUTH_HANDSHAKE_TIMEOUT, ws_rx.next()).await {
        Ok(Some(Ok(Message::Text(txt)))) => txt.to_string(),
        Ok(Some(Ok(_))) => {
            send_auth_error_and_close(&mut ws_tx, "invalid_frame", "Expected text auth_hello")
                .await;
            return;
        }
        Ok(_) => return,
        Err(_) => {
            send_auth_error_and_close(&mut ws_tx, "auth_timeout", "Auth handshake timed out").await;
            return;
        }
    };

    let hello_frame = match ExtWireFrame::parse_bounded(&first_msg) {
        Ok(frame) => frame,
        Err(err) => {
            send_auth_error_and_close(&mut ws_tx, "invalid_frame", &err.to_string()).await;
            return;
        }
    };

    let registration = match hello_frame {
        ExtWireFrame::AuthHello {
            extension_id,
            extension_version,
            device_id,
            protocol_version,
            capabilities,
            client_kind,
            auth,
        } => {
            if protocol_version != EXTENSION_PROTOCOL_VERSION {
                send_auth_error_and_close(
                    &mut ws_tx,
                    "unsupported_version",
                    "Unsupported protocol version",
                )
                .await;
                return;
            }
            if client_kind != EXTENSION_CLIENT_KIND {
                send_auth_error_and_close(
                    &mut ws_tx,
                    "invalid_client_kind",
                    "client_kind must be extension",
                )
                .await;
                return;
            }
            let device_clean = device_id.trim();
            if !is_valid_extension_id(&extension_id)
                || device_clean.is_empty()
                || device_clean.len() > MAX_DEVICE_ID_LEN
            {
                send_auth_error_and_close(
                    &mut ws_tx,
                    "invalid_identity",
                    "Invalid extension_id or device_id",
                )
                .await;
                return;
            }
            if let ValidatedWsOrigin::ChromeExtension(ref origin_ext_id) = validated_origin {
                if origin_ext_id != &extension_id {
                    send_auth_error_and_close(
                        &mut ws_tx,
                        "origin_identity_mismatch",
                        "Origin extension_id does not match auth_hello extension_id",
                    )
                    .await;
                    return;
                }
            }
            if !origin_policy.allowed_extension_ids.is_empty()
                && !origin_policy
                    .allowed_extension_ids
                    .iter()
                    .any(|id| id == &extension_id)
            {
                send_auth_error_and_close(
                    &mut ws_tx,
                    "extension_not_allowed",
                    "Extension id is not allowlisted",
                )
                .await;
                return;
            }

            let token = match auth {
                ExtAuthProof::Bearer { token } => token,
                ExtAuthProof::HmacSha256 { .. } => {
                    send_auth_error_and_close(
                        &mut ws_tx,
                        "invalid_auth_method",
                        "Remote server relay requires Bearer authentication in auth_hello",
                    )
                    .await;
                    return;
                }
            };

            let user_id = match verify_extension_bearer_token(&state, &token) {
                VerifyBearerOutcome::Authenticated(uid) => uid,
                VerifyBearerOutcome::Invalid => {
                    send_auth_error_and_close(
                        &mut ws_tx,
                        "invalid_auth",
                        "Session token is invalid, expired, or revoked",
                    )
                    .await;
                    return;
                }
                VerifyBearerOutcome::StoreUnavailable => {
                    send_auth_error_and_close(
                        &mut ws_tx,
                        "auth_store_unavailable",
                        "Authentication store temporarily unavailable",
                    )
                    .await;
                    return;
                }
            };

            ExtensionSessionRegistration {
                member_id: user_id.raw().to_string(),
                device_id: device_clean.to_string(),
                extension_id,
                extension_version,
                capabilities,
            }
        }
        _ => {
            send_auth_error_and_close(
                &mut ws_tx,
                "expected_auth_hello",
                "First frame must be auth_hello",
            )
            .await;
            return;
        }
    };

    let (session_id, mut outbound_rx) = state.extension_hub.register_session(registration);
    let _cleanup = SessionCleanupGuard {
        hub: Arc::clone(&state.extension_hub),
        session_id: session_id.clone(),
    };

    let auth_ok = ExtWireFrame::AuthOk {
        session_id: session_id.clone(),
        host_capabilities: EXTENSION_HOST_CAPABILITIES
            .iter()
            .map(|c| (*c).to_string())
            .collect(),
        heartbeat_ms: EXTENSION_DEFAULT_HEARTBEAT_MS,
        presence_ttl_ms: EXTENSION_DEFAULT_PRESENCE_TTL_MS,
    };
    if !send_wire_frame(&mut ws_tx, &auth_ok).await {
        return;
    }

    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();
    let mut heartbeat = tokio::time::interval(Duration::from_millis(EXTENSION_DEFAULT_HEARTBEAT_MS));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;

    loop {
        tokio::select! {
            outbound = outbound_rx.recv() => {
                let Some(frame) = outbound else {
                    break;
                };
                if !send_wire_frame(&mut ws_tx, &frame).await {
                    break;
                }
            }
            inbound = ws_rx.next() => {
                match inbound {
                    Some(Ok(Message::Text(txt))) => {
                        let frame = match ExtWireFrame::parse_bounded(txt.as_str()) {
                            Ok(f) => f,
                            Err(err) => {
                                send_auth_error_and_close(&mut ws_tx, "invalid_frame", &err.to_string()).await;
                                break;
                            }
                        };
                        if let Err(err) = state.extension_hub.handle_incoming_frame(&session_id, frame) {
                            send_auth_error_and_close(&mut ws_tx, "protocol_error", &err.to_string()).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {
                        send_auth_error_and_close(&mut ws_tx, "unsupported_binary", "Binary frames are not supported").await;
                        break;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
            _ = heartbeat.tick() => {
                let ping = ExtWireFrame::Ping {
                    timestamp_ms: Utc::now().timestamp_millis(),
                };
                if !send_wire_frame(&mut ws_tx, &ping).await {
                    break;
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = ws_tx
                        .send(Message::Close(Some(CloseFrame {
                            code: 1001,
                            reason: "Server shutting down".into(),
                        })))
                        .await;
                    let _ = ws_tx.flush().await;
                    break;
                }
            }
        }
    }
}

/// `GET /api/v1/fabushi/browser/extension/status` (`AuthBearer`)
pub async fn extension_status(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let member_id = auth.user_id.raw().to_string();
    let status = state.extension_hub.member_status(&member_id);
    (StatusCode::OK, Json(status)).into_response()
}

fn origin_matches_block_rule(origin: &NormalizedOrigin, rule: &str) -> bool {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case(origin.as_str()) {
        return true;
    }
    let host = origin.host().to_ascii_lowercase();
    let rule_lower = trimmed.to_ascii_lowercase();
    if let Some(base) = rule_lower.strip_prefix("*.") {
        return host.len() > base.len() + 1
            && host.ends_with(base)
            && host.as_bytes()[host.len() - base.len() - 1] == b'.';
    }
    host == rule_lower
}

const MAX_PASTE_RICH_BYTES: usize = 256 * 1024;
const MAX_DIALOG_PROMPT_BYTES: usize = 8 * 1024;
const MAX_SELECT_VALUES: usize = 128;

async fn validate_and_sanitize_extension_command(
    command: ExtBrowserCommand,
    blocked_origins: &[String],
) -> Result<ExtBrowserCommand, BotBrowserError> {
    let command = match command {
        ExtBrowserCommand::Snapshot {
            tab_id,
            scope,
            all_frames,
        } => {
            let normalized_scope = match scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => None,
                Some(raw) => {
                    let norm = raw.to_ascii_lowercase().replace('-', "_");
                    if !matches!(norm.as_str(), "viewport" | "full_page" | "subtree") {
                        return Err(BotBrowserError::ScriptValidation(format!(
                            "Invalid snapshot scope '{raw}': expected viewport|full_page|subtree"
                        )));
                    }
                    Some(norm)
                }
            };
            ExtBrowserCommand::Snapshot {
                tab_id,
                scope: normalized_scope,
                all_frames,
            }
        }
        ExtBrowserCommand::WaitForSelector {
            tab_id,
            target,
            state,
            timeout_ms,
        } => {
            let normalized_state = match state.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => None,
                Some(raw) => {
                    let norm = raw.to_ascii_lowercase();
                    if !matches!(norm.as_str(), "visible" | "hidden" | "attached" | "detached") {
                        return Err(BotBrowserError::ScriptValidation(format!(
                            "Invalid wait_for_selector state '{raw}': expected visible|hidden|attached|detached"
                        )));
                    }
                    Some(norm)
                }
            };
            let clamped_timeout = timeout_ms.map(|ms| {
                ms.clamp(100, EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS)
            });
            ExtBrowserCommand::WaitForSelector {
                tab_id,
                target,
                state: normalized_state,
                timeout_ms: clamped_timeout,
            }
        }
        ExtBrowserCommand::PasteRich {
            tab_id,
            target,
            text,
            html,
        } => {
            if text.len() > MAX_PASTE_RICH_BYTES {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "paste_rich text exceeds {MAX_PASTE_RICH_BYTES} bytes"
                )));
            }
            if html.as_ref().is_some_and(|h| h.len() > MAX_PASTE_RICH_BYTES) {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "paste_rich html exceeds {MAX_PASTE_RICH_BYTES} bytes"
                )));
            }
            ExtBrowserCommand::PasteRich {
                tab_id,
                target,
                text,
                html,
            }
        }
        ExtBrowserCommand::HandleDialog {
            tab_id,
            accept,
            prompt_text,
        } => {
            if prompt_text
                .as_ref()
                .is_some_and(|p| p.len() > MAX_DIALOG_PROMPT_BYTES)
            {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "handle_dialog prompt_text exceeds {MAX_DIALOG_PROMPT_BYTES} bytes"
                )));
            }
            ExtBrowserCommand::HandleDialog {
                tab_id,
                accept,
                prompt_text,
            }
        }
        ExtBrowserCommand::SelectOption {
            tab_id,
            target,
            value,
            label,
            index,
            values,
        } => {
            if values.len() > MAX_SELECT_VALUES {
                return Err(BotBrowserError::ScriptValidation(format!(
                    "select_option values exceeds maximum {MAX_SELECT_VALUES} entries"
                )));
            }
            ExtBrowserCommand::SelectOption {
                tab_id,
                target,
                value,
                label,
                index,
                values,
            }
        }
        other => other,
    };

    let Some(raw_url) = command.navigation_url().map(str::to_string) else {
        return Ok(command);
    };
    let trimmed = raw_url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Err(BotBrowserError::OriginDenied {
            code: "invalid_scheme_or_credentials".to_string(),
            reason: "Only public HTTP(S) destinations are allowed via extension relay".to_string(),
        });
    }
    let (canonical_url, maybe_origin) =
        validate_and_canonicalize_navigation_url(trimmed, None, &[])?;
    let origin = maybe_origin.ok_or_else(|| BotBrowserError::OriginDenied {
        code: "invalid_scheme_or_credentials".to_string(),
        reason: "Navigation URL must resolve to a valid HTTP(S) origin".to_string(),
    })?;
    if blocked_origins
        .iter()
        .any(|rule| origin_matches_block_rule(&origin, rule))
    {
        return Err(BotBrowserError::OriginDenied {
            code: "explicit_blocklist".to_string(),
            reason: format!("Origin '{}' is explicitly blocked by user policy", origin.as_str()),
        });
    }
    validate_navigation_dns_ips(&canonical_url, None).await?;

    Ok(match command {
        ExtBrowserCommand::Open { .. } => ExtBrowserCommand::Open { url: canonical_url },
        ExtBrowserCommand::Navigate {
            tab_id, direction, ..
        } => ExtBrowserCommand::Navigate {
            tab_id,
            url: Some(canonical_url),
            direction,
        },
        other => other,
    })
}

fn map_browser_err(err: BotBrowserError) -> Response {
    match err {
        BotBrowserError::OriginDenied { code, reason } => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "origin_denied", "code": code, "message": reason })),
        )
            .into_response(),
        BotBrowserError::PermissionDenied(msg) => err_resp(StatusCode::FORBIDDEN, "forbidden", &msg),
        BotBrowserError::InvalidOrigin(msg) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_origin", &msg)
        }
        BotBrowserError::ScriptValidation(msg) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_command", &msg)
        }
        BotBrowserError::DialogBlocked {
            dialog_type,
            message,
        } => err_resp(
            StatusCode::CONFLICT,
            "dialog_blocked",
            &format!("Active JS {dialog_type} dialog blocked execution: {message}"),
        ),
        BotBrowserError::SidecarTimeout { method, timeout_ms } => err_resp(
            StatusCode::GATEWAY_TIMEOUT,
            "extension_timeout",
            &format!("Extension command '{method}' timed out after {timeout_ms}ms"),
        ),
        BotBrowserError::ControlCancelled(msg) => {
            err_resp(StatusCode::CONFLICT, "control_cancelled", &msg)
        }
        BotBrowserError::Cdp(msg) => {
            err_resp(StatusCode::SERVICE_UNAVAILABLE, "extension_unavailable", &msg)
        }
        other => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "extension_error",
            &other.to_string(),
        ),
    }
}

/// `POST /api/v1/fabushi/browser/extension/exec` (`AuthBearer`)
pub async fn extension_exec(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ExtensionExecRequest>,
) -> Response {
    let member_id = auth.user_id.raw().to_string();
    let member_policy = state.extension_hub.policy_for_member(&member_id);

    let validated_command = match validate_and_sanitize_extension_command(
        req.command,
        &member_policy.blocked_origins,
    )
    .await
    {
        Ok(cmd) => cmd,
        Err(err) => return map_browser_err(err),
    };

    let timeout = req.timeout_ms.map(|ms| {
        Duration::from_millis(ms.clamp(MIN_EXEC_TIMEOUT_MS, EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS))
    });

    let result = if let Some(ntid) = req
        .namespaced_tab_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state
            .extension_hub
            .execute_on_namespaced_tab(&member_id, ntid, validated_command, timeout)
            .await
    } else {
        let session_id = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        state
            .extension_hub
            .execute_command(&member_id, session_id, validated_command, timeout)
            .await
    };

    match result {
        Ok(outcome) => (StatusCode::OK, Json(outcome)).into_response(),
        Err(err) => map_browser_err(err),
    }
}

/// `POST /api/v1/fabushi/browser/extension/emergency-stop` (`AuthBearer`)
pub async fn extension_emergency_stop(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: ExtensionEmergencyStopRequest = if body.is_empty() {
        ExtensionEmergencyStopRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed JSON request body: {e}"),
                );
            }
        }
    };

    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Emergency stop triggered by user")
        .chars()
        .take(256)
        .collect::<String>();

    let member_id = auth.user_id.raw().to_string();
    let affected_sessions = state.extension_hub.trigger_emergency_stop(
        &member_id,
        reason.clone(),
        Some(format!("user:{}", auth.user_id.raw())),
    );

    (
        StatusCode::OK,
        Json(ExtensionEmergencyStopResponse {
            ok: true,
            affected_sessions,
            reason,
        }),
    )
        .into_response()
}
