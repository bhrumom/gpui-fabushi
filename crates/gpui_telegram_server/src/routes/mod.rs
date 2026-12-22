pub mod acp;
pub mod actions;
pub mod analytics_wallet;
pub mod auth_advanced;
pub mod auth_factors;
pub mod automation_apps;
pub mod billing;
pub mod billing_admin;
pub mod billing_cn;
pub mod billing_pages;
pub mod billing_stripe;
pub mod bot_media_ingress;
pub mod bot_ws;
pub mod bots_miniapps;
pub mod chat_extras;
pub mod chat_lifecycle;
pub mod community;
pub mod computers;
pub mod creations;
pub mod creator_bot;
pub mod devices;
pub mod e2ee;
pub mod extension_bridge;
pub mod extension_sign_in;
pub mod fabushi_federation;
pub mod fabushi_harness;
pub mod fabushi_miniapp_mount;
pub mod fabushi_miniapp_proxy;
pub mod fabushi_moments;
pub mod fabushi_proactive;
pub mod fabushi_scenes;
pub mod fabushi_shop;
pub mod fabushi_tasks;
pub mod fabushi_workflows;
pub mod fapp_apps;
pub mod fapp_moderation;
pub mod fapp_repo;
pub mod hermes;
pub mod hermes_opencode;
pub mod im_parity;
pub mod integrations_api;
pub mod link_preview;
pub mod magpie_api;
pub mod marketplace;
pub mod marketplace_support;
pub mod mcp_oauth;
pub mod media;
pub mod messages;
pub mod miniapp_auth;
pub mod miniapp_payments;
pub mod moderation;
pub mod moments_reco_bridge;
pub mod official_mcp;
pub mod official_mcp_connectors;
pub mod privacy;
pub mod remote_api;
pub mod remote_assist;
pub mod social;
pub mod sync_polls;
pub mod tailnet;
pub mod telegram_bot_api;
pub mod telegram_bot_api_admin;
pub mod telegram_bot_api_media;
pub mod updates;
pub mod user_vault;
pub mod users;

pub use fabushi_harness::{
    canonical_router as fabushi_harness_router, legacy_prefix_deprecation_middleware,
};

use crate::db::schema::{ChatMemberRecord, ChatRecord, UserRecord};
use crate::server::AppState;
use axum::{
    body::Bytes,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_core::types::{ChatId, PeerId, UserId};
use gpui_telegram_proto::contracts::UserProfileDto;
use gpui_telegram_proto::message::DeleteTombstone;
use gpui_telegram_proto::sync::{PtsUpdate, UpdateEvent};
use gpui_telegram_proto::ws::WsServerFrame;
use serde_json::{Value, json};

pub fn err_resp(status: StatusCode, code: &str, msg: &str) -> Response {
    if status.is_server_error() {
        tracing::error!(
            status = status.as_u16(),
            error_code = %code,
            phase = "http_error_response",
            error = %::fabushi_harness::engine::p0::bounded_diag_snippet(msg, 300),
            "Returning 5xx HTTP error response"
        );
    }
    (status, Json(json!({ "error": code, "message": msg }))).into_response()
}

pub fn err_resp_with_hint(status: StatusCode, code: &str, msg: &str, hint: &str) -> Response {
    if status.is_server_error() {
        tracing::error!(
            status = status.as_u16(),
            error_code = %code,
            phase = "http_error_response",
            error = %::fabushi_harness::engine::p0::bounded_diag_snippet(msg, 300),
            "Returning 5xx HTTP error response"
        );
    }
    (
        status,
        Json(json!({ "error": code, "message": msg, "hint": hint })),
    )
        .into_response()
}

pub fn parse_json_object(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Err(err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "Request body cannot be empty",
            "Send a JSON object payload with header `Content-Type: application/json` (e.g. `{}`).",
        ));
    }
    let val: Value = serde_json::from_slice(bytes).map_err(|e| {
        err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Malformed JSON request body: {e}"),
            "Fix JSON syntax and send a valid UTF-8 JSON object with `Content-Type: application/json`.",
        )
    })?;
    if !val.is_object() {
        let got = ::fabushi_harness::engine::p0::json_type_name(&val);
        return Err(err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_payload",
            &format!("Expected top-level JSON object, got JSON {got}"),
            "Wrap parameters in a JSON object `{ ... }` rather than a bare array, string, or scalar.",
        ));
    }
    Ok(val)
}

