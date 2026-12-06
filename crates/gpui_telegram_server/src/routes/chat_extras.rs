use crate::routes::{
    broadcast_chat_event, check_active_membership, enforce_ttl_expiry, err_resp, map_telegram_err,
    parse_json_object,
};
use crate::server::{AppState, AuthBearer, ensure_user_welcome_bot};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use gpui_telegram_core::types::{ChatId, MsgId, PeerId};
use gpui_telegram_proto::contracts::UpsertFolderRequest;
use gpui_telegram_proto::message::DeleteTombstone;
use gpui_telegram_proto::sync::UpdateEvent;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

fn chat_detail_with_flag(
    state: &AppState,
    user_id: gpui_telegram_core::types::UserId,
    chat_id: ChatId,
    flag_key: &str,
) -> serde_json::Value {
    if let Ok(Some(chat)) = state.db.get_chat(chat_id) {
        let mut val = crate::routes::chat_lifecycle::chat_detail_json(state, user_id, &chat);
        if let Some(obj) = val.as_object_mut() {
            obj.insert(flag_key.to_string(), json!(true));
        }
        val
    } else {
        json!({ "chat_id": chat_id.0, flag_key: true })
    }
}

pub async fn chats_welcome(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let chat_id = ensure_user_welcome_bot(&state, auth.user_id, None);
    (
        StatusCode::CREATED,
        Json(chat_detail_with_flag(
            &state,
            auth.user_id,
            chat_id,
            "welcome_bot",
        )),
    )
        .into_response()
}

fn has_chat_admin_right(
    chat: &crate::db::schema::ChatRecord,
    member: Option<&crate::db::schema::ChatMemberRecord>,
    user_id: gpui_telegram_core::types::UserId,
    is_admin: bool,
    required_bit: u32,
) -> bool {
    if chat.creator_id == user_id {
        return true;
    }
    if !is_admin {
        return false;
    }
    let rights = member.map(|m| m.admin_rights).unwrap_or(0);
    (rights & required_bit) != 0
}

