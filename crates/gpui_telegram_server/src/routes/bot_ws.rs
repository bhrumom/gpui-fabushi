use crate::db::miniapp_store::percent_decode_component;
use crate::routes::telegram_bot_api::{bot_err, extract_bot_auth_header};
use crate::server::AppState;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// GET /api/v1/bots/ws
/// Real-time WebSocket push gateway for external & first-party bots.
/// Authenticates via `Authorization: Bot <token>` or `?token=<token>` BEFORE WS upgrade.
pub async fn bot_ws_upgrade(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws_res: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let token = extract_bot_auth_header(&headers)
        .map(str::to_string)
        .or_else(|| {
            query
                .get("token")
                .map(|t| percent_decode_component(t).trim().to_string())
        })
        .unwrap_or_default();

    if token.is_empty() {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    }

    let Some(bot) = state.db.get_bot_by_token(&token).ok().flatten() else {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    };

    let ws = match ws_res {
        Ok(w) => w,
        Err(rej) => return rej.into_response(),
    };

    let offset = query.get("offset").and_then(|s| s.trim().parse::<i64>().ok());
    let allowed_updates: Option<HashSet<String>> = query.get("allowed_updates").and_then(|raw| {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(raw) {
            let set: HashSet<String> = arr
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if set.is_empty() { None } else { Some(set) }
        } else {
            let set: HashSet<String> = raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if set.is_empty() { None } else { Some(set) }
        }
    });

    let bot_user_id = bot.bot_user_id;
    let webhook_active = !bot.webhook_url.trim().is_empty();

    ws.on_upgrade(move |socket| {
        handle_bot_ws_socket(state, bot_user_id, webhook_active, offset, allowed_updates, socket)
    })
}

fn update_matches_filter(upd: &Value, allowed: Option<&HashSet<String>>) -> bool {
    let Some(filter) = allowed.filter(|s| !s.is_empty()) else {
        return true;
    };
    upd.as_object()
        .is_some_and(|obj| obj.keys().any(|k| k != "update_id" && filter.contains(k)))
}

async fn handle_bot_ws_socket(
    state: Arc<AppState>,
    bot_user_id: i64,
    webhook_active: bool,
    offset: Option<i64>,
    allowed_updates: Option<HashSet<String>>,
    socket: WebSocket,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let channel = state.bot_event_hub.channel_for(bot_user_id);
    let mut update_rx = channel.tx.subscribe();
    let mut disconnect_rx = channel.disconnect_tx.subscribe();
    let _ = disconnect_rx.borrow_and_update();
    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();

    let mut last_replayed_id: i64 = 0;
    if let Some(off) = offset {
        if !webhook_active {
            if let Ok(records) = state.db.get_bot_api_updates_filtered(
                bot_user_id,
                Some(off),
                100,
                allowed_updates.as_ref(),
            ) {
                for rec in records {
                    let mut map = match serde_json::from_str::<Value>(&rec.payload_json) {
                        Ok(Value::Object(m)) => m,
                        _ => Map::new(),
                    };
                    map.insert("update_id".to_string(), json!(rec.update_id));
                    let upd = Value::Object(map);
                    last_replayed_id = last_replayed_id.max(rec.update_id);
                    if let Ok(text) = serde_json::to_string(&upd) {
                        if ws_tx.send(Message::Text(text.into())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }

    let hb_secs = state.config.ws_heartbeat_interval_secs.max(15);
    let mut ping_ticker = tokio::time::interval(Duration::from_secs(hb_secs));
    ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_ticker.tick().await;

    loop {
        tokio::select! {
            recv_res = update_rx.recv() => {
                match recv_res {
                    Ok(upd) => {
                        let uid = upd.get("update_id").and_then(|v| v.as_i64()).unwrap_or(0);
                        if uid > 0 && uid <= last_replayed_id {
                            continue;
                        }
                        if !update_matches_filter(&upd, allowed_updates.as_ref()) {
                            continue;
                        }
                        if let Ok(text) = serde_json::to_string(&upd) {
                            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(bot_user_id, skipped, "Bot WS receiver lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            changed = disconnect_rx.changed() => {
                if changed.is_ok() {
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                        code: 4001,
                        reason: "Bot token rotated".into(),
                    }))).await;
                    let _ = ws_tx.flush().await;
                }
                break;
            }
            _ = shutdown_rx.changed() => {
                let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "Server shutting down".into(),
                }))).await;
                let _ = ws_tx.flush().await;
                break;
            }
            _ = ping_ticker.tick() => {
                if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }
}