pub fn map_telegram_err(err: TelegramError) -> Response {
    match err {
        TelegramError::Auth(m) | TelegramError::AuthFailed(m) => err_resp_with_hint(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            &m,
            "Re-authenticate via POST /api/v1/auth/login and pass `Authorization: Bearer <token>`.",
        ),
        TelegramError::NotFound(m) => err_resp(StatusCode::NOT_FOUND, "not_found", &m),
        TelegramError::PermissionDenied(m) => err_resp(StatusCode::FORBIDDEN, "forbidden", &m),
        TelegramError::Validation(m) => {
            if m.contains("nonce conflict") {
                err_resp(StatusCode::CONFLICT, "nonce_conflict", &m)
            } else {
                err_resp(StatusCode::BAD_REQUEST, "validation_error", &m)
            }
        }
        TelegramError::Database(db_err) => {
            tracing::error!(
                phase = "route_storage",
                error_code = "database_error",
                error = %::fabushi_harness::engine::p0::bounded_diag_snippet(&db_err.to_string(), 300),
                "Database error mapped to HTTP 500"
            );
            err_resp_with_hint(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "Internal storage error",
                "Retry once; if the issue persists, check server logs correlated by `x-request-id`.",
            )
        }
        other => {
            let safe_msg = ::fabushi_harness::engine::p0::bounded_diag_snippet(&other.to_string(), 300);
            err_resp(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &safe_msg)
        }
    }
}

pub fn check_active_membership(
    state: &AppState,
    chat_id: ChatId,
    user_id: UserId,
) -> Result<(ChatRecord, Option<ChatMemberRecord>, bool), Response> {
    let chat = match state.db.get_chat(chat_id) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err(err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                "Chat not found",
            ));
        }
        Err(err) => {
            tracing::error!(
                chat_id = chat_id.0,
                user_id = user_id.0,
                phase = "check_membership_chat",
                error_code = "database_error",
                error = %err,
                "Failed querying chat during membership check"
            );
            return Err(err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "Failed to query chat",
            ));
        }
    };
    let member = match state.db.get_chat_member(chat_id, user_id) {
        Ok(m) => m,
        Err(err) => {
            tracing::error!(
                chat_id = chat_id.0,
                user_id = user_id.0,
                phase = "check_membership_member",
                error_code = "database_error",
                error = %err,
                "Failed querying chat member during membership check"
            );
            return Err(err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "Failed to query membership",
            ));
        }
    };
    if chat.creator_id == user_id {
        return Ok((chat, member, true));
    }
    let Some(m) = member else {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller is not a member of this chat",
        ));
    };
    if crate::db::ServerDatabase::is_inactive_member_role(&m.role) {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller membership is not active",
        ));
    }
    let is_admin = crate::db::ServerDatabase::is_admin_member_role(&m.role);
    Ok((chat, Some(m), is_admin))
}

pub fn broadcast_chat_pts(state: &AppState, chat_id: ChatId, pts_update: PtsUpdate) {
    state.gateway_hub.broadcast_to_chat_and_members(
        chat_id,
        None,
        WsServerFrame::PtsPush(pts_update),
    );
}

pub fn broadcast_chat_event(state: &AppState, chat_id: ChatId, ev: UpdateEvent) {
    state
        .gateway_hub
        .broadcast_to_chat_and_members(chat_id, None, WsServerFrame::Update(ev));
}

