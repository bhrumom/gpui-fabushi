use crate::db::miniapp_store::BotRegistryRecord;
use crate::db::poll_store::PollExtendedOptions;
use crate::db::social_store::MediaMetadataDto;
use crate::media::cas_store::CasStore;
use crate::media::metadata::extract_media_metadata;
use crate::messaging::pipeline::MessagePipeline;
use crate::routes::broadcast_chat_pts;
use crate::routes::telegram_bot_api::{
    BotTargetChat, ParsedBotApiParams, UploadedBotFile, bot_err, bot_ok,
    build_tg_message_json_from_content, extract_bot_auth_header, param_bool, param_f64, param_i64,
    param_str, parse_entities_for_key, parse_reply_markup, parse_scalar_or_json,
    record_poll_update_for_bots, resolve_bot_target_chat, resolve_sendable_bot_target,
    tg_bot_user_json, tg_group_chat_json, tg_poll_json, tg_private_chat_json,
};
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use gpui_telegram_core::types::{ChatFlags, ChatId, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::cards::{TodoCard, TodoItem};
use gpui_telegram_proto::contracts::DraftDto;
use gpui_telegram_proto::message::{
    AnimationItem, ContactItem, DiceItem, ForwardInfo, LiveLocationItem, LocationItem,
    MessageContent, MessageItem, ReplyHeader, StickerItem, VenueItem, VideoNoteItem, VoiceItem,
};
use gpui_telegram_proto::sync::{PtsUpdate, ReactionEvent, TypingAction, TypingEvent, UpdateEvent};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

static MEDIA_GROUP_SEQ: AtomicI64 = AtomicI64::new(1);

fn next_media_group_id() -> i64 {
    let now = chrono::Utc::now().timestamp_millis();
    let seq = MEDIA_GROUP_SEQ.fetch_add(1, Ordering::Relaxed) & 0xFFFF;
    (now << 16) ^ seq
}

pub(crate) fn parse_multipart_form_data(
    body: &[u8],
    content_type: &str,
) -> (
    Map<String, Value>,
    HashMap<String, String>,
    HashMap<String, UploadedBotFile>,
) {
    let mut params = Map::new();
    let mut raw_strings = HashMap::new();
    let mut files = HashMap::new();

    let Some(b_pos) = content_type.to_ascii_lowercase().find("boundary=") else {
        return (params, raw_strings, files);
    };
    let boundary = content_type[b_pos + 9..]
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if boundary.is_empty() {
        return (params, raw_strings, files);
    }

    let delim = format!("--{boundary}").into_bytes();
    let mut cursor = 0usize;
    while cursor + delim.len() <= body.len() {
        let Some(rel_start) = body[cursor..]
            .windows(delim.len())
            .position(|w| w == delim.as_slice())
        else {
            break;
        };
        let mut part_start = cursor + rel_start + delim.len();
        if part_start + 2 <= body.len() && &body[part_start..part_start + 2] == b"--" {
            break;
        }
        if part_start + 2 <= body.len() && &body[part_start..part_start + 2] == b"\r\n" {
            part_start += 2;
        } else if part_start < body.len() && body[part_start] == b'\n' {
            part_start += 1;
        }

        let rest = &body[part_start..];
        let next_delim_rel = rest
            .windows(delim.len())
            .position(|w| w == delim.as_slice())
            .unwrap_or(rest.len());
        let part = &rest[..next_delim_rel];
        cursor = part_start + next_delim_rel;

        let (sep_pos, sep_len) = if let Some(p) = part.windows(4).position(|w| w == b"\r\n\r\n") {
            (p, 4)
        } else if let Some(p) = part.windows(2).position(|w| w == b"\n\n") {
            (p, 2)
        } else {
            continue;
        };

        let headers_str = String::from_utf8_lossy(&part[..sep_pos]);
        let mut payload = &part[sep_pos + sep_len..];
        if let Some(stripped) = payload.strip_suffix(b"\r\n") {
            payload = stripped;
        } else if let Some(stripped) = payload.strip_suffix(b"\n") {
            payload = stripped;
        }

        let mut field_name: Option<String> = None;
        let mut file_name: Option<String> = None;
        let mut part_mime: Option<String> = None;

        for line in headers_str.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                for seg in line.split(';') {
                    let s = seg.trim();
                    if let Some(val) = s.strip_prefix("name=") {
                        field_name = Some(val.trim().trim_matches('"').to_string());
                    } else if let Some(val) = s.strip_prefix("filename=") {
                        file_name = Some(val.trim().trim_matches('"').to_string());
                    }
                }
            } else if lower.starts_with("content-type:") {
                if let Some((_, v)) = line.split_once(':') {
                    part_mime = Some(v.trim().to_string());
                }
            }
        }

        let Some(name) = field_name.filter(|s| !s.is_empty()) else {
            continue;
        };
        if file_name.is_some() || part_mime.is_some() {
            files.insert(
                name,
                UploadedBotFile {
                    filename: file_name.unwrap_or_else(|| "upload.bin".to_string()),
                    mime_type: part_mime.unwrap_or_else(|| "application/octet-stream".to_string()),
                    bytes: payload.to_vec(),
                },
            );
        } else if let Ok(text_val) = std::str::from_utf8(payload) {
            params.insert(name.clone(), parse_scalar_or_json(text_val));
            raw_strings.insert(name, text_val.to_string());
        } else {
            files.insert(
                name,
                UploadedBotFile {
                    filename: "upload.bin".to_string(),
                    mime_type: "application/octet-stream".to_string(),
                    bytes: payload.to_vec(),
                },
            );
        }
    }

    (params, raw_strings, files)
}

pub(crate) fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.contains("..") {
        "file.bin".to_string()
    } else {
        cleaned
    }
}

fn ingest_bot_bytes(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat_id: ChatId,
    bytes: &[u8],
    filename: &str,
    mime_type: &str,
    is_voice: bool,
    is_video_note: bool,
) -> Result<MediaMetadataDto, Response> {
    if bytes.is_empty() {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: uploaded file is empty",
        ));
    }
    if bytes.len() > state.config.max_upload_bytes {
        return Err(bot_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            413,
            "Request Entity Too Large: file exceeds max upload limit",
        ));
    }
    let sha256 = state
        .cas
        .store_blob_sync(bytes)
        .map_err(|e| bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()))?;
    let meta = extract_media_metadata(bytes, mime_type, is_voice, is_video_note);
    let dto = MediaMetadataDto {
        media_id: sha256.clone(),
        filename: sanitize_filename(filename),
        mime_type: mime_type.to_string(),
        size_bytes: bytes.len() as u64,
        sha256,
        width: meta.width,
        height: meta.height,
        duration_seconds: meta.duration_seconds,
        waveform: meta.waveform,
        thumbnail_data_url: meta.thumbnail_data_url,
        is_voice,
        is_video_note,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    let _ = state
        .db
        .save_media_file(&dto, UserId(bot.bot_user_id as u64), Some(chat_id));
    Ok(dto)
}

