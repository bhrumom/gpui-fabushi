use crate::routes::{check_active_membership, err_resp, map_telegram_err, parse_json_object};
use crate::server::{AppState, AuthBearer, extract_message_content_text, is_welcome_bot_chat};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use gpui_telegram_core::types::{ChatId, MsgId, UserId};
use gpui_telegram_proto::contracts::{SearchHitDto, StarGiftRequest};
use gpui_telegram_proto::message::MessageContent;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn normalize_timestamp_ms(raw: i64) -> i64 {
    if raw > 0 && raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn contains_hashtag_ci(text: &str, hashtag_lower: &str) -> bool {
    let lower = text.to_lowercase();
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(hashtag_lower) {
        let pos = start + rel;
        let end = pos + hashtag_lower.len();
        let prev_ok = pos == 0
            || !lower[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let next_ok = end == lower.len()
            || !lower[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if prev_ok && next_ok {
            return true;
        }
        start = end;
    }
    false
}

pub async fn search_unified(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    crate::routes::enforce_ttl_expiry(&state).await;
    let q = params
        .get("q")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let category = params
        .get("category")
        .or_else(|| params.get("filter"))
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| "chats".into());
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let scoped_chat = match params
        .get("chat_id")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&c| c > 0)
    {
        Some(cid) => {
            if let Err(r) = check_active_membership(&state, ChatId(cid), auth.user_id) {
                return r;
            }
            Some(ChatId(cid))
        }
        None => None,
    };

    let member_chats: Vec<ChatId> = match scoped_chat {
        Some(cid) => vec![cid],
        None => state
            .db
            .list_user_member_chat_ids(auth.user_id)
            .unwrap_or_default(),
    };
    let allowed_set: HashSet<i64> = member_chats.iter().map(|c| c.0).collect();
    let allowed_vec: Vec<i64> = member_chats.iter().map(|c| c.0).collect();
    let mode = params
        .get("mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let entity_hint = params
        .get("entity")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let mut hits: Vec<SearchHitDto> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    let mut bot_chat_map: HashMap<i64, i64> = HashMap::new();
    let q_lower = q.to_lowercase();
    let q_clean = q_lower.trim_start_matches('@');

    let sender_filter = params
        .get("sender_id")
        .or_else(|| params.get("from_id"))
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0);
    let sender_filter_str = sender_filter.map(|v| v.to_string());
    let from_date_ms = params
        .get("from_date")
        .or_else(|| params.get("from_date_ms"))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(normalize_timestamp_ms);
    let to_date_ms = params
        .get("to_date")
        .or_else(|| params.get("to_date_ms"))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(normalize_timestamp_ms);
    let media_type_filter = params
        .get("media_type")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let has_message_filters = sender_filter.is_some()
        || from_date_ms.is_some()
        || to_date_ms.is_some()
        || media_type_filter.is_some();
    let is_hashtag_query = q.starts_with('#') && q.len() > 1;

    // 1. Scoped Hybrid Memory + Tantivy full-text + hashtag/filtered DB search over message bodies
    if (!q.is_empty() || has_message_filters)
        && matches!(
            category.as_str(),
            "all" | "chats" | "messages" | "hybrid" | ""
        )
    {
        if !q.is_empty() && (mode == "hybrid" || category == "hybrid") {
            let hybrid_hits =
                state
                    .hybrid_memory
                    .search_with_limit(&q, None, &allowed_vec, entity_hint, limit);
            for h in hybrid_hits {
                if !allowed_set.contains(&h.chat_id) {
                    continue;
                }
                let mid = if h.message_id.starts_with("file:") {
                    0
                } else {
                    h.message_id
                        .rsplit(':')
                        .next()
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0)
                };
                if mid > 0
                    && state
                        .db
                        .is_message_hidden_for_user(auth.user_id, ChatId(h.chat_id), MsgId(mid))
                        .unwrap_or(false)
                {
                    continue;
                }
                let (sender_id, date_ms, media_type) = if mid > 0 {
                    let Some(r) = state
                        .db
                        .get_message(ChatId(h.chat_id), MsgId(mid))
                        .ok()
                        .flatten()
                        .filter(|r| r.deleted_at_ms.is_none())
                    else {
                        continue;
                    };
                    if r.content_json.contains("\"type\":\"Encrypted\"") {
                        continue;
                    }
                    (r.sender_id.0, r.date_ms, r.media_type)
                } else {
                    (0, 0, Some("file".to_string()))
                };
                if let Some(sf) = sender_filter {
                    if sender_id != sf {
                        continue;
                    }
                }
                if let Some(fd) = from_date_ms {
                    if date_ms < fd {
                        continue;
                    }
                }
                if let Some(td) = to_date_ms {
                    if date_ms > td {
                        continue;
                    }
                }
                if let Some(ref mt) = media_type_filter {
                    if media_type.as_deref().map(|s| s.to_ascii_lowercase()) != Some(mt.clone()) {
                        continue;
                    }
                }
                hits.push(SearchHitDto {
                    chat_id: h.chat_id,
                    message_id: mid,
                    sender_id,
                    date_ms,
                    text: h.content.clone(),
                    snippet_html: h.content,
                    media_type,
                });
            }
        }
        if is_hashtag_query {
            let tag_lower = q_lower.clone();
            if let Ok(rows) = state.db.list_messages_filtered_db(
                &allowed_vec,
                auth.user_id,
                Some(&q),
                sender_filter.map(UserId),
                media_type_filter.as_deref(),
                from_date_ms,
                to_date_ms,
                limit * 2,
            ) {
                for rec in rows {
                    if hits
                        .iter()
                        .any(|e| e.chat_id == rec.chat_id.0 && e.message_id == rec.message_id.0)
                    {
                        continue;
                    }
                    if let Ok(item) =
                        crate::messaging::pipeline::MessagePipeline::record_to_item(&rec)
                    {
                        if matches!(item.content, MessageContent::Encrypted(_)) {
                            continue;
                        }
                        let text = extract_message_content_text(&item.content);
                        if !contains_hashtag_ci(&text, &tag_lower) {
                            continue;
                        }
                        hits.push(SearchHitDto {
                            chat_id: rec.chat_id.0,
                            message_id: rec.message_id.0,
                            sender_id: rec.sender_id.0,
                            date_ms: rec.date_ms,
                            snippet_html: text.clone(),
                            text,
                            media_type: rec.media_type,
                        });
                        if hits.len() >= limit {
                            break;
                        }
                    }
                }
            }
        } else if hits.len() < limit {
            let q_opt = (!q.is_empty()).then_some(q.as_str());
            if let Ok(t_hits) = state.search_indexer.search_hits_filtered(
                q_opt,
                &allowed_vec,
                sender_filter_str.as_deref(),
                media_type_filter.as_deref(),
                from_date_ms,
                to_date_ms,
                limit * 2,
            ) {
                for h in t_hits {
                    if let Ok(cid_num) = h.chat_id.parse::<i64>() {
                        if !allowed_set.contains(&cid_num) {
                            continue;
                        }
                        let mid = if h.message_id.starts_with("file:") {
                            0
                        } else {
                            h.message_id
                                .rsplit(':')
                                .next()
                                .and_then(|s| s.parse::<i64>().ok())
                                .unwrap_or(0)
                        };
                        if hits.iter().any(|existing| {
                            existing.chat_id == cid_num && existing.message_id == mid
                        }) {
                            continue;
                        }
                        if mid > 0
                            && state
                                .db
                                .is_message_hidden_for_user(
                                    auth.user_id,
                                    ChatId(cid_num),
                                    MsgId(mid),
                                )
                                .unwrap_or(false)
                        {
                            continue;
                        }
                        let Some(rec) = state
                            .db
                            .get_message(ChatId(cid_num), MsgId(mid))
                            .ok()
                            .flatten()
                            .filter(|r| r.deleted_at_ms.is_none())
                        else {
                            continue;
                        };
                        let Ok(item) =
                            crate::messaging::pipeline::MessagePipeline::record_to_item(&rec)
                        else {
                            continue;
                        };
                        if matches!(item.content, MessageContent::Encrypted(_)) {
                            continue;
                        }
                        let text = extract_message_content_text(&item.content);
                        hits.push(SearchHitDto {
                            chat_id: cid_num,
                            message_id: mid,
                            sender_id: rec.sender_id.0,
                            date_ms: rec.date_ms,
                            text,
                            snippet_html: h.snippet_html,
                            media_type: rec.media_type,
                        });
                        if hits.len() >= limit {
                            break;
                        }
                    }
                }
            }
            if hits.is_empty() && (!q.is_empty() || has_message_filters) {
                if let Ok(rows) = state.db.list_messages_filtered_db(
                    &allowed_vec,
                    auth.user_id,
                    q_opt,
                    sender_filter.map(UserId),
                    media_type_filter.as_deref(),
                    from_date_ms,
                    to_date_ms,
                    limit,
                ) {
                    for rec in rows {
                        if let Ok(item) =
                            crate::messaging::pipeline::MessagePipeline::record_to_item(&rec)
                        {
                            if matches!(item.content, MessageContent::Encrypted(_)) {
                                continue;
                            }
                            let text = extract_message_content_text(&item.content);
                            hits.push(SearchHitDto {
                                chat_id: rec.chat_id.0,
                                message_id: rec.message_id.0,
                                sender_id: rec.sender_id.0,
                                date_ms: rec.date_ms,
                                snippet_html: text.clone(),
                                text,
                                media_type: rec.media_type,
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Categorized chat & media/link/file filter scan over authorized chats
    if let Ok(chats) = state.db.list_user_chats(auth.user_id) {
        for c in chats {
            if !allowed_set.contains(&c.chat_id.0) {
                continue;
            }
            let members = state.db.get_chat_members(c.chat_id).unwrap_or_default();
            let is_bot = is_welcome_bot_chat(c.chat_id)
                || c.chat_type == 4
                || c.username
                    .as_deref()
                    .map(|u| u.to_lowercase().ends_with("bot"))
                    .unwrap_or(false)
                || (c.chat_type == 0
                    && members.iter().any(|&m| {
                        m != auth.user_id
                            && state
                                .db
                                .get_user(m)
                                .ok()
                                .flatten()
                                .map(|u| u.is_bot)
                                .unwrap_or(false)
                    }));
            let ctype = if is_bot {
                "bot"
            } else if c.chat_type == 0 {
                "private"
            } else if c.chat_type == 3 {
                "channel"
            } else {
                "group"
            };
            let msgs = state
                .db
                .list_messages_with_topic_for_user(c.chat_id, None, None, 40, Some(auth.user_id))
                .unwrap_or_default();
            let preview = msgs
                .first()
                .and_then(|r| crate::messaging::pipeline::MessagePipeline::record_to_item(r).ok())
                .map(|i| extract_message_content_text(&i.content))
                .unwrap_or_else(|| c.about.clone().unwrap_or_default());

            let effective_chat_title = if is_bot
                && matches!(c.chat_type, 0 | 4)
                && !is_welcome_bot_chat(c.chat_id)
            {
                members
                    .iter()
                    .copied()
                    .find(|&m| m != auth.user_id)
                    .and_then(|peer_uid| {
                        state
                            .fabushi_bots
                            .get_by_user_id(peer_uid.0 as i64)
                            .map(|inst| inst.profile().name)
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| {
                                state
                                    .db
                                    .get_bot_by_user_id(peer_uid.0 as i64)
                                    .ok()
                                    .flatten()
                                    .map(|b| b.display_name)
                                    .filter(|s| !s.trim().is_empty())
                            })
                            .or_else(|| {
                                state
                                    .db
                                    .get_user(peer_uid)
                                    .ok()
                                    .flatten()
                                    .map(|u| u.first_name)
                                    .filter(|s| !s.trim().is_empty())
                            })
                    })
                    .unwrap_or_else(|| c.title.clone())
            } else {
                c.title.clone()
            };

            if matches!(
                category.as_str(),
                "chats" | "channels" | "apps" | "bots" | "all" | ""
            ) {
                if is_bot {
                    for &m in &members {
                        if m != auth.user_id {
                            bot_chat_map.entry(m.0 as i64).or_insert(c.chat_id.0);
                        }
                    }
                }
                let cat_ok = if category == "apps" || category == "bots" {
                    is_bot
                } else if category == "channels" {
                    matches!(ctype, "channel" | "group")
                } else {
                    true
                };
                let q_ok = q_lower.is_empty()
                    || effective_chat_title.to_lowercase().contains(&q_lower)
                    || preview.to_lowercase().contains(&q_lower)
                    || c.username
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains(q_clean));
                if cat_ok && q_ok && !has_message_filters && !is_hashtag_query {
                    results.push(json!({
                        "chat_id": c.chat_id.0, "title": effective_chat_title, "subtitle": preview,
                        "chat_type": ctype, "is_bot": is_bot, "kind": "chat",
                    }));
                }
            } else {
                for r in &msgs {
                    if let Ok(item) = crate::messaging::pipeline::MessagePipeline::record_to_item(r)
                    {
                        if matches!(item.content, MessageContent::Encrypted(_)) {
                            continue;
                        }
                        let txt = extract_message_content_text(&item.content);
                        let matched = match category.as_str() {
                            "media" | "photos" | "videos" => matches!(
                                item.content,
                                MessageContent::Media(_)
                                    | MessageContent::Photo { .. }
                                    | MessageContent::Video { .. }
                            ),
                            "files" | "documents" => matches!(
                                item.content,
                                MessageContent::Document { .. } | MessageContent::Media(_)
                            ),
                            "music" | "audio" => {
                                matches!(item.content, MessageContent::Audio { .. })
                            }
                            "voice" => matches!(
                                item.content,
                                MessageContent::Voice(_) | MessageContent::VideoNote(_)
                            ),
                            "links" => {
                                matches!(item.content, MessageContent::WebPage(_))
                                    || txt.contains("http://")
                                    || txt.contains("https://")
                            }
                            _ => false,
                        };
                        if matched && (q_lower.is_empty() || txt.to_lowercase().contains(&q_lower))
                        {
                            hits.push(SearchHitDto {
                                chat_id: c.chat_id.0,
                                message_id: r.message_id.0,
                                sender_id: r.sender_id.0,
                                date_ms: r.date_ms,
                                text: txt.clone(),
                                snippet_html: txt.clone(),
                                media_type: r.media_type.clone(),
                            });
                            results.push(json!({ "chat_id": c.chat_id.0, "message_id": r.message_id.0, "title": effective_chat_title, "subtitle": txt, "kind": category }));
                        }
                    }
                }
            }
        }
    }

    // 3. Global directory search for @BotFather, user-created bots, and published Mini Apps
    let mut global_apps: Vec<gpui_telegram_proto::miniapp_contracts::MiniAppEntry> = Vec::new();
    let mut global_bots: Vec<gpui_telegram_proto::miniapp_contracts::BotRegistryEntry> = Vec::new();
    let include_global_catalog = matches!(category.as_str(), "apps" | "bots" | "miniapps" | "all")
        || (!q_lower.is_empty() && matches!(category.as_str(), "chats" | ""));
    if scoped_chat.is_none() && include_global_catalog {
        if !matches!(category.as_str(), "miniapps") {
            if let Ok(bots) = state.db.list_all_bots() {
                for bot in bots {
                    let is_botfather =
                        bot.bot_user_id == crate::db::miniapp_store::BOTFATHER_USER_ID as i64;
                    let is_creator_studio =
                        bot.bot_user_id == gpui_telegram_proto::CREATOR_STUDIO_BOT_USER_ID
                            || bot.bot_user_id == gpui_telegram_proto::FABUSHI_MODERATION_BOT_USER_ID;
                    let q_ok = q_lower.is_empty()
                        || bot.username.to_lowercase().contains(q_clean)
                        || bot.display_name.to_lowercase().contains(&q_lower)
                        || bot.description.to_lowercase().contains(&q_lower)
                        || (is_botfather
                            && ("机器人之父".contains(&q_lower)
                                || q_lower.contains("机器人")
                                || q_lower.contains("botfather")))
                        || (is_creator_studio
                            && ("创作助手发布图书音乐游戏应用".contains(&q_lower)
                                || q_lower.contains("创作")
                                || q_lower.contains("发布")
                                || q_lower.contains("creator")));
                    if q_ok {
                        global_bots.push(
                            crate::routes::bots_miniapps::bot_record_to_entry_for_viewer(
                                &state,
                                &bot,
                                auth.user_id.0 as i64,
                            ),
                        );
                        if bot_chat_map.contains_key(&bot.bot_user_id) && q_lower.is_empty() {
                            // Already represented as an active bot chat in `results` unless specifically queried
                            continue;
                        }
                        let existing_cid = bot_chat_map.get(&bot.bot_user_id).copied();
                        results.push(json!({
                            "kind": "bot",
                            "bot_user_id": bot.bot_user_id,
                            "username": bot.username,
                            "title": bot.display_name,
                            "subtitle": format!("@{} · {}", bot.username, bot.description),
                            "description": bot.description,
                            "chat_id": existing_cid,
                            "chat_type": "bot",
                            "is_bot": true,
                            "is_official": bot.is_official,
                            "is_inline": bot.is_inline,
                            "allow_attach_menu": bot.allow_attach_menu,
                            "menu_button_text": bot.menu_button_text,
                            "menu_button_url": bot.menu_button_url,
                        }));
                    }
                }
            }
        }

        if !matches!(category.as_str(), "bots") {
            let installed_map: HashMap<String, (i64, bool)> = state
                .db
                .list_user_installed_mini_apps(auth.user_id.0 as i64)
                .unwrap_or_default()
                .into_iter()
                .map(|(app, install, _)| {
                    (
                        app.app_id,
                        (install.companion_chat_id, install.allow_write_access),
                    )
                })
                .collect();
            if let Ok(apps) = state.db.search_published_mini_apps(q_clean, None) {
                for app in apps {
                    let companion_cid = installed_map
                        .get(&app.app_id)
                        .map(|(cid, _)| *cid)
                        .or_else(|| bot_chat_map.get(&app.bot_user_id).copied());
                    global_apps.push(crate::routes::bots_miniapps::miniapp_record_to_entry(
                        &state,
                        &app,
                        auth.user_id.0 as i64,
                        Some(&installed_map),
                    ));
                    results.push(json!({
                        "kind": "mini_app",
                        "app_id": app.app_id,
                        "bot_user_id": app.bot_user_id,
                        "bot_username": app.bot_username,
                        "short_name": app.short_name,
                        "title": app.title,
                        "subtitle": format!("@{} /{} · {}", app.bot_username, app.short_name, app.description),
                        "description": app.description,
                        "category": app.category,
                        "icon_emoji": app.icon_emoji,
                        "web_url": app.web_url,
                        "chat_id": companion_cid,
                        "companion_chat_id": companion_cid,
                        "is_installed": installed_map.contains_key(&app.app_id),
                        "is_bot": false,
                        "install_count": app.install_count,
                    }));
                }
            }
        }
    }

    // 4. Global public peer discovery (public channels/groups & public human/bot users — NEVER private unjoined chats)
    let mut public_chats: Vec<Value> = Vec::new();
    let mut public_peers: Vec<Value> = Vec::new();
    if scoped_chat.is_none() && !q_clean.is_empty() && !is_hashtag_query && !has_message_filters {
        if let Ok(pub_chats) = state.db.search_public_chats(q_clean, 20) {
            for c in pub_chats {
                let kind_str = if c.chat_type == 3 { "channel" } else { "group" };
                let entry = json!({
                    "kind": kind_str,
                    "chat_id": c.chat_id.0,
                    "title": c.title,
                    "username": c.username,
                    "about": c.about,
                    "chat_type": c.chat_type,
                    "is_public": true,
                });
                public_chats.push(entry.clone());
                public_peers.push(entry);
            }
        }
        if let Ok(pub_users) = state.db.search_public_users(q_clean, 20) {
            for u in pub_users {
                if state
                    .db
                    .is_user_blocked(u.user_id, auth.user_id)
                    .unwrap_or(false)
                    || state
                        .db
                        .is_user_blocked(auth.user_id, u.user_id)
                        .unwrap_or(false)
                {
                    continue;
                }
                let profile = crate::routes::user_record_to_profile_for_viewer(
                    &state,
                    &u,
                    Some(auth.user_id),
                );
                public_peers.push(json!({
                    "kind": if u.is_bot { "bot" } else { "user" },
                    "user_id": profile.user_id,
                    "username": profile.username,
                    "first_name": profile.first_name,
                    "last_name": profile.last_name,
                    "bio": profile.bio,
                    "is_bot": profile.is_bot,
                    "is_verified": profile.is_verified,
                }));
            }
        }
    }

    if results.is_empty() && !hits.is_empty() {
        for h in &hits {
            results.push(json!({ "chat_id": h.chat_id, "message_id": h.message_id, "sender_id": h.sender_id, "text": h.text, "snippet_html": h.snippet_html, "date_ms": h.date_ms, "kind": "message" }));
        }
    }
    let total = hits.len().max(results.len()).max(public_peers.len());
    (
        StatusCode::OK,
        Json(json!({
            "query": q,
            "category": category,
            "total": total,
            "hits": hits,
            "results": results,
            "apps": global_apps,
            "bots": global_bots,
            "peers": public_peers,
            "public_chats": public_chats,
        })),
    )
        .into_response()
}

pub async fn chat_statistics(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let (chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !is_admin && chat.creator_id != auth.user_id {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to view chat statistics",
        );
    }
    match state.db.compute_chat_statistics(ChatId(chat_id)) {
        Ok(stats) => (StatusCode::OK, Json(stats)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_chat_export_html(payload: &Value) -> String {
    let title = payload
        .get("chat")
        .and_then(|c| c.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("Chat Export");
    let escaped_title = escape_html_text(title);
    let mut html = String::with_capacity(2048);
    html.push_str("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    html.push_str(&format!("<title>{escaped_title}</title>"));
    html.push_str("<style>body{font-family:system-ui,sans-serif;max-width:860px;margin:24px auto;padding:0 16px;background:#f7f8fa;color:#111}article{background:#fff;border-radius:10px;padding:12px 14px;margin:10px 0;box-shadow:0 1px 2px rgba(0,0,0,.06)}.meta{font-size:12px;color:#555;margin-bottom:4px}.body{white-space:pre-wrap;word-break:break-word}</style>");
    html.push_str("</head><body>");
    html.push_str(&format!("<h1>{escaped_title}</h1><section>"));
    if let Some(msgs) = payload.get("messages").and_then(|v| v.as_array()) {
        for m in msgs {
            let mid = m.get("message_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let sender_id = m.get("sender_id").and_then(|v| v.as_u64()).unwrap_or(0);
            let date_ms = m.get("date_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            let content_val = m.get("content").cloned().unwrap_or(Value::Null);
            let body_text = serde_json::from_value::<MessageContent>(content_val.clone())
                .ok()
                .map(|c| extract_message_content_text(&c))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    content_val
                        .get("data")
                        .and_then(|d| {
                            d.get("text")
                                .or_else(|| d.get("caption"))
                                .or_else(|| d.get("question"))
                        })
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                });
            let escaped_body = escape_html_text(&body_text);
            html.push_str(&format!(
                "<article data-message-id=\"{mid}\"><div class=\"meta\">#{mid} &middot; User {sender_id} &middot; {date_ms}</div><div class=\"body\">{escaped_body}</div></article>"
            ));
        }
    }
    html.push_str("</section></body></html>");
    html
}

pub async fn chat_export(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (chat, _, _) = match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if (chat.flags & gpui_telegram_core::types::ChatFlags::BIT_NO_FORWARDS) != 0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "chat_forwards_restricted",
            "Exporting chat history is disabled for protected (no_forwards) chats",
        );
    }
    crate::routes::enforce_ttl_expiry(&state).await;
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(500)
        .clamp(1, 5000);
    let format = q
        .get("format")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "json".to_string());
    if !matches!(format.as_str(), "" | "json" | "html") {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_export_format",
            "Unsupported export format; supported formats are 'json' and 'html'",
        );
    }
    match state
        .db
        .export_chat_payload_for_user(ChatId(chat_id), Some(auth.user_id), limit)
    {
        Ok(payload) => {
            if format == "html" {
                let html = render_chat_export_html(&payload);
                (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    html,
                )
                    .into_response()
            } else {
                (StatusCode::OK, Json(payload)).into_response()
            }
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn wallet_balance(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.get_wallet_balance(auth.user_id) {
        Ok(b) => {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let workspace_id = crate::db::billing_store::personal_workspace_id(auth.user_id);
            let billing_summary = state
                .db
                .billing_get_summary(&workspace_id, auth.user_id, now_ms)
                .ok();
            let credit_balance_micros = billing_summary
                .as_ref()
                .map(|s| s.credit_balance_micros)
                .unwrap_or(0);
            let plan_tier = billing_summary
                .as_ref()
                .map(|s| s.plan_tier.as_str())
                .unwrap_or("free");
            (
                StatusCode::OK,
                Json(json!({
                    "user_id": b.user_id,
                    "workspace_id": workspace_id,
                    "credit_balance_micros": credit_balance_micros,
                    "credit_balance_usd": (credit_balance_micros as f64) / 1_000_000.0,
                    "plan_tier": plan_tier,
                    "stars_balance": b.stars_balance,
                    "balance_stars": b.stars_balance,
                    "ton_nano": b.ton_nano,
                    "updated_at_ms": b.updated_at_ms,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn wallet_transactions(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_wallet_transactions(auth.user_id) {
        Ok(txs) => (StatusCode::OK, Json(json!({ "transactions": txs }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

enum ReceiptTopupOutcome {
    Credited(
        gpui_telegram_proto::contracts::WalletBalanceDto,
        gpui_telegram_proto::contracts::WalletTransactionDto,
    ),
    AlreadyClaimed,
    Forbidden(String),
}

/// Derives the authoritative star top-up entitlement for a PAID order record.
/// Rejects membership-only plans (`monthly`, `quarterly`, `yearly`, `go`, `go_plus`, `go_team`, etc.)
/// so a subscription receipt can never be double-dipped to mint wallet stars.
fn derive_authoritative_order_stars(
    plan: &str,
    amount_str: &str,
) -> std::result::Result<i64, String> {
    let plan_norm = plan.trim().to_ascii_lowercase();
    if let Some(rest) = plan_norm
        .strip_prefix("stars:")
        .or_else(|| plan_norm.strip_prefix("stars_"))
        .or_else(|| plan_norm.strip_prefix("wallet_stars:"))
        .or_else(|| plan_norm.strip_prefix("wallet_stars_"))
    {
        let parsed = rest
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| format!("Invalid star top-up order plan `{plan}`"))?;
        return Ok(parsed);
    }
    let is_wallet_topup_plan = matches!(
        plan_norm.as_str(),
        "stars" | "wallet_topup" | "wallet" | "credits_topup"
    ) || plan_norm.starts_with("stars_")
        || plan_norm.starts_with("wallet_topup");
    if !is_wallet_topup_plan {
        return Err(format!(
            "Order plan `{plan}` is not eligible for wallet star top-up"
        ));
    }
    // Deterministic conversion: 100 stars per 1.00 currency unit (1 star per cent).
    let trimmed = amount_str.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err("Invalid order amount for wallet star top-up".to_string());
    }
    let (whole_s, frac_s) = match trimmed.split_once('.') {
        Some((w, f)) => (w, f),
        None => (trimmed, ""),
    };
    if whole_s.is_empty()
        || !whole_s.bytes().all(|b| b.is_ascii_digit())
        || !frac_s.bytes().all(|b| b.is_ascii_digit())
        || frac_s.len() > 2
    {
        return Err("Malformed decimal order amount for wallet star top-up".to_string());
    }
    let whole = whole_s
        .parse::<i64>()
        .map_err(|_| "Order amount overflow".to_string())?;
    let frac = match frac_s.len() {
        0 => 0i64,
        1 => {
            frac_s
                .parse::<i64>()
                .map_err(|_| "Order amount overflow".to_string())?
                * 10
        }
        2 => frac_s
            .parse::<i64>()
            .map_err(|_| "Order amount overflow".to_string())?,
        _ => return Err("Malformed decimal order amount".to_string()),
    };
    let cents = whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac))
        .filter(|&v| v > 0)
        .ok_or_else(|| "Order amount must be positive".to_string())?;
    Ok(cents)
}

fn claim_verified_receipt_wallet_topup(
    db: &crate::db::ServerDatabase,
    user_id: UserId,
    receipt_ref: &str,
    requested_amount: i64,
    description: &str,
) -> gpui_telegram_core::error::Result<ReceiptTopupOutcome> {
    use gpui_telegram_core::error::TelegramError;
    use gpui_telegram_proto::contracts::{WalletBalanceDto, WalletTransactionDto};
    use rusqlite::{OptionalExtension, params};

    let now_ms = chrono::Utc::now().timestamp_millis();
    db.pool().with_transaction(|tx| {
        let canonical_order_id: Option<String> = tx.query_row(
                "SELECT order_id FROM payment_receipts WHERE order_id = ?1 OR provider_trade_no = ?1 LIMIT 1",
                params![receipt_ref],
                |r| r.get(0),
            ).optional().map_err(|e| TelegramError::Database(e.to_string()))?;

        let Some(canonical_order_id) = canonical_order_id else {
            return Ok(ReceiptTopupOutcome::Forbidden("Verified payment receipt not found".into(),));
        };

        let order_row: Option<(i64, String, String, String)> = tx.query_row(
                "SELECT user_id, status, plan, amount FROM orders WHERE order_id = ?1",
                params![&canonical_order_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ).optional().map_err(|e| TelegramError::Database(e.to_string()))?;

        let Some((order_user_id, order_status, order_plan, order_amount)) = order_row else {
            return Ok(ReceiptTopupOutcome::Forbidden("Order associated with payment receipt not found".into(),));
        };
        if order_user_id != user_id.0 as i64 {
            return Ok(ReceiptTopupOutcome::Forbidden(
                "Payment receipt does not belong to this user".into(),
            ));
        }
        if !order_status.eq_ignore_ascii_case("PAID") {
            return Ok(ReceiptTopupOutcome::Forbidden("Payment order is not in PAID status".into(),));
        }

        let authoritative_stars = match derive_authoritative_order_stars(&order_plan, &order_amount)
        { Ok(s) => s, Err(reason) => return Ok(ReceiptTopupOutcome::Forbidden(reason)), };
        if requested_amount != authoritative_stars {
            return Ok(ReceiptTopupOutcome::Forbidden(format!(
                "Requested top-up amount ({requested_amount}) does not match verified receipt entitlement ({authoritative_stars})"
            )));
        }

        let receipt_tx_id = format!("receipt:{canonical_order_id}");
        let already_claimed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM wallet_transactions WHERE tx_id = ?1)",
                params![&receipt_tx_id],
                |r| r.get(0),
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
        if already_claimed { return Ok(ReceiptTopupOutcome::AlreadyClaimed); }

        let recorded_desc = format!("{description} [receipt:{canonical_order_id}]");
        tx.execute(
            "INSERT OR IGNORE INTO wallet_balances (user_id, stars_balance, ton_nano, updated_at_ms) VALUES (?1, 0, 0, ?2)",
            params![user_id.0 as i64, now_ms],
        ).map_err(|e| TelegramError::Database(e.to_string()))?;
        tx.execute(
            "UPDATE wallet_balances SET stars_balance = stars_balance + ?1, updated_at_ms = ?2 WHERE user_id = ?3",
            params![authoritative_stars, now_ms, user_id.0 as i64],
        ).map_err(|e| TelegramError::Database(e.to_string()))?;
        tx.execute(
            "INSERT INTO wallet_transactions (tx_id, user_id, peer_user_id, kind, amount_stars, description, created_at_ms) VALUES (?1, ?2, NULL, 'topup', ?3, ?4, ?5)",
            params![&receipt_tx_id, user_id.0 as i64, authoritative_stars, &recorded_desc, now_ms],
        ).map_err(|e| TelegramError::Database(e.to_string()))?;

        let bal = tx.query_row(
                "SELECT user_id, stars_balance, ton_nano, updated_at_ms FROM wallet_balances WHERE user_id = ?1",
                params![user_id.0 as i64],
                |r| {
                    Ok(WalletBalanceDto {
                        user_id: r.get::<_, i64>(0)? as u64,
                        stars_balance: r.get(1)?,
                        ton_nano: r.get(2)?,
                        updated_at_ms: r.get(3)?,
                    })
                },
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
        let entry = WalletTransactionDto {
            tx_id: receipt_tx_id,
            peer_user_id: None,
            kind: "topup".into(),
            amount_stars: authoritative_stars,
            description: recorded_desc,
            created_at_ms: now_ms,
        };
        Ok(ReceiptTopupOutcome::Credited(bal, entry))
    })
}

pub async fn wallet_topup(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let amount = payload
        .get("amount_stars")
        .or_else(|| payload.get("amount"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if amount <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_amount",
            "Top-up amount must be positive",
        );
    }
    let desc = payload
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("Fabushi Credits Top-up");

    if crate::routes::hermes::caller_is_admin(&state, auth.user_id) {
        return match state.db.topup_wallet_stars(auth.user_id, amount, desc) {
            Ok((balance, tx)) => (
                StatusCode::OK,
                Json(json!({
                    "user_id": balance.user_id,
                    "stars_balance": balance.stars_balance,
                    "balance_stars": balance.stars_balance,
                    "ton_nano": balance.ton_nano,
                    "updated_at_ms": balance.updated_at_ms,
                    "balance": balance,
                    "transaction": tx
                })),
            )
                .into_response(),
            Err(e) => map_telegram_err(e),
        };
    }

    let receipt_ref = payload
        .get("order_id")
        .or_else(|| payload.get("orderId"))
        .or_else(|| payload.get("receipt_id"))
        .or_else(|| payload.get("receiptId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(receipt_ref) = receipt_ref else {
        return err_resp(
            StatusCode::FORBIDDEN,
            "payment_verification_required",
            "Wallet top-up requires a verified payment receipt or admin privilege",
        );
    };

    match claim_verified_receipt_wallet_topup(&state.db, auth.user_id, receipt_ref, amount, desc) {
        Ok(ReceiptTopupOutcome::Credited(balance, tx)) => (
            StatusCode::OK,
            Json(json!({
                "user_id": balance.user_id,
                "stars_balance": balance.stars_balance,
                "balance_stars": balance.stars_balance,
                "ton_nano": balance.ton_nano,
                "updated_at_ms": balance.updated_at_ms,
                "balance": balance,
                "transaction": tx
            })),
        )
            .into_response(),
        Ok(ReceiptTopupOutcome::AlreadyClaimed) => err_resp(
            StatusCode::CONFLICT,
            "receipt_already_claimed",
            "Payment receipt has already been credited to wallet",
        ),
        Ok(ReceiptTopupOutcome::Forbidden(reason)) => err_resp(
            StatusCode::FORBIDDEN,
            "payment_verification_required",
            &reason,
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn wallet_send_stars(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<StarGiftRequest>,
) -> Response {
    if !crate::routes::privacy::evaluate_privacy_rule(
        &state.db,
        UserId(req.to_user_id),
        auth.user_id,
        crate::routes::privacy::PrivacyCategory::Gifts,
    ) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "privacy_restricted",
            "Recipient's privacy settings forbid receiving gifts from this user",
        );
    }
    let desc = req
        .message
        .as_deref()
        .unwrap_or(req.gift_id.as_deref().unwrap_or("Fabushi Credits Gift"));
    match state.db.transfer_wallet_stars(
        auth.user_id,
        UserId(req.to_user_id),
        req.amount_stars,
        desc,
    ) {
        Ok((balance, tx)) => (
            StatusCode::OK,
            Json(json!({
                "user_id": balance.user_id,
                "stars_balance": balance.stars_balance,
                "balance_stars": balance.stars_balance,
                "ton_nano": balance.ton_nano,
                "updated_at_ms": balance.updated_at_ms,
                "balance": balance,
                "transaction": tx
            })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn wallet_withdraw(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let amount_stars = payload
        .get("amount_stars")
        .or_else(|| payload.get("amount"))
        .and_then(|v| v.as_i64());
    let address = payload.get("address").and_then(|v| v.as_str());
    match state
        .db
        .withdraw_wallet_stars(auth.user_id, amount_stars, address)
    {
        Ok((balance, tx)) => (
            StatusCode::OK,
            Json(json!({
                "user_id": balance.user_id,
                "stars_balance": balance.stars_balance,
                "balance_stars": balance.stars_balance,
                "ton_nano": balance.ton_nano,
                "updated_at_ms": balance.updated_at_ms,
                "balance": balance,
                "transaction": tx,
            })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

#[cfg(test)]
mod wallet_topup_security_tests {
    use super::*;
    use crate::config::ServerConfig;
    use crate::db::schema::OrderRecord;
    use crate::server::build_router_with_state;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn test_wallet_topup_requires_verified_receipt_or_admin_and_is_idempotent() {
        let dir = tempfile::Builder::new()
            .prefix("gpui_wallet_sec_")
            .tempdir()
            .expect("tempdir");
        let mut cfg = ServerConfig::default();
        cfg.database_url = format!("sqlite://{}", dir.path().join("wallet.db").display());
        cfg.media_storage_path = dir.path().join("media").to_string_lossy().into_owned();
        std::fs::create_dir_all(&cfg.media_storage_path).unwrap();

        let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
        let (alice, _sa, tok_alice) = state
            .session_manager
            .register("wallet_alice", "StrongPass#2026", "Alice", None, "dev-a")
            .expect("register alice");
        let (_bob, _sb, tok_bob) = state
            .session_manager
            .register("wallet_bob", "StrongPass#2026", "Bob", None, "dev-b")
            .expect("register bob");
        let (admin, _sadm, tok_admin) = state
            .session_manager
            .register("wallet_admin", "StrongPass#2026", "Admin", None, "dev-adm")
            .expect("register admin");

        // Persist admin user in SQLite users table with is_support = true (session_manager.register is in-memory)
        let setup_now_ms = chrono::Utc::now().timestamp_millis();
        state
            .db
            .create_user(&crate::db::schema::UserRecord {
                user_id: admin.user_id,
                username: Some("wallet_admin".into()),
                phone: None,
                first_name: "Admin".into(),
                last_name: None,
                bio: None,
                password_hash: None,
                is_bot: false,
                is_verified: false,
                is_support: true,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: setup_now_ms,
                updated_at_ms: setup_now_ms,
            })
            .expect("create admin user in sqlite");

        let app = build_router_with_state(state.clone());

        // 1. Non-positive amount MUST return 400
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"amount_stars": 0}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 2. Unverified non-admin caller without receipt MUST return 403
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"amount_stars": 500}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            state
                .db
                .get_wallet_balance(alice.user_id)
                .unwrap()
                .stars_balance,
            0
        );

        // 3. PENDING (unpaid) order MUST return 403
        let now_ms = chrono::Utc::now().timestamp_millis();
        state
            .db
            .create_order(&OrderRecord {
                order_id: "WALLET_ORD_PENDING".into(),
                user_id: alice.user_id,
                username: "wallet_alice".into(),
                plan: "monthly".into(),
                amount: "21.00".into(),
                original_amount: Some("21.00".into()),
                is_admin_order: false,
                status: "PENDING".into(),
                platform: "app".into(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 500, "order_id": "WALLET_ORD_PENDING"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 4a. Membership-only PAID order MUST be rejected (cannot double-dip membership as stars)
        state
            .db
            .create_order(&OrderRecord {
                order_id: "WALLET_ORD_MEMBERSHIP".into(),
                user_id: alice.user_id,
                username: "wallet_alice".into(),
                plan: "monthly".into(),
                amount: "21.00".into(),
                original_amount: Some("21.00".into()),
                is_admin_order: false,
                status: "PENDING".into(),
                platform: "app".into(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .unwrap();
        state
            .db
            .fulfill_order_membership("WALLET_ORD_MEMBERSHIP", Some("TRADE_MEM_1"))
            .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 500, "order_id": "WALLET_ORD_MEMBERSHIP"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            state
                .db
                .get_wallet_balance(alice.user_id)
                .unwrap()
                .stars_balance,
            0
        );

        // 4b. Verified PAID star top-up order with payment_receipts row:
        state
            .db
            .create_order(&OrderRecord {
                order_id: "WALLET_ORD_PAID".into(),
                user_id: alice.user_id,
                username: "wallet_alice".into(),
                plan: "stars:500".into(),
                amount: "5.00".into(),
                original_amount: Some("5.00".into()),
                is_admin_order: false,
                status: "PENDING".into(),
                platform: "app".into(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .unwrap();
        state
            .db
            .fulfill_order_membership("WALLET_ORD_PAID", Some("TRADE_WALLET_1"))
            .unwrap();

        // Inflated amount_stars MUST be rejected (prevents unlimited star minting)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 999999, "order_id": "WALLET_ORD_PAID"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            state
                .db
                .get_wallet_balance(alice.user_id)
                .unwrap()
                .stars_balance,
            0
        );

        // Bob cannot claim Alice's paid receipt -> 403
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_bob}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 500, "order_id": "WALLET_ORD_PAID"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Alice claims her verified paid receipt with exact matching amount -> 200 OK
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 500, "order_id": "WALLET_ORD_PAID"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            state
                .db
                .get_wallet_balance(alice.user_id)
                .unwrap()
                .stars_balance,
            500
        );

        // Second claim with same order_id OR its provider_trade_no MUST fail with 409 Conflict (no double-spend)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_alice}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 500, "receipt_id": "TRADE_WALLET_1"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            state
                .db
                .get_wallet_balance(alice.user_id)
                .unwrap()
                .stars_balance,
            500
        );

        // 5. Admin caller is permitted to top up directly -> 200 OK
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/wallet/topup")
                    .header("authorization", format!("Bearer {tok_admin}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"amount_stars": 250, "description": "Admin grant"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            state
                .db
                .get_wallet_balance(admin.user_id)
                .unwrap()
                .stars_balance,
            250
        );
    }
}