pub async fn invites_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !has_chat_admin_right(
        &chat,
        member.as_ref(),
        auth.user_id,
        is_admin,
        crate::messaging::permissions::ADMIN_RIGHTS_INVITE_USERS,
    ) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin invite_users permission required to list invite links",
        );
    }
    match state
        .db
        .list_chat_invites_with_base_url(ChatId(chat_id), state.config.normalized_public_base_url())
    {
        Ok(invites) => (StatusCode::OK, Json(json!({ "invites": invites }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn invites_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !has_chat_admin_right(
        &chat,
        member.as_ref(),
        auth.user_id,
        is_admin,
        crate::messaging::permissions::ADMIN_RIGHTS_INVITE_USERS,
    ) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin invite_users permission required to create invite links",
        );
    }
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let title = payload.get("title").and_then(|v| v.as_str());
    let usage_limit = payload
        .get("usage_limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let expire_date_ms = payload.get("expire_date_ms").and_then(|v| v.as_i64());
    let request_needed = payload
        .get("request_needed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    match state.db.create_chat_invite_with_base_url(
        ChatId(chat_id),
        auth.user_id,
        title,
        usage_limit,
        expire_date_ms,
        request_needed,
        state.config.normalized_public_base_url(),
    ) {
        Ok(inv) => {
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "invite_created",
                None,
                None,
                None,
                Some(&json!({ "invite_id": inv.invite_id, "request_needed": inv.request_needed })),
            );
            (StatusCode::CREATED, Json(inv)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn invites_revoke(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, invite_id)): Path<(i64, String)>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !has_chat_admin_right(
        &chat,
        member.as_ref(),
        auth.user_id,
        is_admin,
        crate::messaging::permissions::ADMIN_RIGHTS_INVITE_USERS,
    ) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin invite_users permission required to revoke invite links",
        );
    }
    match state.db.revoke_chat_invite(ChatId(chat_id), &invite_id) {
        Ok(true) => {
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "invite_revoked",
                None,
                None,
                None,
                Some(&json!({ "invite_id": invite_id })),
            );
            (
                StatusCode::OK,
                Json(json!({ "revoked": true, "invite_id": invite_id })),
            )
                .into_response()
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Invite link not found"),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn invites_join(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let code = match payload
        .get("code")
        .or_else(|| payload.get("link"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(c) => c,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_invite",
                "code or link is required",
            );
        }
    };
    match state
        .db
        .join_chat_by_invite_code_outcome(auth.user_id, code)
    {
        Ok(crate::db::chat_extras::InviteJoinOutcome::Joined(chat_id)) => {
            state.gateway_hub.subscribe_chat(chat_id.0, auth.user_id);
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                chat_id,
                auth.user_id,
                "member_joined",
                Some(auth.user_id),
                None,
                None,
                Some(&json!({ "via": "invite_link" })),
            );
            (
                StatusCode::OK,
                Json(chat_detail_with_flag(
                    &state,
                    auth.user_id,
                    chat_id,
                    "joined",
                )),
            )
                .into_response()
        }
        Ok(crate::db::chat_extras::InviteJoinOutcome::PendingApproval {
            chat_id,
            invite_id,
            request_id,
        }) => {
            let ev =
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
                    chat_id,
                    user_id: auth.user_id,
                    status: "pending".into(),
                });
            if let Ok(admins) = state.db.list_chat_admin_user_ids(chat_id) {
                for adm in admins {
                    state.gateway_hub.broadcast_to_user(adm, ev.clone());
                }
            }
            let bio_opt = state
                .db
                .get_user(auth.user_id)
                .ok()
                .flatten()
                .and_then(|u| u.bio);
            let link_formatted = crate::db::ServerDatabase::format_invite_link(
                state.config.normalized_public_base_url(),
                crate::db::ServerDatabase::extract_invite_code(code),
            );
            crate::routes::telegram_bot_api::record_chat_join_request_for_bots(
                &state,
                chat_id,
                auth.user_id,
                Some(&link_formatted),
                bio_opt.as_deref(),
            );
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "chat_id": chat_id.0,
                    "invite_id": invite_id,
                    "request_id": request_id,
                    "status": "pending",
                    "pending": true,
                    "joined": false,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

fn folder_to_wire_json(folder: &gpui_telegram_proto::contracts::FolderDto) -> serde_json::Value {
    let mut val = serde_json::to_value(folder).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("folder_id".into(), json!(folder.id));
        obj.insert("include_chat_ids".into(), json!(folder.include_chats));
        obj.insert("exclude_chat_ids".into(), json!(folder.exclude_chats));
        obj.insert("pinned_chat_ids".into(), json!(folder.pinned_chats));
    }
    val
}