#[allow(clippy::too_many_arguments)]
async fn resolve_media_source(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat_id: ChatId,
    parsed: &ParsedBotApiParams,
    raw_ref: Option<&str>,
    field_name: &str,
    default_filename: &str,
    default_mime: &str,
    is_voice: bool,
    is_video_note: bool,
) -> Result<MediaMetadataDto, Response> {
    if let Some(attach_name) = raw_ref.and_then(|s| s.strip_prefix("attach://")) {
        if let Some(up) = parsed.files.get(attach_name) {
            let mime = if up.mime_type.is_empty() || up.mime_type == "application/octet-stream" {
                default_mime
            } else {
                up.mime_type.as_str()
            };
            return ingest_bot_bytes(
                state,
                bot,
                chat_id,
                &up.bytes,
                &up.filename,
                mime,
                is_voice,
                is_video_note,
            );
        }
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            &format!("Bad Request: attachment '{attach_name}' not found"),
        ));
    }

    if let Some(up) = parsed.files.get(field_name) {
        let mime = if up.mime_type.is_empty() || up.mime_type == "application/octet-stream" {
            default_mime
        } else {
            up.mime_type.as_str()
        };
        return ingest_bot_bytes(
            state,
            bot,
            chat_id,
            &up.bytes,
            &up.filename,
            mime,
            is_voice,
            is_video_note,
        );
    }

    let Some(val_str) = raw_ref.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            &format!("Bad Request: {field_name} is required"),
        ));
    };

    if let Ok(Some((dto, _, _))) = state.db.get_media_file(val_str) {
        let bot_uid = UserId(bot.bot_user_id as u64);
        if !state
            .db
            .user_can_access_media(bot_uid, val_str)
            .unwrap_or(false)
        {
            return Err(bot_err(
                StatusCode::FORBIDDEN,
                403,
                "Forbidden: bot does not have access to the referenced file_id",
            ));
        }
        return Ok(dto);
    }

    if val_str.starts_with("http://") || val_str.starts_with("https://") {
        let validated = crate::security::ssrf::validate_outbound_url(
            val_str,
            state.config.ssrf_allow_private_nets,
        )
        .await
        .map_err(|reason| {
            bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: failed to get HTTP URL content: {reason}"),
            )
        })?;
        let client = crate::security::ssrf::build_ssrf_safe_http_client(
            &validated,
            Duration::from_secs(4),
            Duration::from_secs(12),
        )
        .map_err(|e| bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")))?;
        let resp = client
            .get(validated.url.clone())
            .send()
            .await
            .map_err(|e| {
                bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    &format!("Bad Request: failed to fetch URL: {e}"),
                )
            })?;
        if !resp.status().is_success() {
            return Err(bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!(
                    "Bad Request: remote URL returned HTTP {}",
                    resp.status().as_u16()
                ),
            ));
        }
        let resp_mime = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_mime)
            .to_string();
        let max_bytes = state.config.max_upload_bytes;
        if let Some(cl) = resp.content_length() {
            if cl as usize > max_bytes {
                return Err(bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    &format!(
                        "Bad Request: remote file size ({cl} bytes) exceeds limit ({max_bytes} bytes)"
                    ),
                ));
            }
        }
        let mut bytes = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: failed reading remote URL: {e}"),
            )
        })? {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    &format!(
                        "Bad Request: remote file exceeds maximum allowed size ({max_bytes} bytes)"
                    ),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let url_filename = validated
            .url
            .path_segments()
            .and_then(|mut segs| segs.next_back())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_filename);
        return ingest_bot_bytes(
            state,
            bot,
            chat_id,
            &bytes,
            url_filename,
            &resp_mime,
            is_voice,
            is_video_note,
        );
    }

    if let Some(cas_path) = state.cas.resolve_cas_path(val_str) {
        if let Ok(meta) = std::fs::metadata(&cas_path) {
            return Ok(MediaMetadataDto {
                media_id: val_str.to_string(),
                filename: default_filename.to_string(),
                mime_type: default_mime.to_string(),
                size_bytes: meta.len(),
                sha256: val_str.to_string(),
                width: None,
                height: None,
                duration_seconds: None,
                waveform: None,
                thumbnail_data_url: None,
                is_voice,
                is_video_note,
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            });
        }
    }

    // Fallback: allow valid pre-registered external file_id references (non-empty) when caller passes synthetic/existing id
    Ok(MediaMetadataDto {
        media_id: val_str.to_string(),
        filename: default_filename.to_string(),
        mime_type: default_mime.to_string(),
        size_bytes: 0,
        sha256: val_str.to_string(),
        width: None,
        height: None,
        duration_seconds: None,
        waveform: None,
        thumbnail_data_url: None,
        is_voice,
        is_video_note,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    })
}

pub(crate) fn handle_get_file(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let file_id = param_str(params, "file_id").unwrap_or("").trim();
    if file_id.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: file_id is empty",
        );
    }

    let bot_uid = UserId(bot.bot_user_id as u64);
    if let Ok(Some((dto, _, _))) = state.db.get_media_file(file_id) {
        let can_access = state
            .db
            .user_can_access_media(bot_uid, &dto.media_id)
            .unwrap_or(false);
        if !can_access {
            return bot_err(StatusCode::FORBIDDEN, 403, "Forbidden: file access denied");
        }
        let safe_name = sanitize_filename(&dto.filename);
        let unique_id: String = dto.sha256.chars().take(16).collect();
        return bot_ok(json!({
            "file_id": dto.media_id,
            "file_unique_id": unique_id,
            "file_size": dto.size_bytes,
            "file_path": format!("files/{}/{}", dto.sha256, safe_name),
        }));
    }

    if CasStore::validate_sha256_hex(file_id).is_ok() {
        if let Some(path) = state.cas.resolve_cas_path(file_id) {
            if let Ok(meta) = std::fs::metadata(&path) {
                let unique_id: String = file_id.chars().take(16).collect();
                return bot_ok(json!({
                    "file_id": file_id,
                    "file_unique_id": unique_id,
                    "file_size": meta.len(),
                    "file_path": format!("files/{file_id}/file.bin"),
                }));
            }
        }
    }

    bot_err(StatusCode::BAD_REQUEST, 400, "Bad Request: invalid file_id")
}