pub async fn enforce_ttl_expiry(state: &AppState) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let purged = match state.db.purge_expired_ttl_messages(now_ms) {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(
                phase = "ttl_expiry_purge",
                error_code = "ttl_purge_db_error",
                error = %err,
                "Failed purging expired TTL messages from SQLite"
            );
            return;
        }
    };
    if purged.is_empty() {
        return;
    }
    for (chat_id, msg_ids) in purged {
        for &mid in &msg_ids {
            state
                .search_indexer
                .delete_chat_message_nonblocking(chat_id.0.to_string(), mid.0.to_string());
        }
        let tombstone = DeleteTombstone::new(PeerId::Chat(chat_id), msg_ids, true);
        broadcast_chat_event(state, chat_id, UpdateEvent::DeleteMessages(tombstone));
    }
    if let Err(err) = state.search_indexer.commit().await {
        tracing::warn!(
            phase = "ttl_expiry_search_commit",
            error_code = "search_index_commit_failed",
            error = %err,
            "Failed committing Tantivy deletes after TTL message purge"
        );
    }
}

pub fn user_record_to_profile(state: &AppState, u: &UserRecord) -> UserProfileDto {
    crate::routes::privacy::redact_user_profile_for_viewer(state, u, None)
}

pub fn user_record_to_profile_for_viewer(
    state: &AppState,
    u: &UserRecord,
    viewer: Option<UserId>,
) -> UserProfileDto {
    crate::routes::privacy::redact_user_profile_for_viewer(state, u, viewer)
}

pub fn issue_persistent_session(
    state: &AppState,
    user: &UserRecord,
    device_name: &str,
) -> gpui_telegram_proto::contracts::AuthResponse {
    let created_at = chrono::DateTime::from_timestamp_millis(user.created_at_ms)
        .unwrap_or_else(chrono::Utc::now);
    let username = user
        .username
        .clone()
        .unwrap_or_else(|| format!("user_{}", user.user_id.0));
    let account_gen = user.account_generation.max(1);
    let ttl_secs = 30 * 24 * 3600u64;
    let auth_version = state
        .db
        .get_user_split_key_auth_by_id(user.user_id)
        .ok()
        .flatten()
        .map(|r| r.auth_version)
        .unwrap_or(1);

    if let Ok((sess_rec, token)) = state.session_store.issue_session(
        user.user_id.raw(),
        device_name,
        "gpui_desktop",
        env!("CARGO_PKG_VERSION"),
        account_gen,
        ttl_secs,
    ) {
        let expires_at = chrono::DateTime::from_timestamp_millis(sess_rec.expires_at_ms)
            .unwrap_or_else(chrono::Utc::now);
        return gpui_telegram_proto::contracts::AuthResponse {
            user_id: user.user_id.raw(),
            username,
            session_id: sess_rec.session_id,
            token,
            first_name: Some(user.first_name.clone()),
            last_name: user.last_name.clone(),
            account_generation: Some(sess_rec.account_generation),
            created_at: Some(created_at.to_rfc3339()),
            expires_at: Some(expires_at.to_rfc3339()),
            auth_version,
        };
    }

    let mem_user = crate::auth::session_manager::UserRecord {
        user_id: user.user_id,
        username: username.clone(),
        first_name: user.first_name.clone(),
        last_name: user.last_name.clone(),
        password_hash: user.password_hash.clone().unwrap_or_default(),
        created_at,
    };
    state.session_manager.insert_user(mem_user);
    let (session, token) =
        state
            .session_manager
            .create_session(user.user_id, device_name, chrono::Duration::days(30));
    gpui_telegram_proto::contracts::AuthResponse {
        user_id: user.user_id.raw(),
        username,
        session_id: session.session_id,
        token,
        first_name: Some(user.first_name.clone()),
        last_name: user.last_name.clone(),
        account_generation: Some(account_gen),
        created_at: Some(created_at.to_rfc3339()),
        expires_at: Some(session.expires_at.to_rfc3339()),
        auth_version,
    }
}