pub async fn folders_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_folders(auth.user_id) {
        Ok(folders) => {
            let wire: Vec<serde_json::Value> = folders.iter().map(folder_to_wire_json).collect();
            (StatusCode::OK, Json(json!({ "folders": wire }))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folders_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpsertFolderRequest>,
) -> Response {
    if req.title.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_title",
            "Folder title cannot be empty",
        );
    }
    match state.db.upsert_folder(
        auth.user_id,
        if req.id > 0 { Some(req.id) } else { None },
        &req,
    ) {
        Ok(folder) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::FolderChanged {
                    folder: folder.clone(),
                }),
            );
            (StatusCode::CREATED, Json(folder_to_wire_json(&folder))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folders_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(folder_id): Path<i64>,
    Json(req): Json<UpsertFolderRequest>,
) -> Response {
    if req.title.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_title",
            "Folder title cannot be empty",
        );
    }
    match state.db.get_folder_by_id(auth.user_id, folder_id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Folder not found"),
        Err(e) => return map_telegram_err(e),
    }
    match state.db.upsert_folder(auth.user_id, Some(folder_id), &req) {
        Ok(folder) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::FolderChanged {
                    folder: folder.clone(),
                }),
            );
            (StatusCode::OK, Json(folder_to_wire_json(&folder))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folders_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(folder_id): Path<i64>,
) -> Response {
    match state.db.delete_folder(auth.user_id, folder_id) {
        Ok(true) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::FolderChanged {
                    folder: gpui_telegram_proto::contracts::FolderDto {
                        id: folder_id,
                        ..Default::default()
                    },
                }),
            );
            (
                StatusCode::OK,
                Json(json!({ "deleted": true, "folder_id": folder_id })),
            )
                .into_response()
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Folder not found"),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folder_links_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(folder_id): Path<i64>,
) -> Response {
    match state.db.get_folder_by_id(auth.user_id, folder_id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Folder not found"),
        Err(e) => return map_telegram_err(e),
    }
    let base = state.config.normalized_public_base_url();
    match state.db.list_folder_links(auth.user_id, folder_id, base) {
        Ok(links) => (StatusCode::OK, Json(json!({ "links": links }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folder_links_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(folder_id): Path<i64>,
    body: Bytes,
) -> Response {
    let folder = match state.db.get_folder_by_id(auth.user_id, folder_id) {
        Ok(Some(f)) => f,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Folder not found"),
        Err(e) => return map_telegram_err(e),
    };
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&folder.title);
    let raw_chat_ids: Vec<i64> = payload
        .get("chat_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
        .unwrap_or_else(|| folder.include_chats.clone());
    let mut validated_chat_ids: Vec<i64> = Vec::with_capacity(raw_chat_ids.len());
    for cid in raw_chat_ids {
        if cid <= 0 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_folder_link_chat",
                "Folder share links require valid positive chat IDs",
            );
        }
        if validated_chat_ids.contains(&cid) {
            continue;
        }
        let (chat, member, is_admin) = match check_active_membership(
            &state,
            ChatId(cid),
            auth.user_id,
        ) {
            Ok(c) => c,
            Err(_) => {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "You must be an active member of every chat included in a folder share link",
                );
            }
        };
        if !matches!(chat.chat_type, 1 | 2 | 3) {
            return err_resp(
                StatusCode::FORBIDDEN,
                "invalid_folder_link_chat",
                "Direct chats, bot chats, and saved messages cannot be shared via folder links",
            );
        }
        let has_public_username = chat
            .username
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty() && !u.to_ascii_lowercase().starts_with("dm_"));
        let can_invite = has_chat_admin_right(
            &chat,
            member.as_ref(),
            auth.user_id,
            is_admin,
            crate::messaging::permissions::ADMIN_RIGHTS_INVITE_USERS,
        );
        if !has_public_username && !can_invite {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Private chats in a folder share link require public username or admin invite_users permission",
            );
        }
        validated_chat_ids.push(cid);
    }
    let base = state.config.normalized_public_base_url();
    match state
        .db
        .create_folder_link(auth.user_id, folder_id, title, &validated_chat_ids, base)
    {
        Ok(link) => (StatusCode::CREATED, Json(link)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folder_links_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((folder_id, slug)): Path<(i64, String)>,
) -> Response {
    match state.db.delete_folder_link(auth.user_id, folder_id, &slug) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "folder_id": folder_id, "slug": slug })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Folder share link not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folder_link_preview(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let base = state.config.normalized_public_base_url();
    match state.db.get_folder_link_by_slug(&slug, base) {
        Ok(Some((_owner, link))) => (StatusCode::OK, Json(link)).into_response(),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Folder share link not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn folder_link_join(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let base = state.config.normalized_public_base_url();
    let (owner_user_id, link) = match state.db.get_folder_link_by_slug(&slug, base) {
        Ok(Some(v)) => v,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                "Folder share link not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    let joined_chat_ids =
        match state
            .db
            .join_folder_link_chats(auth.user_id, owner_user_id, &link.chat_ids)
        {
            Ok(ids) => ids,
            Err(e) => return map_telegram_err(e),
        };
    for &cid in &joined_chat_ids {
        state.gateway_hub.subscribe_chat(cid, auth.user_id);
    }
    let req = UpsertFolderRequest {
        id: 0,
        title: link.title.clone(),
        emoticon: Some("📁".to_string()),
        include_chats: joined_chat_ids.clone(),
        ..Default::default()
    };
    match state.db.upsert_folder(auth.user_id, None, &req) {
        Ok(folder) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::FolderChanged {
                    folder: folder.clone(),
                }),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "folder": folder,
                    "joined_chat_ids": joined_chat_ids,
                    "link": link,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_archive(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let payload = if body.is_empty() {
        json!({ "archived": true })
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let archived = payload
        .get("archived")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    match state.db.set_chat_setting(auth.user_id, ChatId(chat_id), Some(archived), None, None, None) {
        Ok((a, p, m, mu)) => (StatusCode::OK, Json(json!({ "chat_id": chat_id, "is_archived": a, "is_pinned": p, "is_muted": m, "mute_until_ms": mu }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_pin_dialog(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let payload = if body.is_empty() {
        json!({ "pinned": true })
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let pinned = payload
        .get("pinned")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    match state.db.set_chat_setting(auth.user_id, ChatId(chat_id), None, Some(pinned), None, None) {
        Ok((a, p, m, mu)) => (StatusCode::OK, Json(json!({ "chat_id": chat_id, "is_archived": a, "is_pinned": p, "is_muted": m, "mute_until_ms": mu }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_mute(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let payload = if body.is_empty() {
        json!({ "muted": true })
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let muted = payload
        .get("muted")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let mute_until = payload.get("mute_until_ms").map(|v| v.as_i64());
    match state.db.set_chat_setting(auth.user_id, ChatId(chat_id), None, None, Some(muted), mute_until) {
        Ok((a, p, m, mu)) => (StatusCode::OK, Json(json!({ "chat_id": chat_id, "is_archived": a, "is_pinned": p, "is_muted": m, "mute_until_ms": mu }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn pins_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    match state
        .db
        .list_pinned_message_dtos_for_user(ChatId(chat_id), Some(auth.user_id))
    {
        Ok(pins) => {
            let ids: Vec<i64> = pins.iter().map(|p| p.message_id).collect();
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "pinned_message_ids": ids, "pins": pins })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn pins_pin(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let can_pin = matches!(chat.chat_type, 0 | 4 | 5)
        || has_chat_admin_right(
            &chat,
            member.as_ref(),
            auth.user_id,
            is_admin,
            crate::messaging::permissions::ADMIN_RIGHTS_PIN_MESSAGES,
        );
    if !can_pin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin pin_messages permission required to pin messages",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let msg_id = match payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0)
    {
        Some(id) => id,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_message_id",
                "Positive message_id is required",
            );
        }
    };
    match state.db.get_message(ChatId(chat_id), MsgId(msg_id)) {
        Ok(Some(m)) if m.deleted_at_ms.is_none() => {}
        Ok(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "message_not_found",
                "Message not found or deleted",
            );
        }
        Err(e) => return map_telegram_err(e),
    }
    match state
        .db
        .pin_message(ChatId(chat_id), MsgId(msg_id), auth.user_id)
    {
        Ok(ids) => {
            broadcast_chat_event(
                &state,
                ChatId(chat_id),
                UpdateEvent::PinnedMessagesChanged {
                    chat_id: ChatId(chat_id),
                    pinned_ids: ids.iter().copied().map(MsgId).collect(),
                },
            );
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "message_pinned",
                None,
                Some(MsgId(msg_id)),
                None,
                Some(&json!({ "message_id": msg_id })),
            );
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "pinned_message_ids": ids })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn pins_unpin(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let can_pin = matches!(chat.chat_type, 0 | 4 | 5)
        || has_chat_admin_right(
            &chat,
            member.as_ref(),
            auth.user_id,
            is_admin,
            crate::messaging::permissions::ADMIN_RIGHTS_PIN_MESSAGES,
        );
    if !can_pin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin pin_messages permission required to unpin messages",
        );
    }
    let msg_id = q
        .get("message_id")
        .and_then(|s| s.parse::<i64>().ok())
        .map(MsgId);
    match state.db.unpin_message(ChatId(chat_id), msg_id) {
        Ok(ids) => {
            broadcast_chat_event(
                &state,
                ChatId(chat_id),
                UpdateEvent::PinnedMessagesChanged {
                    chat_id: ChatId(chat_id),
                    pinned_ids: ids.iter().copied().map(MsgId).collect(),
                },
            );
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "message_unpinned",
                None,
                msg_id,
                None,
                Some(&json!({ "message_id": msg_id.map(|m| m.0) })),
            );
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "pinned_message_ids": ids })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn pins_unpin_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, message_id)): Path<(i64, i64)>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let can_pin = matches!(chat.chat_type, 0 | 4 | 5)
        || has_chat_admin_right(
            &chat,
            member.as_ref(),
            auth.user_id,
            is_admin,
            crate::messaging::permissions::ADMIN_RIGHTS_PIN_MESSAGES,
        );
    if !can_pin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin pin_messages permission required to unpin messages",
        );
    }
    match state
        .db
        .unpin_message(ChatId(chat_id), Some(MsgId(message_id)))
    {
        Ok(ids) => {
            broadcast_chat_event(
                &state,
                ChatId(chat_id),
                UpdateEvent::PinnedMessagesChanged {
                    chat_id: ChatId(chat_id),
                    pinned_ids: ids.iter().copied().map(MsgId).collect(),
                },
            );
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "message_unpinned",
                None,
                Some(MsgId(message_id)),
                None,
                Some(&json!({ "message_id": message_id })),
            );
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "pinned_message_ids": ids })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn draft_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let topic_id = q
        .get("topic_id")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    match state.db.get_draft(auth.user_id, ChatId(chat_id), topic_id) {
        Ok(draft) => (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "draft": draft })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn draft_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    if state
        .db
        .get_secret_chat(ChatId(chat_id))
        .ok()
        .flatten()
        .is_some()
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "e2ee_plaintext_forbidden",
            "Plaintext cloud drafts are forbidden in Secret Chats",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
    if text.encode_utf16().count() > 4096 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "draft_too_long",
            "Draft text cannot exceed 4096 UTF-16 code units",
        );
    }
    let topic_id = payload
        .get("topic_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let reply_to = payload
        .get("reply_to_msg_id")
        .or_else(|| payload.get("reply_to"))
        .and_then(|v| v.as_i64());
    let no_webpage = payload
        .get("no_webpage")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let entities = payload
        .get("entities")
        .cloned()
        .unwrap_or_else(|| json!([]));
    match state.db.upsert_draft(
        auth.user_id,
        ChatId(chat_id),
        topic_id,
        text,
        &entities,
        reply_to,
        no_webpage,
    ) {
        Ok(draft) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::DraftUpdated {
                    chat_id: ChatId(chat_id),
                    topic_id: if topic_id > 0 { Some(topic_id) } else { None },
                    draft: draft.clone(),
                }),
            );
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "draft": draft })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn draft_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let topic_id = q
        .get("topic_id")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    match state.db.upsert_draft(
        auth.user_id,
        ChatId(chat_id),
        topic_id,
        "",
        &json!([]),
        None,
        false,
    ) {
        Ok(draft) => {
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::DraftUpdated {
                    chat_id: ChatId(chat_id),
                    topic_id: if topic_id > 0 { Some(topic_id) } else { None },
                    draft,
                }),
            );
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "cleared": true })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_clear_history(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if matches!(chat.chat_type, 1 | 2 | 3)
        && !has_chat_admin_right(
            &chat,
            member.as_ref(),
            auth.user_id,
            is_admin,
            crate::messaging::permissions::ADMIN_RIGHTS_DELETE_MESSAGES,
        )
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin delete_messages permission required to clear group or channel history",
        );
    }
    match state
        .db
        .clear_chat_history_with_ids(ChatId(chat_id), auth.user_id)
    {
        Ok(deleted_ids) => {
            let deleted_count = deleted_ids.len();
            if deleted_count > 0 {
                let _ = state.search_indexer.delete_chat(chat_id.to_string()).await;
                let _ = state.search_indexer.commit().await;
                let tombstone =
                    DeleteTombstone::new(PeerId::Chat(ChatId(chat_id)), deleted_ids, true);
                broadcast_chat_event(
                    &state,
                    ChatId(chat_id),
                    UpdateEvent::DeleteMessages(tombstone),
                );
            }
            if matches!(chat.chat_type, 1 | 2 | 3) {
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "chat_history_cleared",
                    None,
                    None,
                    None,
                    Some(&json!({ "deleted_count": deleted_count })),
                );
            }
            broadcast_chat_event(
                &state,
                ChatId(chat_id),
                UpdateEvent::PinnedMessagesChanged {
                    chat_id: ChatId(chat_id),
                    pinned_ids: Vec::new(),
                },
            );
            (
                StatusCode::OK,
                Json(
                    json!({ "chat_id": chat_id, "cleared": true, "deleted_count": deleted_count, }),
                ),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_leave_or_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    match state.db.leave_or_delete_chat(ChatId(chat_id), auth.user_id) {
        Ok(true) => {
            state.gateway_hub.unsubscribe_chat(chat_id, auth.user_id);
            if state.db.get_chat(ChatId(chat_id)).ok().flatten().is_none() {
                for uid in state.gateway_hub.get_chat_subscribers(chat_id) {
                    state.gateway_hub.unsubscribe_chat(chat_id, uid);
                }
                let _ = state.search_indexer.delete_chat(chat_id.to_string()).await;
                let _ = state.search_indexer.commit().await;
            } else {
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "member_left",
                    Some(auth.user_id),
                    None,
                    None,
                    None,
                );
            }
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "deleted": true })),
            )
                .into_response()
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Chat not found"),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_set_ttl(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (_chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !matches!(_chat.chat_type, 0 | 4 | 5) && !is_admin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to set auto-delete timer",
        );
    }
    let payload = if body.is_empty() {
        json!({ "ttl_seconds": 0 })
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let ttl_seconds = payload
        .get("ttl_seconds")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(31_536_000) as u32;
    let prev_ttl = state.db.get_chat_ttl(ChatId(chat_id)).unwrap_or(0);
    match state.db.set_chat_ttl(ChatId(chat_id), ttl_seconds) {
        Ok(saved_ttl) => {
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "ttl_changed",
                None,
                None,
                Some(&json!({ "ttl_seconds": prev_ttl })),
                Some(&json!({ "ttl_seconds": saved_ttl })),
            );
            if saved_ttl > 0 {
                enforce_ttl_expiry(&state).await;
            }
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "ttl_seconds": saved_ttl })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chat_send_as_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let mut peers = Vec::new();
    if let Ok(Some(u)) = state.db.get_user(auth.user_id) {
        let full = match &u.last_name {
            Some(ln) if !ln.trim().is_empty() => format!("{} {}", u.first_name.trim(), ln.trim()),
            _ => u.first_name.trim().to_string(),
        };
        peers.push(json!({
            "peer_id": auth.user_id.0,
            "title": if full.is_empty() { format!("User {}", auth.user_id.0) } else { full },
            "username": u.username,
            "kind": "user",
            "is_default": true,
        }));
    }
    if let Ok(chats) = state.db.list_user_chats(auth.user_id) {
        for c in chats {
            if matches!(c.chat_type, 2 | 3) && c.creator_id == auth.user_id {
                peers.push(json!({
                    "peer_id": c.chat_id.0 as u64,
                    "title": c.title,
                    "username": c.username,
                    "kind": if c.chat_type == 3 { "channel" } else { "supergroup" },
                    "is_default": false,
                }));
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({ "chat_id": chat_id, "peers": peers })),
    )
        .into_response()
}