/// GET /file/bot/{token}/{*file_path}
pub async fn bot_file_download_split(
    State(state): State<Arc<AppState>>,
    Path((token, file_path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let effective_token = extract_bot_auth_header(&headers).unwrap_or(token.as_str());
    serve_bot_file_download(&state, effective_token, &file_path, &headers).await
}

/// GET /file/{bot_token_seg}/{*file_path}
pub async fn bot_file_download_compact(
    State(state): State<Arc<AppState>>,
    Path((bot_token_seg, file_path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let token = if let Some(hdr) = extract_bot_auth_header(&headers) {
        hdr
    } else if let Some(stripped) = bot_token_seg.strip_prefix("bot") {
        stripped
    } else {
        return bot_err(StatusCode::NOT_FOUND, 404, "Not Found");
    };
    serve_bot_file_download(&state, token, &file_path, &headers).await
}

async fn serve_bot_file_download(
    state: &AppState,
    raw_token: &str,
    file_path: &str,
    headers: &HeaderMap,
) -> Response {
    let token = raw_token.trim();
    if token.is_empty() {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    }
    let Some(bot) = state.db.get_bot_by_token(token).ok().flatten() else {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    };

    if file_path.contains("..") || file_path.contains('\\') || file_path.contains('\0') {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: invalid file_path",
        );
    }

    let segs: Vec<&str> = file_path
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let sha_candidate = segs
        .iter()
        .copied()
        .find(|s| CasStore::validate_sha256_hex(s).is_ok());
    let Some(sha256) = sha_candidate else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: invalid file_path",
        );
    };

    let bot_uid = UserId(bot.bot_user_id as u64);
    let mime_opt = if let Ok(Some((dto, _, _))) = state.db.get_media_file(sha256) {
        if !state
            .db
            .user_can_access_media(bot_uid, sha256)
            .unwrap_or(false)
        {
            return bot_err(StatusCode::FORBIDDEN, 403, "Forbidden: file access denied");
        }
        Some(dto.mime_type)
    } else {
        None
    };

    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    crate::media::streaming::stream_blob(&state.cas, sha256, range_hdr, mime_opt.as_deref()).await
}

#[allow(clippy::too_many_arguments)]
fn persist_and_broadcast_bot_message(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    target_cid: ChatId,
    response_chat_val: Value,
    content: MessageContent,
    params: &Map<String, Value>,
    grouped_id: Option<i64>,
    forward_info: Option<ForwardInfo>,
    reply_markup_override: Option<&Value>,
) -> Result<(MsgId, Value), Response> {
    let reply_to_id = param_i64(params, "reply_to_message_id").or_else(|| {
        params
            .get("reply_parameters")
            .and_then(|rp| rp.get("message_id"))
            .and_then(|v| v.as_i64())
    });
    let topic_id = param_i64(params, "message_thread_id")
        .filter(|&t| t > 0)
        .map(TopicId);
    crate::routes::telegram_bot_api::enforce_bot_group_send_acl(
        state, bot, target_cid, &content, topic_id,
    )?;
    let markup_val = reply_markup_override.or_else(|| params.get("reply_markup"));
    let (kb_rows, reply_markup) = parse_reply_markup(markup_val);

    let mut msg = MessageItem::new(
        MsgId(0),
        target_cid,
        UserId(bot.bot_user_id as u64),
        PeerId::Chat(target_cid),
        content.clone(),
    );
    msg.flags.is_out = false;
    msg.flags.is_silent = param_bool(params, "disable_notification").unwrap_or(false);
    msg.topic_id = topic_id;
    msg.grouped_id = grouped_id;
    msg.media_spoiler = param_bool(params, "has_spoiler").unwrap_or(false);
    msg.invert_caption = param_bool(params, "show_caption_above_media").unwrap_or(false);
    msg.forward_info = forward_info;
    if let Some(rid) = reply_to_id.filter(|&id| id > 0) {
        msg.reply_to = Some(ReplyHeader::new(MsgId(rid)));
    }
    if !kb_rows.is_empty() {
        msg.inline_keyboard = Some(kb_rows.clone());
    }
    msg.reply_markup = reply_markup.clone();

    let pts_update = state
        .message_pipeline
        .process_incoming_message(msg)
        .map_err(|e| bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()))?;

    let (saved_id, date_secs) = match &pts_update.event {
        UpdateEvent::NewMessage(saved) => (saved.id, saved.date.timestamp()),
        _ => (MsgId(0), chrono::Utc::now().timestamp()),
    };

    if saved_id.0 > 0 {
        if !kb_rows.is_empty() {
            if let Ok(kb_json) = serde_json::to_string(&kb_rows) {
                let _ = state
                    .db
                    .save_message_extras(target_cid, saved_id, Some(&kb_json), None);
            }
        }
        if let Some(ref rm) = reply_markup {
            if let Ok(rm_json) = serde_json::to_string(rm) {
                let _ =
                    state
                        .db
                        .save_message_reply_markup(target_cid, saved_id, Some(&rm_json), None);
            }
        }
    }

    state
        .bot_event_hub
        .clear_bot_drafts(bot.bot_user_id, target_cid);
    broadcast_chat_pts(state, target_cid, pts_update);

    let msg_json = build_tg_message_json_from_content(
        saved_id,
        tg_bot_user_json(bot),
        response_chat_val,
        date_secs,
        &content,
        reply_markup.as_ref(),
        if kb_rows.is_empty() {
            None
        } else {
            Some(&kb_rows)
        },
        topic_id.map(|t| t.0),
        grouped_id,
    );
    Ok((saved_id, msg_json))
}

pub(crate) async fn handle_send_photo(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "photo"),
        "photo",
        "photo.jpg",
        "image/jpeg",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let caption = param_str(params, "caption")
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let content = MessageContent::Photo {
        file_id: dto.media_id,
        caption,
        width: dto.width.unwrap_or(0),
        height: dto.height.unwrap_or(0),
    };
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_video(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "video"),
        "video",
        "video.mp4",
        "video/mp4",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let duration = param_i64(params, "duration")
        .map(|v| v.max(0) as u32)
        .or(dto.duration_seconds)
        .unwrap_or(0);
    let width = param_i64(params, "width")
        .map(|v| v.max(0) as u32)
        .or(dto.width)
        .unwrap_or(0);
    let height = param_i64(params, "height")
        .map(|v| v.max(0) as u32)
        .or(dto.height)
        .unwrap_or(0);
    let caption = param_str(params, "caption")
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let content = MessageContent::Video {
        file_id: dto.media_id,
        duration,
        width,
        height,
        caption,
    };
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_document(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "document"),
        "document",
        "document.bin",
        "application/octet-stream",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let caption = param_str(params, "caption")
        .filter(|s| !s.is_empty())
        .map(String::from);
    let content = MessageContent::Document {
        file_id: dto.media_id,
        file_name: dto.filename,
        mime_type: dto.mime_type,
        size_bytes: dto.size_bytes,
        caption,
    };
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, mut json_val)) => {
            if let Some(cap) = param_str(params, "caption").filter(|s| !s.is_empty()) {
                if let Some(obj) = json_val.as_object_mut() {
                    obj.insert("caption".into(), json!(cap));
                }
            }
            bot_ok(json_val)
        }
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_audio(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "audio"),
        "audio",
        "audio.mp3",
        "audio/mpeg",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let duration = param_i64(params, "duration")
        .map(|v| v.max(0) as u32)
        .or(dto.duration_seconds)
        .unwrap_or(0);
    let title = param_str(params, "title").map(String::from);
    let performer = param_str(params, "performer").map(String::from);
    let caption = param_str(params, "caption")
        .filter(|s| !s.is_empty())
        .map(String::from);
    let content = MessageContent::Audio {
        file_id: dto.media_id,
        duration,
        title,
        performer,
        caption,
    };
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, mut json_val)) => {
            if let Some(cap) = param_str(params, "caption").filter(|s| !s.is_empty()) {
                if let Some(obj) = json_val.as_object_mut() {
                    obj.insert("caption".into(), json!(cap));
                }
            }
            bot_ok(json_val)
        }
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_voice(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "voice"),
        "voice",
        "voice.ogg",
        "audio/ogg",
        true,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let duration = param_i64(params, "duration")
        .map(|v| v.max(0) as u32)
        .or(dto.duration_seconds)
        .unwrap_or(1);
    let transcript = param_str(params, "caption")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let content = MessageContent::Voice(VoiceItem {
        file_id: dto.media_id,
        duration_seconds: duration,
        waveform: dto.waveform.unwrap_or_default(),
        mime_type: dto.mime_type,
        size_bytes: dto.size_bytes,
        transcript,
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_video_note(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "video_note"),
        "video_note",
        "video_note.mp4",
        "video/mp4",
        false,
        true,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let duration = param_i64(params, "duration")
        .map(|v| v.max(0) as u32)
        .or(dto.duration_seconds)
        .unwrap_or(1);
    let diameter = param_i64(params, "length")
        .map(|v| v.clamp(64, 640) as u32)
        .unwrap_or(240);
    let content = MessageContent::VideoNote(VideoNoteItem {
        file_id: dto.media_id,
        duration_seconds: duration,
        diameter,
        thumbnail: None,
        size_bytes: dto.size_bytes,
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_sticker(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "sticker"),
        "sticker",
        "sticker.webp",
        "image/webp",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let emoji = param_str(params, "emoji").map(String::from);
    let content = MessageContent::Sticker(StickerItem {
        file_id: dto.media_id,
        emoji,
        set_name: None,
        width: dto.width.unwrap_or(512),
        height: dto.height.unwrap_or(512),
        is_animated: dto.mime_type.contains("tgsticker") || dto.filename.ends_with(".tgs"),
        is_video: dto.mime_type.starts_with("video/") || dto.filename.ends_with(".webm"),
        mime_type: Some(dto.mime_type),
        thumbnail: None,
        size_bytes: dto.size_bytes,
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_animation(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let dto = match resolve_media_source(
        state,
        bot,
        cid,
        parsed,
        param_str(params, "animation"),
        "animation",
        "animation.mp4",
        "video/mp4",
        false,
        false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let content = MessageContent::Animation(AnimationItem {
        file_id: dto.media_id,
        file_name: Some(dto.filename),
        mime_type: dto.mime_type,
        width: param_i64(params, "width")
            .map(|v| v.max(0) as u32)
            .or(dto.width)
            .unwrap_or(320),
        height: param_i64(params, "height")
            .map(|v| v.max(0) as u32)
            .or(dto.height)
            .unwrap_or(240),
        duration_seconds: param_i64(params, "duration")
            .map(|v| v.max(0) as u32)
            .or(dto.duration_seconds)
            .unwrap_or(0),
        size_bytes: dto.size_bytes,
        thumbnail: None,
        caption: param_str(params, "caption")
            .map(String::from)
            .filter(|s| !s.is_empty()),
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) async fn handle_send_media_group(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let media_arr = match params.get("media") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(arr)) => arr,
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: media must be a JSON array",
                );
            }
        },
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: media must be a JSON array",
            );
        }
    };
    if media_arr.len() < 2 || media_arr.len() > 10 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: sendMediaGroup requires between 2 and 10 media items",
        );
    }

    let grouped_id = next_media_group_id();
    let mut results = Vec::with_capacity(media_arr.len());
    for (idx, item) in media_arr.iter().enumerate() {
        let kind = item
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let media_ref = item.get("media").and_then(|v| v.as_str());
        let caption = item
            .get("caption")
            .and_then(|v| v.as_str())
            .map(String::from)
            .filter(|s| !s.is_empty());
        let (def_name, def_mime) = match kind.as_str() {
            "photo" => ("photo.jpg", "image/jpeg"),
            "video" => ("video.mp4", "video/mp4"),
            "audio" => ("audio.mp3", "audio/mpeg"),
            "document" => ("document.bin", "application/octet-stream"),
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    &format!("Bad Request: unsupported media[{idx}].type '{kind}'"),
                );
            }
        };
        let dto = match resolve_media_source(
            state,
            bot,
            cid,
            parsed,
            media_ref,
            &format!("media_{idx}"),
            def_name,
            def_mime,
            false,
            false,
        )
        .await
        {
            Ok(d) => d,
            Err(r) => return r,
        };
        let content = match kind.as_str() {
            "photo" => MessageContent::Photo {
                file_id: dto.media_id,
                caption,
                width: dto.width.unwrap_or(0),
                height: dto.height.unwrap_or(0),
            },
            "video" => MessageContent::Video {
                file_id: dto.media_id,
                duration: item
                    .get("duration")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .or(dto.duration_seconds)
                    .unwrap_or(0),
                width: item
                    .get("width")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .or(dto.width)
                    .unwrap_or(0),
                height: item
                    .get("height")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .or(dto.height)
                    .unwrap_or(0),
                caption,
            },
            "audio" => MessageContent::Audio {
                file_id: dto.media_id,
                duration: item
                    .get("duration")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .or(dto.duration_seconds)
                    .unwrap_or(0),
                title: item.get("title").and_then(|v| v.as_str()).map(String::from),
                performer: item
                    .get("performer")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                caption,
            },
            _ => MessageContent::Document {
                file_id: dto.media_id,
                file_name: dto.filename,
                mime_type: dto.mime_type,
                size_bytes: dto.size_bytes,
                caption,
            },
        };
        match persist_and_broadcast_bot_message(
            state,
            bot,
            cid,
            chat_val.clone(),
            content,
            params,
            Some(grouped_id),
            None,
            None,
        ) {
            Ok((_, val)) => results.push(val),
            Err(r) => return r,
        }
    }
    bot_ok(Value::Array(results))
}

pub(crate) fn handle_send_location(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let (Some(lat), Some(lon)) = (
        param_f64(params, "latitude"),
        param_f64(params, "longitude"),
    ) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: latitude and longitude are required",
        );
    };
    if !lat.is_finite()
        || !(-90.0..=90.0).contains(&lat)
        || !lon.is_finite()
        || !(-180.0..=180.0).contains(&lon)
    {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: invalid coordinates",
        );
    }
    let horizontal_accuracy = param_f64(params, "horizontal_accuracy");
    let content = if let Some(lp) = param_i64(params, "live_period") {
        if !(60..=86400).contains(&lp) {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: live_period must be 60..=86400",
            );
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        MessageContent::LiveLocation(LiveLocationItem {
            latitude: lat,
            longitude: lon,
            horizontal_accuracy,
            live_period_seconds: lp as u32,
            heading: param_i64(params, "heading").map(|v| v.clamp(1, 360) as u16),
            proximity_alert_radius: param_i64(params, "proximity_alert_radius")
                .map(|v| v.max(1) as u32),
            expires_at_ms: Some(now_ms + lp * 1000),
        })
    } else {
        MessageContent::Location(LocationItem {
            latitude: lat,
            longitude: lon,
            horizontal_accuracy,
        })
    };
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) fn handle_send_venue(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let (Some(lat), Some(lon)) = (
        param_f64(params, "latitude"),
        param_f64(params, "longitude"),
    ) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: latitude and longitude are required",
        );
    };
    let title = param_str(params, "title").unwrap_or("").trim();
    let address = param_str(params, "address").unwrap_or("").trim();
    if title.is_empty() || address.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: title and address are required",
        );
    }
    let content = MessageContent::Venue(VenueItem {
        latitude: lat,
        longitude: lon,
        title: title.to_string(),
        address: address.to_string(),
        foursquare_id: param_str(params, "foursquare_id").map(String::from),
        foursquare_type: param_str(params, "foursquare_type").map(String::from),
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) fn handle_send_contact(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let phone = param_str(params, "phone_number").unwrap_or("").trim();
    let first_name = param_str(params, "first_name").unwrap_or("").trim();
    if phone.is_empty() || first_name.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: phone_number and first_name are required",
        );
    }
    let content = MessageContent::Contact(ContactItem {
        phone_number: phone.to_string(),
        first_name: first_name.to_string(),
        last_name: param_str(params, "last_name").map(String::from),
        user_id: param_i64(params, "user_id"),
        vcard: param_str(params, "vcard").map(String::from),
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) fn handle_send_poll(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let question = param_str(params, "question").unwrap_or("").trim();
    if question.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: question is empty",
        );
    }
    let raw_opts = match params.get("options") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(arr)) => arr,
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: options must be a JSON array",
                );
            }
        },
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: options must be a JSON array",
            );
        }
    };
    let options: Vec<String> = raw_opts
        .iter()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("text").and_then(|t| t.as_str()))
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .collect();
    if options.len() < 2 || options.len() > 32 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: poll requires 2..=32 options",
        );
    }

    let is_anonymous = param_bool(params, "is_anonymous").unwrap_or(true);
    let is_quiz = param_str(params, "type")
        .map(|s| s.eq_ignore_ascii_case("quiz"))
        .unwrap_or(false)
        || param_bool(params, "is_quiz").unwrap_or(false);
    let multiple_choice = !is_quiz
        && param_bool(params, "allows_multiple_answers")
            .or_else(|| param_bool(params, "multiple_choice"))
            .unwrap_or(false);
    let correct_option_id = param_i64(params, "correct_option_id").map(|v| v as u8);
    let solution = param_str(params, "explanation").or_else(|| param_str(params, "solution"));
    let topic_id = param_i64(params, "message_thread_id").filter(|&t| t > 0);
    let ext = PollExtendedOptions {
        close_period: param_i64(params, "open_period")
            .or_else(|| param_i64(params, "close_period"))
            .filter(|&v| v > 0)
            .map(|v| v as u32),
        close_date: param_i64(params, "close_date"),
        close_date_ms: None,
        shuffle_options: param_bool(params, "shuffle_options").unwrap_or(false),
        revoting_disabled: param_bool(params, "revoting_disabled").unwrap_or(false),
        open_answers: param_bool(params, "open_answers").unwrap_or(false),
        hide_results_until_close: param_bool(params, "hide_results_until_close").unwrap_or(false),
        solution_entities: solution
            .map(|s| parse_entities_for_key(params, "explanation_entities", s))
            .unwrap_or_default(),
    };

    match state.db.create_poll_atomic_extended(
        cid,
        UserId(bot.bot_user_id as u64),
        question,
        &options,
        is_anonymous,
        multiple_choice,
        is_quiz,
        correct_option_id,
        solution,
        topic_id,
        &ext,
    ) {
        Ok((msg_id, pts, poll, item)) => {
            let (kb_rows, reply_markup) = parse_reply_markup(params.get("reply_markup"));
            if !kb_rows.is_empty() {
                if let Ok(kb_json) = serde_json::to_string(&kb_rows) {
                    let _ = state
                        .db
                        .save_message_extras(cid, msg_id, Some(&kb_json), None);
                }
            }
            if let Some(ref rm) = reply_markup {
                if let Ok(rm_json) = serde_json::to_string(rm) {
                    let _ = state
                        .db
                        .save_message_reply_markup(cid, msg_id, Some(&rm_json), None);
                }
            }
            broadcast_chat_pts(
                state,
                cid,
                PtsUpdate::new(
                    cid,
                    pts,
                    1,
                    UpdateEvent::NewMessage(item.clone()),
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            let msg_json = build_tg_message_json_from_content(
                msg_id,
                tg_bot_user_json(bot),
                chat_val,
                item.date.timestamp(),
                &MessageContent::Poll(poll),
                reply_markup.as_ref(),
                if kb_rows.is_empty() {
                    None
                } else {
                    Some(&kb_rows)
                },
                topic_id,
                None,
            );
            bot_ok(msg_json)
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

pub(crate) fn handle_stop_poll(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let (cid, _) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), false) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Ok(Some(poll_id)) = state.db.get_poll_id_by_message(cid, MsgId(msg_id_raw)) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message is not a poll",
        );
    };
    match state
        .db
        .close_poll_atomic(poll_id, UserId(bot.bot_user_id as u64))
    {
        Ok((poll_cid, mid, pts, poll)) => {
            broadcast_chat_pts(
                state,
                poll_cid,
                PtsUpdate::new(
                    poll_cid,
                    pts,
                    1,
                    UpdateEvent::PollUpdated {
                        chat_id: poll_cid,
                        message_id: mid,
                        poll: poll.clone(),
                    },
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            record_poll_update_for_bots(state, UserId(bot.bot_user_id as u64), &poll);
            bot_ok(tg_poll_json(&poll))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

pub(crate) fn handle_send_dice(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let emoji = param_str(params, "emoji").unwrap_or("🎲").trim();
    let effective_emoji = if emoji.is_empty() { "🎲" } else { emoji };
    let value = crate::messaging::permissions::roll_server_dice_value(effective_emoji);
    let content = MessageContent::Dice(DiceItem {
        emoji: effective_emoji.to_string(),
        value,
    });
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((_, json_val)) => bot_ok(json_val),
        Err(r) => r,
    }
}

pub(crate) fn handle_send_checklist(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true)
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    let checklist_obj = match params.get("checklist") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => None,
    };
    let title = checklist_obj
        .as_ref()
        .and_then(|c| c.get("title").and_then(|v| v.as_str()))
        .or_else(|| param_str(params, "title"))
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: checklist title is required",
        );
    }
    let raw_tasks = checklist_obj
        .as_ref()
        .and_then(|c| c.get("tasks").or_else(|| c.get("items")))
        .or_else(|| params.get("tasks").or_else(|| params.get("items")))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if raw_tasks.is_empty() || raw_tasks.len() > 32 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: checklist requires 1..=32 tasks",
        );
    }
    let mut items = Vec::with_capacity(raw_tasks.len());
    for (idx, t) in raw_tasks.iter().enumerate() {
        let id = t
            .get("id")
            .and_then(|v| {
                v.as_str()
                    .map(String::from)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .unwrap_or_else(|| format!("{}", idx + 1));
        let text = t
            .get("text")
            .or_else(|| t.get("title"))
            .and_then(|v| v.as_str())
            .or_else(|| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        let mut item = TodoItem::new(id, text);
        if t.get("completed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            item = item.with_completed(true, Some(chrono::Utc::now().timestamp_millis()));
        }
        items.push(item);
    }
    if items.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: checklist tasks cannot be empty",
        );
    }
    let list_id = format!("chk_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let card = TodoCard::new(list_id, title, items);
    let content = MessageContent::Todo(card);
    match persist_and_broadcast_bot_message(
        state, bot, cid, chat_val, content, params, None, None, None,
    ) {
        Ok((saved_id, json_val)) => {
            let others_can_append = checklist_obj
                .as_ref()
                .and_then(|c| {
                    c.get("others_can_add_tasks")
                        .or_else(|| c.get("others_can_append"))
                })
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let others_can_complete = checklist_obj
                .as_ref()
                .and_then(|c| {
                    c.get("others_can_mark_tasks_as_done")
                        .or_else(|| c.get("others_can_complete"))
                })
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let _ = state.db.save_message_todo_meta(
                cid,
                saved_id,
                UserId(bot.bot_user_id as u64),
                others_can_append,
                others_can_complete,
            );
            bot_ok(json_val)
        }
        Err(r) => r,
    }
}

pub(crate) fn handle_send_chat_action(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, _) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), false) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let action_raw = param_str(params, "action")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let typing_action = match action_raw.as_str() {
        "typing" => TypingAction::Typing,
        "upload_photo" => TypingAction::UploadPhoto,
        "record_video" => TypingAction::RecordVideo,
        "upload_video" => TypingAction::UploadVideo,
        "record_voice" | "record_audio" => TypingAction::RecordAudio,
        "upload_voice" | "upload_audio" => TypingAction::UploadAudio,
        "upload_document" => TypingAction::UploadDocument,
        "choose_sticker" => TypingAction::ChooseSticker,
        "find_location" => TypingAction::Typing,
        "record_video_note" => TypingAction::RecordRound,
        "upload_video_note" => TypingAction::UploadRound,
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: invalid chat action",
            );
        }
    };
    let bot_uid = UserId(bot.bot_user_id as u64);
    crate::routes::broadcast_chat_event(
        state,
        cid,
        UpdateEvent::UserTyping(TypingEvent::new(cid, bot_uid, typing_action)),
    );
    crate::routes::broadcast_chat_event(
        state,
        cid,
        UpdateEvent::BotActivityChanged {
            chat_id: cid,
            bot_user_id: bot_uid,
            state: action_raw,
            detail: None,
        },
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_send_message_draft(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, _) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), false) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let text = param_str(params, "text").unwrap_or("");
    if text.trim().is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: draft text is empty",
        );
    }
    let draft_id = param_i64(params, "draft_id").unwrap_or(1);
    let topic_id = param_i64(params, "message_thread_id").filter(|&t| t > 0);
    let now_ms = state.bot_event_hub.upsert_streaming_draft(
        bot.bot_user_id,
        cid,
        draft_id,
        text.to_string(),
    );
    let bot_uid = UserId(bot.bot_user_id as u64);

    crate::routes::broadcast_chat_event(
        state,
        cid,
        UpdateEvent::BotActivityChanged {
            chat_id: cid,
            bot_user_id: bot_uid,
            state: "streaming_draft".to_string(),
            detail: Some(text.to_string()),
        },
    );
    crate::routes::broadcast_chat_event(
        state,
        cid,
        UpdateEvent::DraftUpdated {
            chat_id: cid,
            topic_id,
            draft: Some(DraftDto {
                chat_id: cid.0,
                topic_id,
                text: text.to_string(),
                reply_to_msg_id: Some(draft_id),
                entities: Vec::new(),
                date_ms: now_ms,
            }),
        },
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_forward_message(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let src_target = match resolve_bot_target_chat(state, bot, params.get("from_chat_id")) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let (src_cid, src_chat_flags) = match src_target {
        BotTargetChat::PrivateUser {
            existing_chat: Some(c),
            ..
        } => (c.chat_id, c.flags),
        BotTargetChat::PrivateUser {
            existing_chat: None,
            ..
        } => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to forward not found",
            );
        }
        BotTargetChat::GroupChat { chat } => (chat.chat_id, chat.flags),
    };
    if (src_chat_flags & ChatFlags::BIT_NO_FORWARDS) != 0 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: the message can't be forwarded because chat has protected content",
        );
    }
    let Ok(Some(orig)) = state.db.get_message(src_cid, MsgId(msg_id_raw)) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to forward not found",
        );
    };
    if orig.deleted_at_ms.is_some() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to forward not found",
        );
    }
    let Ok(orig_item) = MessagePipeline::record_to_item(&orig) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: failed to decode source message",
        );
    };
    let (dst_cid, dst_chat_val) =
        match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true) {
            Ok(t) => t,
            Err(r) => return r,
        };
    let from_name = state
        .db
        .get_user(orig.sender_id)
        .ok()
        .flatten()
        .map(|u| u.first_name);
    let fwd = ForwardInfo {
        from_id: PeerId::User(orig.sender_id),
        from_name,
        date: orig.date_ms / 1000,
        original_message_id: Some(orig.message_id),
    };
    match persist_and_broadcast_bot_message(
        state,
        bot,
        dst_cid,
        dst_chat_val,
        orig_item.content,
        params,
        None,
        Some(fwd),
        None,
    ) {
        Ok((_, mut json_val)) => {
            if let Some(obj) = json_val.as_object_mut() {
                obj.insert("forward_date".into(), json!(orig.date_ms / 1000));
            }
            bot_ok(json_val)
        }
        Err(r) => r,
    }
}

pub(crate) fn handle_copy_message(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let src_target = match resolve_bot_target_chat(state, bot, params.get("from_chat_id")) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let (src_cid, src_chat_flags) = match src_target {
        BotTargetChat::PrivateUser {
            existing_chat: Some(c),
            ..
        } => (c.chat_id, c.flags),
        BotTargetChat::PrivateUser {
            existing_chat: None,
            ..
        } => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to copy not found",
            );
        }
        BotTargetChat::GroupChat { chat } => (chat.chat_id, chat.flags),
    };
    if (src_chat_flags & ChatFlags::BIT_NO_FORWARDS) != 0 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: the message can't be copied because chat has protected content",
        );
    }
    let Ok(Some(orig)) = state.db.get_message(src_cid, MsgId(msg_id_raw)) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to copy not found",
        );
    };
    if orig.deleted_at_ms.is_some() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to copy not found",
        );
    }
    let Ok(mut orig_item) = MessagePipeline::record_to_item(&orig) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: failed to decode source message",
        );
    };
    if let Some(new_cap) = param_str(params, "caption") {
        let cap_opt = if new_cap.is_empty() {
            None
        } else {
            Some(new_cap.to_string())
        };
        match &mut orig_item.content {
            MessageContent::Photo { caption, .. } => *caption = cap_opt,
            MessageContent::Video { caption, .. } => *caption = cap_opt,
            MessageContent::Document { caption, .. } => *caption = cap_opt,
            MessageContent::Audio { caption, .. } => *caption = cap_opt,
            MessageContent::Media(m) => m.caption = cap_opt,
            MessageContent::Animation(a) => a.caption = cap_opt,
            _ => {}
        }
    }
    let (dst_cid, dst_chat_val) =
        match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true) {
            Ok(t) => t,
            Err(r) => return r,
        };
    match persist_and_broadcast_bot_message(
        state,
        bot,
        dst_cid,
        dst_chat_val,
        orig_item.content,
        params,
        None,
        None,
        None,
    ) {
        Ok((saved_id, _)) => bot_ok(json!({ "message_id": saved_id.0 })),
        Err(r) => r,
    }
}

fn resolve_existing_bot_message(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Result<(ChatId, Value, crate::db::schema::MessageRecord), Response> {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        ));
    };
    let target = resolve_bot_target_chat(state, bot, params.get("chat_id"))?;
    let (cid, chat_val) = match target {
        BotTargetChat::PrivateUser {
            user,
            existing_chat: Some(chat),
        } => (chat.chat_id, tg_private_chat_json(&user)),
        BotTargetChat::PrivateUser {
            existing_chat: None,
            ..
        } => {
            return Err(bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to edit not found",
            ));
        }
        BotTargetChat::GroupChat { chat } => (chat.chat_id, tg_group_chat_json(&chat)),
    };
    let Ok(Some(existing)) = state.db.get_message(cid, MsgId(msg_id_raw)) else {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to edit not found",
        ));
    };
    if existing.deleted_at_ms.is_some() {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to edit not found",
        ));
    }
    if existing.sender_id.0 != bot.bot_user_id as u64 {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message can't be edited",
        ));
    }
    Ok((cid, chat_val, existing))
}

pub(crate) fn handle_edit_message_caption(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val, existing) = match resolve_existing_bot_message(state, bot, params) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Ok(mut item) = MessagePipeline::record_to_item(&existing) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message can't be edited",
        );
    };
    let new_caption = param_str(params, "caption").map(|s| s.to_string());
    let cap_opt = new_caption.clone().filter(|s| !s.is_empty());
    match &mut item.content {
        MessageContent::Photo { caption, .. } => *caption = cap_opt,
        MessageContent::Video { caption, .. } => *caption = cap_opt,
        MessageContent::Document { caption, .. } => *caption = cap_opt,
        MessageContent::Audio { caption, .. } => *caption = cap_opt,
        MessageContent::Media(m) => m.caption = cap_opt,
        MessageContent::Animation(a) => a.caption = cap_opt,
        MessageContent::Voice(_) => {}
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message has no caption to edit",
            );
        }
    }

    let mut pts_update =
        match state
            .message_pipeline
            .edit_message(cid, existing.message_id, item.content.clone())
        {
            Ok(u) => u,
            Err(e) => return bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
        };

    let (kb_opt, rm_opt) = if params.contains_key("reply_markup") {
        let (kb, rm) = parse_reply_markup(params.get("reply_markup"));
        let kb_json = serde_json::to_string(&kb).unwrap_or_else(|_| "[]".into());
        let rm_json = rm.as_ref().and_then(|r| serde_json::to_string(r).ok());
        let _ = state.db.update_message_reply_markup(
            cid,
            existing.message_id,
            rm_json.as_deref(),
            Some(&kb_json),
        );
        (if kb.is_empty() { None } else { Some(kb) }, rm)
    } else {
        let rm = existing
            .reply_markup_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        (item.inline_keyboard.clone(), rm)
    };
    if let UpdateEvent::EditMessage(ref mut edited) = pts_update.event {
        edited.inline_keyboard = kb_opt.clone();
        edited.reply_markup = rm_opt.clone();
    }
    broadcast_chat_pts(state, cid, pts_update);

    let mut msg_json = build_tg_message_json_from_content(
        existing.message_id,
        tg_bot_user_json(bot),
        chat_val,
        existing.date_ms / 1000,
        &item.content,
        rm_opt.as_ref(),
        kb_opt.as_ref(),
        existing.topic_id.map(|t| t.0),
        existing.grouped_id,
    );
    if let Some(cap) = new_caption.filter(|s| !s.is_empty()) {
        if let Some(obj) = msg_json.as_object_mut() {
            obj.insert("caption".into(), json!(cap));
        }
    }
    bot_ok(msg_json)
}

pub(crate) async fn handle_edit_message_media(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let (cid, chat_val, existing) = match resolve_existing_bot_message(state, bot, params) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let media_obj = match params.get("media") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => None,
    };
    let Some(m) = media_obj else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: media object is required",
        );
    };
    let kind = m
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let media_ref = m.get("media").and_then(|v| v.as_str());
    let caption = m
        .get("caption")
        .and_then(|v| v.as_str())
        .map(String::from)
        .filter(|s| !s.is_empty());
    let (def_name, def_mime) = match kind.as_str() {
        "photo" => ("photo.jpg", "image/jpeg"),
        "video" => ("video.mp4", "video/mp4"),
        "audio" => ("audio.mp3", "audio/mpeg"),
        "animation" => ("animation.mp4", "video/mp4"),
        "document" => ("document.bin", "application/octet-stream"),
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: unsupported media type",
            );
        }
    };
    let dto = match resolve_media_source(
        state, bot, cid, parsed, media_ref, "media", def_name, def_mime, false, false,
    )
    .await
    {
        Ok(d) => d,
        Err(r) => return r,
    };
    let new_content = match kind.as_str() {
        "photo" => MessageContent::Photo {
            file_id: dto.media_id,
            caption,
            width: dto.width.unwrap_or(0),
            height: dto.height.unwrap_or(0),
        },
        "video" => MessageContent::Video {
            file_id: dto.media_id,
            duration: dto.duration_seconds.unwrap_or(0),
            width: dto.width.unwrap_or(0),
            height: dto.height.unwrap_or(0),
            caption,
        },
        "audio" => MessageContent::Audio {
            file_id: dto.media_id,
            duration: dto.duration_seconds.unwrap_or(0),
            title: m.get("title").and_then(|v| v.as_str()).map(String::from),
            performer: m
                .get("performer")
                .and_then(|v| v.as_str())
                .map(String::from),
            caption,
        },
        "animation" => MessageContent::Animation(AnimationItem {
            file_id: dto.media_id,
            file_name: Some(dto.filename),
            mime_type: dto.mime_type,
            width: dto.width.unwrap_or(320),
            height: dto.height.unwrap_or(240),
            duration_seconds: dto.duration_seconds.unwrap_or(0),
            size_bytes: dto.size_bytes,
            thumbnail: None,
            caption,
        }),
        _ => MessageContent::Document {
            file_id: dto.media_id,
            file_name: dto.filename,
            mime_type: dto.mime_type,
            size_bytes: dto.size_bytes,
            caption,
        },
    };

    let mut pts_update =
        match state
            .message_pipeline
            .edit_message(cid, existing.message_id, new_content.clone())
        {
            Ok(u) => u,
            Err(e) => return bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
        };
    let (kb_rows, rm_opt) = if params.contains_key("reply_markup") {
        let (kb, rm) = parse_reply_markup(params.get("reply_markup"));
        let kb_json = serde_json::to_string(&kb).unwrap_or_else(|_| "[]".into());
        let rm_json = rm.as_ref().and_then(|r| serde_json::to_string(r).ok());
        let _ = state.db.update_message_reply_markup(
            cid,
            existing.message_id,
            rm_json.as_deref(),
            Some(&kb_json),
        );
        (kb, rm)
    } else {
        let kb = state
            .db
            .get_message_extras(cid, existing.message_id)
            .ok()
            .and_then(|(ikb, _, _)| ikb)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let rm = existing
            .reply_markup_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        (kb, rm)
    };
    if let UpdateEvent::EditMessage(ref mut edited) = pts_update.event {
        if !kb_rows.is_empty() {
            edited.inline_keyboard = Some(kb_rows.clone());
        }
        edited.reply_markup = rm_opt.clone();
    }
    broadcast_chat_pts(state, cid, pts_update);

    let msg_json = build_tg_message_json_from_content(
        existing.message_id,
        tg_bot_user_json(bot),
        chat_val,
        existing.date_ms / 1000,
        &new_content,
        rm_opt.as_ref(),
        if kb_rows.is_empty() {
            None
        } else {
            Some(&kb_rows)
        },
        existing.topic_id.map(|t| t.0),
        existing.grouped_id,
    );
    bot_ok(msg_json)
}

pub(crate) fn handle_edit_message_reply_markup(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let (cid, chat_val, existing) = match resolve_existing_bot_message(state, bot, params) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Ok(mut item) = MessagePipeline::record_to_item(&existing) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message can't be edited",
        );
    };
    let (kb_rows, rm_opt) = parse_reply_markup(params.get("reply_markup"));
    let kb_json = serde_json::to_string(&kb_rows).unwrap_or_else(|_| "[]".into());
    let rm_json = rm_opt.as_ref().and_then(|r| serde_json::to_string(r).ok());
    let _ = state.db.update_message_reply_markup(
        cid,
        existing.message_id,
        rm_json.as_deref(),
        Some(&kb_json),
    );
    item.inline_keyboard = if kb_rows.is_empty() {
        None
    } else {
        Some(kb_rows.clone())
    };
    item.reply_markup = rm_opt.clone();
    if let Ok((_, pts_update)) =
        state
            .pts_engine
            .advance_pts(cid, 1, UpdateEvent::EditMessage(item.clone()))
    {
        broadcast_chat_pts(state, cid, pts_update);
    }

    let msg_json = build_tg_message_json_from_content(
        existing.message_id,
        tg_bot_user_json(bot),
        chat_val,
        existing.date_ms / 1000,
        &item.content,
        rm_opt.as_ref(),
        if kb_rows.is_empty() {
            None
        } else {
            Some(&kb_rows)
        },
        existing.topic_id.map(|t| t.0),
        existing.grouped_id,
    );
    bot_ok(msg_json)
}

pub(crate) fn handle_set_message_reaction(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let (cid, _) = match resolve_sendable_bot_target(state, bot, params.get("chat_id"), false) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let msg_id = MsgId(msg_id_raw);
    if state.db.get_message(cid, msg_id).ok().flatten().is_none() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message not found",
        );
    }

    let reactions_arr = match params.get("reaction") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::String(s)) => serde_json::from_str::<Vec<Value>>(s).unwrap_or_default(),
        _ => Vec::new(),
    };
    let bot_uid = UserId(bot.bot_user_id as u64);
    let existing_reactions = state
        .db
        .list_message_reactions(cid, msg_id, bot_uid)
        .unwrap_or_default();

    let mut desired: Vec<String> = Vec::new();
    for r in &reactions_arr {
        if let Some(emoji) = r
            .get("emoji")
            .and_then(|v| v.as_str())
            .or_else(|| r.get("custom_emoji_id").and_then(|v| v.as_str()))
            .or_else(|| r.as_str())
        {
            let clean = emoji.trim();
            if !clean.is_empty() && !desired.iter().any(|e| e == clean) {
                desired.push(clean.to_string());
            }
        }
    }

    let mut last_pts_and_counts = None;
    for prev in &existing_reactions {
        if prev.chosen && !desired.iter().any(|e| e == &prev.emoji) {
            if let Ok((pts, _, counts)) =
                state
                    .db
                    .toggle_reaction_atomic(cid, msg_id, bot_uid, &prev.emoji, "remove")
            {
                last_pts_and_counts = Some((pts, counts));
            }
        }
    }
    for emoji in &desired {
        if let Ok((pts, _, counts)) = state
            .db
            .toggle_reaction_atomic(cid, msg_id, bot_uid, emoji, "add")
        {
            last_pts_and_counts = Some((pts, counts));
        }
    }
    if let Some((pts, counts)) = last_pts_and_counts {
        let ev = UpdateEvent::ReactionUpdated(ReactionEvent::new(cid, msg_id, bot_uid, counts));
        broadcast_chat_pts(
            state,
            cid,
            PtsUpdate::new(cid, pts, 1, ev, chrono::Utc::now().timestamp_millis()),
        );
    }
    bot_ok(json!(true))
}
