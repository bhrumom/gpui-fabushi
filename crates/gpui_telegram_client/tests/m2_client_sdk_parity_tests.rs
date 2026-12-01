use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, Method as HttpMethod, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get};
use axum::Router;
use gpui_telegram_client::{
    AcceptSecretChatRequest, AddBotMediaPreviewRequest, AddSavedTagRequest, AdminLogEntryDto,
    AdminLogQuery, AdminLogResponse, AuthResponse, BotLocalizedInfoDto, BotMediaPreviewDto,
    BotPrivacyModeResponse, ChatBoostDto, ChatBoostsResponse, ChatDetailDto, ChatDetails,
    ChatMemberItem, ChosenInlineResultAckResponse, ChosenInlineResultReportRequest, ClientConfig,
    ClientDomainEvent, CreateGroupCallRequest, CreatePollExtendedRequest, CreateStickerInput,
    CreateStickerSetRequest, DeleteMessagesScopedRequest, DeleteMessagesScopedResponse,
    EditScheduledMessageRequest, ExtendedSendMessageRequest, ExtendedSendMessageResponse,
    ForwardMessagesRequest, GroupCallStateDto, HistoricalMessage, HttpClient, HttpClientError,
    InitSecretChatRequest, InlineBotQueryRequest, InlineBotQueryResponseDto,
    InlineBotResultItemDto, InlineKeyboardButton, InstantViewBlockDto, InstantViewPageDto,
    JoinGroupCallRequest, JoinRequestActionResponse, JoinRequestDto, LocalStore,
    MarkUnreadResponse, MemberUpdateResponse, MuteGroupCallParticipantRequest, NewTodoItemInput,
    PollVotersResponse, PublicPeerSearchHitDto, RekeySecretChatRequest,
    RestrictChatMemberRequest, RichSendMessageRequest, RotateBotTokenResponse, SavedTagDto,
    ScheduledMessageDto, SecretChatDto, ServerStatusResponse, SharedMediaItemDto,
    SharedMediaPageDto, SharedMediaQuery, StoryReplyResponse, SubmitReportRequest,
    TelegramClient, TransferBotOwnershipRequest, TransferBotOwnershipResponse,
    TransferChatOwnershipRequest, TransferChatOwnershipResponse, TranslateMessageRequest,
    TranslateMessageResponse, UnifiedSearchQuery, UnifiedSearchResponseDto,
    UpdateBotLocalizedInfoRequest, UpdateChatMemberRightsRequest, UpdateChatPermissionsRequest,
    UpdateChatSettingsExtendedRequest, UploadGifRequest, WebPagePreviewDto,
};
use gpui_telegram_core::types::{ChatId, MessageId, PeerId, UserId};
use gpui_telegram_proto::cards::{PollCard, PollOption, TodoCard, TodoItem};
use gpui_telegram_proto::contracts::StoryDto;
use gpui_telegram_proto::message::{
    AnimationItem, CallItem, ContactItem, DiceItem, HtmlWidgetItem, InlineKeyboardMarkup,
    LiveLocationItem, LocationItem, MessageContent, MessageEntity, MessageEntityType, MessageItem,
    ReplyMarkup, ServiceActionItem, StickerItem, VenueItem, VideoNoteItem, VoiceItem, WebPageItem,
};
use gpui_telegram_proto::sync::{
    GroupCallParticipantDto, PtsUpdate, SyncGetDifferenceResponse, UpdateEvent,
};
use gpui_telegram_proto::ws::WsServerFrame;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
struct CapturedReq {
    method: String,
    path: String,
    raw_query: String,
    query: HashMap<String, String>,
    auth: Option<String>,
    device_id: Option<String>,
    body: String,
}

#[derive(Clone, Default)]
struct MockState {
    captured: Arc<Mutex<Vec<CapturedReq>>>,
}

impl MockState {
    fn record(
        &self,
        method: &HttpMethod,
        uri: &OriginalUri,
        headers: &HeaderMap,
        body: &Bytes,
    ) {
        let raw_query = uri.0.query().unwrap_or("").to_string();
        let mut query = HashMap::new();
        for pair in raw_query.split('&').filter(|s| !s.is_empty()) {
            if let Some((k, v)) = pair.split_once('=') {
                query.insert(k.to_string(), v.to_string());
            } else {
                query.insert(pair.to_string(), String::new());
            }
        }
        self.captured.lock().push(CapturedReq {
            method: method.as_str().to_string(),
            path: uri.0.path().to_string(),
            raw_query,
            query,
            auth: headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            device_id: headers
                .get("x-device-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            body: String::from_utf8_lossy(body).to_string(),
        });
    }

    fn last(&self) -> CapturedReq {
        self.captured
            .lock()
            .last()
            .cloned()
            .expect("at least one captured request")
    }
}

struct SpawnedServer {
    base_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_router(app: Router) -> SpawnedServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    SpawnedServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        shutdown_tx: Some(tx),
    }
}

fn make_auth_session(user_id: u64, username: &str, token: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess_{user_id}"),
        token: token.to_string(),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    }
}

#[test]
fn test_m2_dtos_serde_roundtrip_and_backward_compat_aliases() {
    // 1. ScheduledMessageDto: dual-key real server format + schedule_repeat_period
    let sched_wire = json!({
        "scheduled_id": 42,
        "message_id": 42,
        "id": 42,
        "chat_id": 1001,
        "sender_id": 7,
        "topic_id": 3,
        "text": "Standup reminder",
        "silent": true,
        "scheduled_at_ms": 1_800_000_000_000i64,
        "send_when_online": false,
        "schedule_repeat_period": 86400,
        "status": "pending",
        "created_at_ms": 1_799_000_000_000i64,
        "updated_at_ms": 1_799_000_000_000i64
    });
    let sched: ScheduledMessageDto = serde_json::from_value(sched_wire).expect("sched");
    assert_eq!(sched.scheduled_id, 42);
    assert_eq!(sched.repeat_period_seconds, Some(86400));
    let sched_rt: ScheduledMessageDto =
        serde_json::from_str(&serde_json::to_string(&sched).unwrap()).unwrap();
    assert_eq!(sched_rt, sched);

    // 2. DeleteMessagesScopedResponse: dual-key for_everyone + revoke
    let del_resp: DeleteMessagesScopedResponse = serde_json::from_value(json!({
        "success": true,
        "chat_id": 1001,
        "deleted_ids": [10, 11],
        "for_everyone": false,
        "revoke": false,
        "pts": 55
    }))
    .expect("del_resp");
    assert!(!del_resp.for_everyone);
    assert_eq!(del_resp.deleted_ids, vec![10, 11]);

    // 3. JoinRequestDto & JoinRequestActionResponse (server approved/declined + invite_id)
    let jr: JoinRequestDto = serde_json::from_value(json!({
        "request_id": 9,
        "chat_id": 2002,
        "user_id": 88,
        "username": "charlie",
        "first_name": "Charlie",
        "invite_id": "inv_abc",
        "status": "pending",
        "created_at_ms": 1_700_000_000_000i64
    }))
    .expect("join request");
    assert_eq!(jr.invite_link.as_deref(), Some("inv_abc"));
    let jr_act: JoinRequestActionResponse = serde_json::from_value(json!({
        "approved": true,
        "status": "approved",
        "request": jr
    }))
    .expect("join approve");
    assert!(jr_act.success);
    assert_eq!(jr_act.chat_id, 2002);
    assert_eq!(jr_act.user_id, 88);

    // 4. MemberUpdateResponse (dual admin_title + custom_title) & TransferChatOwnershipResponse
    let mem_up: MemberUpdateResponse = serde_json::from_value(json!({
        "success": true,
        "role": "admin",
        "admin_rights": 1023,
        "banned_rights": 0,
        "custom_title": "Mod",
        "admin_title": "Mod"
    }))
    .expect("member update");
    assert_eq!(mem_up.admin_title.as_deref(), Some("Mod"));
    let xfer: TransferChatOwnershipResponse = serde_json::from_value(json!({
        "transferred": true,
        "chat_id": 2002,
        "previous_owner_id": 1,
        "new_owner_id": 2
    }))
    .expect("transfer");
    assert!(xfer.success);

    // 5. AdminLog, Boosts, PollVoters, SavedTags, MarkUnread, Translate
    let alog: AdminLogResponse = serde_json::from_value(json!({
        "chat_id": 2002,
        "total": 1,
        "has_more": false,
        "entries": [{
            "entry_id": 5,
            "chat_id": 2002,
            "actor_user_id": 1,
            "actor_name": "Alice",
            "action": "slowmode_changed",
            "before": { "slowmode_seconds": 0 },
            "after": { "slowmode_seconds": 30 },
            "created_at_ms": 1_700_000_000_000i64
        }]
    }))
    .expect("admin log");
    assert_eq!(alog.entries.len(), 1);
    let _entry: &AdminLogEntryDto = &alog.entries[0];

    let boosts: ChatBoostsResponse = serde_json::from_value(json!({
        "chat_id": 2002,
        "boost_count": 3,
        "level": 2,
        "next_level_boosts": 6,
        "my_boosts": 1,
        "boosts": [{
            "boost_id": "b1",
            "chat_id": 2002,
            "user_id": 1,
            "slot_id": 1,
            "multiplier": 1,
            "created_at_ms": 100,
            "expires_at_ms": 999
        }]
    }))
    .expect("boosts");
    let _b: &ChatBoostDto = &boosts.boosts[0];
    assert_eq!(boosts.boosts[0].slot, 1);

    let voters: PollVotersResponse = serde_json::from_value(json!({
        "poll_id": 77,
        "total": 1,
        "voters": [{
            "option_id": 0,
            "user_id": 5,
            "username": "bob",
            "first_name": "Bob",
            "voted_at_ms": 500
        }]
    }))
    .expect("voters");
    assert_eq!(voters.voters[0].option_id, Some(0));

    let tag: SavedTagDto = serde_json::from_value(json!({
        "tag": "⭐",
        "title": "Important",
        "count": 4,
        "message_ids": [1, 2, 3, 4]
    }))
    .expect("saved tag");
    assert_eq!(tag.emoji, "⭐");
    assert_eq!(tag.message_count, 4);

    let unread: MarkUnreadResponse = serde_json::from_value(json!({
        "chat_id": 2002,
        "marked_unread": true,
        "unread": true
    }))
    .expect("mark unread");
    assert!(unread.marked_unread);

    let tr: TranslateMessageResponse = serde_json::from_value(json!({
        "translated_text": "Bonjour",
        "text": "Bonjour",
        "from_lang": "en",
        "to_lang": "fr",
        "provider": "libretranslate"
    }))
    .expect("translate");
    assert_eq!(tr.source_lang, "en");
    assert_eq!(tr.target_lang, "fr");

    // 6. WebPagePreview, InstantView (dual kind+type, cover_image, src/alt), SharedMedia, Search
    let og: WebPagePreviewDto = serde_json::from_value(json!({
        "url": "https://example.org/post",
        "title": "Example",
        "has_instant_view": true
    }))
    .expect("og");
    assert!(og.has_instant_view);

    let iv: InstantViewPageDto = serde_json::from_value(json!({
        "url": "https://example.org/post",
        "title": "Example",
        "cover_image": "https://example.org/img.png",
        "markdown": "# Heading",
        "blocks": [
            { "kind": "heading", "type": "heading", "level": 1, "text": "Heading" },
            { "kind": "image", "type": "image", "src": "https://example.org/a.png", "alt": "A" },
            { "kind": "table", "type": "table", "rows": [["H1", "H2"], ["A", "B"]] }
        ]
    }))
    .expect("iv");
    let _blk: &InstantViewBlockDto = &iv.blocks[1];
    assert_eq!(iv.cover_image_url.as_deref(), Some("https://example.org/img.png"));
    assert_eq!(iv.blocks[1].url.as_deref(), Some("https://example.org/a.png"));
    assert_eq!(iv.blocks[1].caption.as_deref(), Some("A"));
    assert_eq!(iv.blocks[2].rows.len(), 2);

    let sm: SharedMediaPageDto = serde_json::from_value(json!({
        "chat_id": 2002,
        "type": "photos",
        "has_more": true,
        "next_before_id": 50,
        "total": 10,
        "items": [{ "chat_id": 2002, "message_id": 51, "sender_id": 1, "date_ms": 1000, "text": "pic" }]
    }))
    .expect("shared media");
    let _item: &SharedMediaItemDto = &sm.items[0];
    assert_eq!(sm.media_type, "photos");
    assert_eq!(sm.next_offset_id, Some(50));

    let search: UnifiedSearchResponseDto = serde_json::from_value(json!({
        "query": "rust",
        "total": 1,
        "hits": [],
        "results": [],
        "peers": [{ "kind": "channel", "chat_id": 99, "title": "Rust News", "username": "rustnews", "is_verified": true }]
    }))
    .expect("search");
    let _peer: &PublicPeerSearchHitDto = &search.public_peers[0];
    assert_eq!(search.public_peers[0].peer_id, 99);
}

#[test]
fn test_m2_dtos_bot_secret_groupcall_inline_13_types_and_legacy_g3_g4_compat() {
    // 1. SecretChatDto & GroupCallStateDto real server shapes
    let sc: SecretChatDto = serde_json::from_value(json!({
        "chat_id": 500,
        "initiator_user_id": 1,
        "recipient_user_id": 2,
        "state": "ready",
        "initiator_public_key_b64": "aW5pdA==",
        "recipient_public_key_b64": "cmVjcA==",
        "key_fingerprint": "0123456789abcdef",
        "rekey_generation": 2,
        "ttl_seconds": 60,
        "updated_at_ms": 1_700_000_000_000i64
    }))
    .expect("secret chat");
    assert_eq!(sc.participant_user_id, 2);
    assert_eq!(sc.rekey_epoch, 2);

    let gc: GroupCallStateDto = serde_json::from_value(json!({
        "active": true,
        "chat_id": 2002,
        "room_id": "gcall_1",
        "title": "Weekly Sync",
        "created_by": 1,
        "created_at_ms": 1_700_000_000_000i64,
        "participants": [{ "user_id": 1, "muted": false, "hand_raised": true, "screen_sharing": true, "video_enabled": true }],
        "active_speakers": [1],
        "screen_sharer": 1
    }))
    .expect("group call");
    assert_eq!(gc.creator_user_id, 1);
    assert_eq!(gc.screen_sharer, Some(1));

    // 2. Bot management dual-key real server shapes
    let rot: RotateBotTokenResponse = serde_json::from_value(json!({
        "ok": true,
        "bot_user_id": 9001,
        "bot_token": "9001:NEW_SECRET",
        "token": "9001:NEW_SECRET"
    }))
    .expect("rotate");
    assert_eq!(rot.bot_token, "9001:NEW_SECRET");

    let prev_get: BotMediaPreviewDto = serde_json::from_value(json!({
        "preview_id": "p1",
        "bot_user_id": 9001,
        "language_code": "en",
        "kind": "photo",
        "file_id": "f1",
        "is_story": false,
        "sort_order": 0,
        "created_at_ms": 100
    }))
    .expect("preview get");
    assert_eq!(prev_get.media_type, "photo");

    let prev_post: BotMediaPreviewDto = serde_json::from_value(json!({
        "ok": true,
        "preview_id": "p2",
        "bot_user_id": 9001,
        "language_code": "zh",
        "kind": "story",
        "media_type": "story",
        "file_id": "f2",
        "is_story": true,
        "sort_order": 1,
        "created_at_ms": 200
    }))
    .expect("preview post");
    assert_eq!(prev_post.media_type, "story");
    assert!(prev_post.is_story);

    let bxfer: TransferBotOwnershipResponse = serde_json::from_value(json!({
        "ok": true,
        "bot_user_id": 9001,
        "owner_user_id": 44,
        "new_owner_user_id": 44
    }))
    .expect("bot transfer");
    assert!(bxfer.success);
    assert_eq!(bxfer.new_owner_id, 44);

    let bpriv: BotPrivacyModeResponse = serde_json::from_value(json!({
        "ok": true,
        "bot_user_id": 9001,
        "can_read_all_group_messages": true,
        "privacy_mode": false
    }))
    .expect("bot privacy");
    assert!(bpriv.can_read_all_group_messages);

    // 3. InlineBotQueryResponseDto covering ALL 13 Telegram inline result types + dual results/items
    let inline_types = [
        "article", "photo", "gif", "mpeg4_gif", "video", "audio", "voice",
        "document", "location", "venue", "contact", "sticker", "game",
    ];
    let items_json: Vec<Value> = inline_types
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            json!({
                "id": format!("r_{i}"),
                "type": kind,
                "title": format!("Title {kind}"),
                "latitude": 37.7749,
                "longitude": -122.4194,
                "phone_number": "+15550001234",
                "mime_type": "application/octet-stream"
            })
        })
        .collect();
    let iq_resp: InlineBotQueryResponseDto = serde_json::from_value(json!({
        "query_id": "iq_123",
        "bot_username": "helper_bot",
        "total": 13,
        "results": items_json,
        "items": items_json,
        "next_offset": "13",
        "cache_time": 60,
        "is_personal": true
    }))
    .expect("inline query 13 types");
    assert_eq!(iq_resp.results.len(), 13);
    let loc_item: &InlineBotResultItemDto = &iq_resp.results[8];
    assert_eq!(loc_item.result_type, "location");
    assert_eq!(loc_item.extra.get("latitude").and_then(|v| v.as_f64()), Some(37.7749));
    let contact_item = &iq_resp.results[10];
    assert_eq!(
        contact_item.extra.get("phone_number").and_then(|v| v.as_str()),
        Some("+15550001234")
    );

    // 4. G3 & G4 backward compatibility: legacy minimal JSON AND full M2 enriched JSON
    let legacy_msg: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 1,
        "sender_id": 2,
        "text": "legacy"
    }))
    .expect("legacy HistoricalMessage");
    assert_eq!(legacy_msg.grouped_id, None);
    assert!(!legacy_msg.media_spoiler);

    let m2_msg: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 2,
        "sender_id": 3,
        "text": "album item",
        "grouped_id": 999,
        "media_spoiler": true,
        "invert_caption": true,
        "reply_markup": { "type": "InlineKeyboard", "data": { "inline_keyboard": [[{ "text": "Go", "callback_data": "go" }]] } },
        "inline_keyboard": [[{ "text": "Go", "callback_data": "go" }]],
        "entities": [{ "offset": 0, "length": 5, "entity_type": { "type": "Bold" } }],
        "topic_id": 12,
        "edit_date_ms": 1_700_000_005_000i64,
        "forward_from_chat_id": 50,
        "forward_from_msg_id": 60,
        "via_bot_id": 9001,
        "views": 1234,
        "post_author": "Editor"
    }))
    .expect("m2 HistoricalMessage");
    assert_eq!(m2_msg.grouped_id, Some(999));
    assert!(m2_msg.media_spoiler && m2_msg.invert_caption);
    assert_eq!(m2_msg.topic_id, Some(12));
    assert_eq!(m2_msg.via_bot_id, Some(9001));
    assert_eq!(m2_msg.views, Some(1234));
    assert_eq!(m2_msg.post_author.as_deref(), Some("Editor"));
    assert_eq!(m2_msg.entities.len(), 1);
    assert!(m2_msg.reply_markup.is_some());

    let legacy_chat: ChatDetails = serde_json::from_value(json!({
        "chat_id": 10, "title": "Legacy", "chat_type": 2, "creator_id": 1, "is_forum": false
    }))
    .expect("legacy ChatDetails");
    assert_eq!(legacy_chat.slowmode_seconds, 0);

    let m2_chat: ChatDetails = serde_json::from_value(json!({
        "chat_id": 10, "title": "M2", "chat_type": 2, "creator_id": 1, "is_forum": true,
        "slowmode_seconds": 30, "linked_chat_id": 20, "no_forwards": true,
        "default_banned_rights": 7, "join_to_send": true, "join_by_request": true,
        "boost_level": 3, "boost_count": 12, "marked_unread": true
    }))
    .expect("m2 ChatDetails");
    assert_eq!(m2_chat.slowmode_seconds, 30);
    assert_eq!(m2_chat.linked_chat_id, Some(20));
    assert!(m2_chat.no_forwards && m2_chat.marked_unread);

    let legacy_member: ChatMemberItem = serde_json::from_value(json!({
        "user_id": 5, "role": "member"
    }))
    .expect("legacy ChatMemberItem");
    assert_eq!(legacy_member.banned_rights, 0);

    let m2_member: ChatMemberItem = serde_json::from_value(json!({
        "user_id": 5, "role": "restricted", "banned_rights": 15,
        "until_date_ms": 1_900_000_000_000i64, "custom_title": "Helper"
    }))
    .expect("m2 ChatMemberItem");
    assert_eq!(m2_member.banned_rights, 15);
    assert_eq!(m2_member.until_date_ms, Some(1_900_000_000_000));

    let legacy_status: ServerStatusResponse = serde_json::from_value(json!({
        "server": "gpui_telegram_server", "status": "healthy", "version": "2.1.20"
    }))
    .expect("legacy status");
    assert!(!legacy_status.turn_enabled);

    let m2_status: ServerStatusResponse = serde_json::from_value(json!({
        "server": "gpui_telegram_server", "status": "healthy", "version": "2.2.0",
        "public_base_url": "https://connect.ombhrum.com",
        "bot_api_base": "https://connect.ombhrum.com/bot",
        "turn_enabled": true, "max_upload_bytes": 52428800,
        "auth_methods": ["password", "passkey"], "capabilities": ["bot_ws"]
    }))
    .expect("m2 status");
    assert!(m2_status.turn_enabled);
    assert_eq!(m2_status.max_upload_bytes, Some(52_428_800));
}

async fn m2_mock_handler(
    State(state): State<MockState>,
    method: HttpMethod,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    state.record(&method, &uri, &headers, &body);
    let path = uri.0.path();
    let sample_todo = TodoCard::new(
        "todo_1",
        "Release Checklist",
        vec![TodoItem::new("item_1", "Ship M2").with_completed(true, Some(1000))],
    );
    let sample_poll = PollCard::new(
        "77",
        "Favorite language?",
        vec![PollOption::new(0, "Rust"), PollOption::new(1, "Go")],
        false,
    );

    match (method.as_str(), path) {
        ("GET", "/api/v1/chats/100/scheduled") => (
            StatusCode::OK,
            Json(json!({
                "chat_id": 100,
                "scheduled": [{
                    "scheduled_id": 501,
                    "message_id": 501,
                    "id": 501,
                    "chat_id": 100,
                    "sender_id": 7,
                    "text": "Later",
                    "scheduled_at_ms": 1_800_000_000_000i64,
                    "status": "pending"
                }]
            })),
        )
            .into_response(),
        ("PUT", "/api/v1/chats/100/scheduled/501") => (
            StatusCode::OK,
            Json(json!({
                "scheduled_id": 501,
                "chat_id": 100,
                "sender_id": 7,
                "text": "Updated",
                "scheduled_at_ms": 1_800_000_060_000i64,
                "schedule_repeat_period": 3600,
                "status": "pending"
            })),
        )
            .into_response(),
        ("DELETE", "/api/v1/chats/100/scheduled/501") => StatusCode::OK.into_response(),
        ("POST", "/api/v1/chats/100/scheduled/501/send-now") => (
            StatusCode::OK,
            Json(json!({ "sent": true, "chat_id": 100, "scheduled_id": 501, "message_id": 900, "pts": 20 })),
        )
            .into_response(),
        ("POST", "/api/v1/messages/delete") => (
            StatusCode::OK,
            Json(json!({ "success": true, "chat_id": 100, "deleted_ids": [11, 12], "for_everyone": false, "revoke": false, "pts": 21 })),
        )
            .into_response(),
        ("GET", "/api/v1/chats/100/join-requests") => (
            StatusCode::OK,
            Json(json!({ "join_requests": [{ "request_id": 1, "chat_id": 100, "user_id": 55, "first_name": "Dave", "status": "pending", "created_at_ms": 100 }] })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/join-requests/55/approve") => (
            StatusCode::OK,
            Json(json!({ "approved": true, "status": "approved" })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/join-requests/56/decline") => (
            StatusCode::OK,
            Json(json!({ "declined": true, "status": "declined" })),
        )
            .into_response(),
        ("PUT", "/api/v1/chats/100/permissions") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "default_banned_rights": 12 })),
        )
            .into_response(),
        ("PUT", "/api/v1/chats/100/members/55") => {
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "role": v.get("role").and_then(|x| x.as_str()).unwrap_or("member"),
                    "admin_rights": v.get("admin_rights").and_then(|x| x.as_u64()).unwrap_or(0),
                    "banned_rights": v.get("banned_rights").and_then(|x| x.as_u64()).unwrap_or(0),
                    "admin_title": v.get("admin_title"),
                    "custom_title": v.get("admin_title"),
                    "until_date_ms": v.get("until_date_ms")
                })),
            )
                .into_response()
        }
        ("PUT", "/api/v1/chats/100") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "title": "Updated", "is_forum": true, "slowmode_seconds": 30, "linked_chat_id": 101, "no_forwards": true, "default_banned_rights": 3 })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/transfer-ownership") => (
            StatusCode::OK,
            Json(json!({ "transferred": true, "chat_id": 100, "previous_owner_id": 7, "new_owner_id": 55 })),
        )
            .into_response(),
        ("GET", "/api/v1/chats/100/messages/900/comments") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "message_id": 900, "discussion_chat_id": 101, "discussion_message_id": 3, "comments": [{ "message_id": 4, "sender_id": 8, "text": "Nice!" }], "total": 1 })),
        )
            .into_response(),
        ("GET", "/api/v1/chats/100/admin-log") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "total": 1, "has_more": false, "entries": [{ "entry_id": 1, "chat_id": 100, "actor_user_id": 7, "action": "slowmode_changed", "created_at_ms": 100 }] })),
        )
            .into_response(),
        ("GET", "/api/v1/chats/100/boosts") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "level": 1, "boost_count": 2, "next_level_boosts": 3, "boosts": [{ "boost_id": "b1", "chat_id": 100, "user_id": 7, "slot_id": 1, "created_at_ms": 10, "expires_at_ms": 99 }] })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/boosts") => (
            StatusCode::CREATED,
            Json(json!({ "boost_id": "b2", "chat_id": 100, "user_id": 7, "slot_id": 2, "level": 2, "boost_count": 3, "next_level_boosts": 6, "expires_at_ms": 999 })),
        )
            .into_response(),
        ("POST", "/api/v1/messages/send") => (
            StatusCode::OK,
            Json(json!({ "message_id": 901, "pts": 22, "pts_count": 1, "duplicate": false, "date_ms": 1000, "sender_id": 7, "chat_id": 100, "text": "Album", "status": "sent", "grouped_id": 777, "media_spoiler": true, "invert_caption": true, "ttl_seconds": 60 })),
        )
            .into_response(),
        ("POST", "/api/v1/messages/forward") => (
            StatusCode::OK,
            Json(json!({ "messages": [{ "message_id": 902, "pts": 23, "chat_id": 200, "sender_id": 7, "text": "Fwd", "status": "sent" }] })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/messages/901/todo/toggle")
        | ("POST", "/api/v1/chats/100/messages/901/todo/append") => (
            StatusCode::OK,
            Json(json!({ "success": true, "pts": 24, "todo": sample_todo })),
        )
            .into_response(),
        ("GET", "/api/v1/polls/77/voters") => (
            StatusCode::OK,
            Json(json!({ "poll_id": 77, "total": 1, "voters": [{ "option_id": 0, "user_id": 55, "first_name": "Dave", "voted_at_ms": 500 }] })),
        )
            .into_response(),
        ("POST", "/api/v1/polls/77/vote") => (
            StatusCode::OK,
            Json(json!({ "success": true, "pts": 25, "poll": sample_poll })),
        )
            .into_response(),
        ("POST", "/api/v1/chats/100/polls") => (
            StatusCode::CREATED,
            Json(json!({ "success": true, "chat_id": 100, "message_id": 903, "pts": 26, "poll": sample_poll })),
        )
            .into_response(),
        _ => m2_mock_handler_part2(method.as_str(), path),
    }
}

fn m2_mock_handler_part2(method: &str, path: &str) -> Response {
    match (method, path) {
        ("GET", "/api/v1/saved/tags") => (
            StatusCode::OK,
            Json(json!({ "tags": [{ "tag": "🔥", "title": "Hot", "count": 2, "message_ids": [1, 2] }] })),
        )
            .into_response(),
        ("POST", "/api/v1/saved/tags") => (
            StatusCode::CREATED,
            Json(json!({ "saved": true, "chat_id": 100, "message_id": 1, "tag": "🔥", "title": "Hot" })),
        )
            .into_response(),
        ("DELETE", p) if p.starts_with("/api/v1/saved/tags/") => StatusCode::OK.into_response(),
        ("POST", "/api/v1/chats/100/mark-unread") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "marked_unread": true, "unread": true })),
        )
            .into_response(),
        ("POST", "/api/v1/reports") => (
            StatusCode::CREATED,
            Json(json!({ "report_id": "rep_1", "status": "open", "created_at_ms": 100 })),
        )
            .into_response(),
        ("POST", "/api/v1/messages/translate") => (
            StatusCode::OK,
            Json(json!({ "translated_text": "Hola", "text": "Hola", "from_lang": "en", "to_lang": "es", "provider": "libretranslate" })),
        )
            .into_response(),
        ("POST", "/api/v1/media/webpage-preview") => (
            StatusCode::OK,
            Json(json!({ "url": "https://example.org/a", "title": "Example A", "has_instant_view": true })),
        )
            .into_response(),
        ("GET", "/api/v1/iv/fetch") => (
            StatusCode::OK,
            Json(json!({ "url": "https://example.org/a", "title": "Example A", "cover_image": "https://example.org/c.png", "blocks": [{ "kind": "paragraph", "type": "paragraph", "text": "Body" }], "markdown": "Body" })),
        )
            .into_response(),
        ("POST", "/api/v1/stickers/sets") => (
            StatusCode::CREATED,
            Json(json!({ "set_id": "pack_1", "short_name": "rust_pack", "title": "Rust Pack", "count": 1, "is_installed": true, "stickers": [] })),
        )
            .into_response(),
        ("POST", "/api/v1/stickers/sets/pack_1/install") => (
            StatusCode::OK,
            Json(json!({ "set_id": "pack_1", "installed": true, "success": true })),
        )
            .into_response(),
        ("POST", "/api/v1/gifs") => (
            StatusCode::CREATED,
            Json(json!({ "id": "gif_1", "title": "Wave", "file_id": "f_gif_1", "url": "/api/v1/media/f_gif_1", "preview_url": "/api/v1/media/f_gif_1", "width": 320, "height": 240, "mime_type": "video/mp4" })),
        )
            .into_response(),
        ("GET", "/api/v1/chats/100/shared_media") => (
            StatusCode::OK,
            Json(json!({ "chat_id": 100, "type": "photos", "has_more": true, "next_before_id": 40, "total": 5, "items": [{ "chat_id": 100, "message_id": 41, "sender_id": 7, "date_ms": 1000, "media_type": "photos" }] })),
        )
            .into_response(),
        ("GET", "/api/v1/search/messages") => (
            StatusCode::OK,
            Json(json!({ "query": "#rust", "total": 1, "hits": [], "results": [], "peers": [{ "kind": "bot", "user_id": 9001, "username": "helper_bot", "first_name": "Helper", "is_bot": true }] })),
        )
            .into_response(),
        ("POST", "/api/v1/stories/story_1/reply") => (
            StatusCode::CREATED,
            Json(json!({ "story_id": "story_1", "chat_id": 100, "message_id": 910, "pts": 30 })),
        )
            .into_response(),
        ("POST", "/api/v1/secret-chats/init")
        | ("POST", "/api/v1/secret-chats/accept")
        | ("POST", "/api/v1/secret-chats/rekey")
        | ("POST", "/api/v1/secret-chats/destroy")
        | ("GET", "/api/v1/secret-chats/500") => {
            let st = match path {
                "/api/v1/secret-chats/init" => "requested",
                "/api/v1/secret-chats/accept" => "ready",
                "/api/v1/secret-chats/rekey" => "rekeyed",
                "/api/v1/secret-chats/destroy" => "destroyed",
                _ => "ready",
            };
            (
                StatusCode::OK,
                Json(json!({ "chat_id": 500, "initiator_user_id": 7, "recipient_user_id": 8, "state": st, "key_fingerprint": "deadbeef", "rekey_generation": 2, "ttl_seconds": 30, "updated_at_ms": 100 })),
            )
                .into_response()
        }
        ("POST", "/api/v1/calls/group/create")
        | ("POST", "/api/v1/calls/group/join")
        | ("POST", "/api/v1/calls/group/leave")
        | ("POST", "/api/v1/calls/group/mute")
        | ("POST", "/api/v1/calls/group/raise-hand")
        | ("POST", "/api/v1/calls/group/screen-share")
        | ("GET", "/api/v1/calls/group/100") => (
            StatusCode::OK,
            Json(json!({ "active": path != "/api/v1/calls/group/leave", "chat_id": 100, "room_id": "gcall_100", "created_by": 7, "created_at_ms": 100, "participants": [], "active_speakers": [7], "screen_sharer": 7 })),
        )
            .into_response(),
        ("GET", "/api/v1/calls/group/999999") => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "group_call_not_found", "message": "No active group call" })),
        )
            .into_response(),
        ("POST", "/api/v1/bots/9001/rotate-token") => (
            StatusCode::OK,
            Json(json!({ "ok": true, "bot_user_id": 9001, "bot_token": "9001:ROTATED", "token": "9001:ROTATED" })),
        )
            .into_response(),
        ("GET", "/api/v1/bots/9001/localized-info") => (
            StatusCode::OK,
            Json(json!({ "bot_user_id": 9001, "entries": [{ "bot_user_id": 9001, "language_code": "zh", "name": "助手", "updated_at_ms": 100 }] })),
        )
            .into_response(),
        ("PUT", "/api/v1/bots/9001/localized-info") => (
            StatusCode::OK,
            Json(json!({ "ok": true, "bot_user_id": 9001, "language_code": "zh", "name": "新助手", "updated_at_ms": 200 })),
        )
            .into_response(),
        ("GET", "/api/v1/bots/9001/media-previews") => (
            StatusCode::OK,
            Json(json!({ "bot_user_id": 9001, "previews": [{ "preview_id": "pv_1", "bot_user_id": 9001, "language_code": "en", "kind": "photo", "file_id": "f1", "created_at_ms": 100 }] })),
        )
            .into_response(),
        ("POST", "/api/v1/bots/9001/media-previews") => (
            StatusCode::CREATED,
            Json(json!({ "ok": true, "preview_id": "pv_2", "bot_user_id": 9001, "language_code": "en", "kind": "video", "media_type": "video", "file_id": "f2", "created_at_ms": 100 })),
        )
            .into_response(),
        ("DELETE", "/api/v1/bots/9001/media-previews/pv_2") => StatusCode::OK.into_response(),
        ("POST", "/api/v1/bots/9001/transfer-ownership") => (
            StatusCode::OK,
            Json(json!({ "ok": true, "bot_user_id": 9001, "owner_user_id": 55, "new_owner_user_id": 55 })),
        )
            .into_response(),
        ("PUT", "/api/v1/bots/9001/privacy-mode") => (
            StatusCode::OK,
            Json(json!({ "ok": true, "bot_user_id": 9001, "can_read_all_group_messages": true, "privacy_mode": false })),
        )
            .into_response(),
        ("GET", "/api/v1/bots/inline-query") => (
            StatusCode::OK,
            Json(json!({ "query_id": "iq_9", "bot_username": "helper_bot", "total": 1, "results": [{ "id": "r1", "type": "article", "title": "Doc" }], "items": [{ "id": "r1", "type": "article", "title": "Doc" }], "is_personal": true })),
        )
            .into_response(),
        ("POST", "/api/v1/bots/inline-query/chosen") => (
            StatusCode::OK,
            Json(json!({ "ok": true })),
        )
            .into_response(),
        ("POST", "/api/v1/bots/400/rotate-token") => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error_code": 400, "description": "Bad Request: bot token invalid" })),
        )
            .into_response(),
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "unhandled_mock_route", "message": format!("{method} {path}") })),
        )
            .into_response(),
    }
}

#[tokio::test]
async fn test_m2_http_client_im_core_routes_and_g1_g7() {
    let state = MockState::default();
    let app = Router::new()
        .fallback(any(m2_mock_handler))
        .with_state(state.clone());
    let srv = spawn_router(app).await;
    let http = HttpClient::new(srv.base_url.clone());
    let tok = "tok_alice";

    // A. Scheduled messages (1-4)
    let sched_list = http.list_scheduled_messages(tok, 100).await.unwrap();
    assert_eq!(sched_list[0].scheduled_id, 501);
    let last = state.last();
    assert_eq!(last.method, "GET");
    assert_eq!(last.path, "/api/v1/chats/100/scheduled");
    assert_eq!(last.auth.as_deref(), Some("Bearer tok_alice"));
    assert!(last.device_id.is_some());

    let edited_sched = http
        .edit_scheduled_message(
            tok,
            100,
            501,
            &EditScheduledMessageRequest {
                text: Some("Updated".into()),
                schedule_repeat_period: Some(3600),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited_sched.repeat_period_seconds, Some(3600));
    assert_eq!(state.last().method, "PUT");

    http.delete_scheduled_message(tok, 100, 501).await.unwrap();
    assert_eq!(state.last().method, "DELETE");

    let sent_now: ExtendedSendMessageResponse = http.send_scheduled_now(tok, 100, 501).await.unwrap();
    assert_eq!(sent_now.message_id, 900);
    assert_eq!(state.last().path, "/api/v1/chats/100/scheduled/501/send-now");

    // B. Scoped deletion (5)
    let del_res = http
        .delete_messages_scoped(tok, &DeleteMessagesScopedRequest::new(100, vec![11, 12], false))
        .await
        .unwrap();
    assert!(!del_res.for_everyone);
    assert!(state.last().body.contains("\"for_everyone\":false"));
    assert!(state.last().body.contains("\"revoke\":false"));

    // C. Join requests (6-8)
    let reqs = http.list_join_requests(tok, 100, Some("pending")).await.unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(state.last().query.get("status").map(String::as_str), Some("pending"));

    let app_res = http.approve_join_request(tok, 100, 55).await.unwrap();
    assert!(app_res.success);
    assert_eq!(app_res.chat_id, 100);
    assert_eq!(app_res.user_id, 55);

    let dec_res = http.decline_join_request(tok, 100, 56).await.unwrap();
    assert!(dec_res.success);
    assert_eq!(dec_res.status, "declined");

    // D. Permissions, restrictions, member rights, settings, ownership, comments (9-13 + comments)
    let perm = http
        .update_chat_permissions(tok, 100, &UpdateChatPermissionsRequest::from_mask(12))
        .await
        .unwrap();
    assert_eq!(perm.default_banned_rights, 12);
    assert_eq!(state.last().method, "PUT");

    let restr = http
        .restrict_chat_member(
            tok,
            100,
            55,
            &RestrictChatMemberRequest {
                role: Some("restricted".into()),
                banned_rights: 7,
                until_date_ms: Some(1_900_000_000_000),
            },
        )
        .await
        .unwrap();
    assert_eq!(restr.banned_rights, 7);
    assert_eq!(restr.chat_id, 100);
    assert_eq!(restr.user_id, 55);

    let rights = http
        .update_chat_member_rights(
            tok,
            100,
            55,
            &UpdateChatMemberRightsRequest {
                role: "admin".into(),
                admin_rights: 0x3FF,
                admin_title: Some("Lead".into()),
                is_anonymous: Some(false),
            },
        )
        .await
        .unwrap();
    assert_eq!(rights.admin_rights, 0x3FF);
    assert_eq!(rights.admin_title.as_deref(), Some("Lead"));

    let settings = http
        .update_chat_settings_extended(
            tok,
            100,
            &UpdateChatSettingsExtendedRequest {
                title: Some("Updated".into()),
                slowmode_seconds: Some(30),
                linked_chat_id: Some(101),
                no_forwards: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(settings.slowmode_seconds, 30);
    assert!(settings.no_forwards);

    let xfer = http
        .transfer_chat_ownership(
            tok,
            100,
            &TransferChatOwnershipRequest {
                new_owner_user_id: 55,
                password: Some("2fa_pass".into()),
            },
        )
        .await
        .unwrap();
    assert!(xfer.success);
    assert_eq!(xfer.new_owner_id, 55);

    let comments = http.get_channel_post_comments(tok, 100, 900, Some(25)).await.unwrap();
    assert_eq!(comments.total, 1);
    assert_eq!(state.last().query.get("limit").map(String::as_str), Some("25"));

    // E. Admin log & boosts (14-16)
    let alog = http
        .get_chat_admin_log(
            tok,
            100,
            &AdminLogQuery {
                q: Some("slow mode".into()),
                admin_id: Some(7),
                action: Some("slowmode_changed".into()),
                limit: Some(20),
                before_id: Some(50),
            },
        )
        .await
        .unwrap();
    assert_eq!(alog.entries.len(), 1);
    let last_alog = state.last();
    assert_eq!(last_alog.query.get("q").map(String::as_str), Some("slow%20mode"));
    assert_eq!(last_alog.query.get("admin_id").map(String::as_str), Some("7"));
    assert_eq!(last_alog.query.get("action").map(String::as_str), Some("slowmode_changed"));
    assert_eq!(last_alog.query.get("before_id").map(String::as_str), Some("50"));

    let boosts = http.get_chat_boosts(tok, 100).await.unwrap();
    assert_eq!(boosts.boost_count, 2);
    let boosted = http.boost_chat(tok, 100, 2).await.unwrap();
    assert_eq!(boosted.boost_count, 3);
    assert!(state.last().body.contains("\"slot_id\":2"));

    // F. Extended send, forward, todo, polls, saved tags, unread, reports, translate (17-29)
    let ext_send = http
        .send_message_extended(
            tok,
            &ExtendedSendMessageRequest {
                chat_id: 100,
                text: Some("Album".into()),
                grouped_id: Some(777),
                media_spoiler: true,
                invert_caption: true,
                ttl_seconds: Some(60),
                reply_markup: Some(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
                    inline_keyboard: vec![vec![InlineKeyboardButton::callback("Ok", "ok")]],
                })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ext_send.grouped_id, Some(777));
    assert!(state.last().body.contains("\"media_spoiler\":true"));
    assert!(state.last().body.contains("\"invert_caption\":true"));

    let fwds = http
        .forward_messages(
            tok,
            &ForwardMessagesRequest {
                from_chat_id: 100,
                to_chat_id: 200,
                message_ids: vec![901],
                drop_author: true,
                drop_captions: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fwds.len(), 1);
    assert!(state.last().body.contains("\"drop_author\":true"));
    assert!(state.last().body.contains("\"drop_captions\":true"));

    let todo_t = http.toggle_todo_item(tok, 100, 901, "item_1", true).await.unwrap();
    assert_eq!(todo_t.chat_id, 100);
    assert_eq!(todo_t.message_id, 901);

    let todo_a = http
        .append_todo_items(tok, 100, 901, &[NewTodoItemInput { id: None, title: "Verify".into(), assignee: None }])
        .await
        .unwrap();
    assert_eq!(todo_a.todo.title, "Release Checklist");

    let voters = http.get_poll_voters(tok, 77, Some(0), Some(10), Some(5)).await.unwrap();
    assert_eq!(voters.total, 1);
    assert_eq!(state.last().query.get("option_id").map(String::as_str), Some("0"));
    assert_eq!(state.last().query.get("offset").map(String::as_str), Some("5"));

    let retract = http.retract_poll_vote(tok, 77).await.unwrap();
    assert!(retract.success);
    assert!(state.last().body.contains("\"option_ids\":[]"));

    let poll_ext = http
        .create_poll_extended(
            tok,
            100,
            &CreatePollExtendedRequest {
                question: "Favorite?".into(),
                options: vec!["Rust".into(), "Go".into()],
                is_anonymous: false,
                multiple_choice: true,
                shuffle_options: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(poll_ext.message_id, 903);

    // G1 fixed route/body for install_sticker_set & G7 Bot API description error extraction
    http.install_sticker_set(tok, "pack_1", true).await.unwrap();
    let g1_req = state.last();
    assert_eq!(g1_req.path, "/api/v1/stickers/sets/pack_1/install");
    assert!(g1_req.body.contains("\"install\":true"));
    assert!(g1_req.body.contains("\"installed\":true"));

    let bot_err = http.rotate_bot_token(tok, 400).await.unwrap_err();
    match bot_err {
        HttpClientError::Api { status, message } => {
            assert_eq!(status, 400);
            assert_eq!(message, "Bad Request: bot token invalid");
        }
        other => panic!("expected Api error with Bot API description, got {other:?}"),
    }
}

#[tokio::test]
async fn test_m2_http_client_social_calls_secret_bots_inline_and_ws_url() {
    let state = MockState::default();
    let app = Router::new()
        .fallback(any(m2_mock_handler))
        .with_state(state.clone());
    let srv = spawn_router(app).await;
    let http = HttpClient::new(srv.base_url.clone());
    let tok = "tok_alice";

    // Saved tags, mark unread, reports, translate (24-29)
    let tags = http.list_saved_tags(tok).await.unwrap();
    assert_eq!(tags[0].emoji, "🔥");

    let added_tag = http
        .add_saved_tag(
            tok,
            &AddSavedTagRequest {
                emoji: "🔥".into(),
                title: Some("Hot".into()),
                message_id: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(added_tag.emoji, "🔥");

    http.delete_saved_tag(tok, "🔥", Some(1)).await.unwrap();
    assert_eq!(state.last().method, "DELETE");
    assert_eq!(state.last().query.get("message_id").map(String::as_str), Some("1"));

    let unread = http.mark_chat_unread(tok, 100, true).await.unwrap();
    assert!(unread.marked_unread);

    let rep = http
        .submit_report(
            tok,
            &SubmitReportRequest {
                target_type: "message".into(),
                chat_id: Some(100),
                message_id: Some(901),
                reason: "spam".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rep.report_id, "rep_1");

    let tr = http
        .translate_message(
            tok,
            &TranslateMessageRequest {
                text: Some("Hello".into()),
                target_lang: "es".into(),
                source_lang: Some("en".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(tr.translated_text, "Hola");
    assert_eq!(tr.target_lang, "es");

    // G. OpenGraph, Instant View, Stickers/GIFs, Shared Media, Unified Search (30-35)
    let og = http.fetch_webpage_preview(tok, "https://example.org/a?x=1").await.unwrap();
    assert!(og.has_instant_view);

    let iv = http.fetch_instant_view(tok, "https://example.org/a?x=1&y=2").await.unwrap();
    assert_eq!(iv.blocks.len(), 1);
    assert!(state.last().raw_query.contains("url=https%3A%2F%2Fexample.org%2Fa%3Fx%3D1%26y%3D2"));

    let sset = http
        .create_sticker_set(
            tok,
            &CreateStickerSetRequest {
                short_name: "rust_pack".into(),
                title: "Rust Pack".into(),
                stickers: vec![CreateStickerInput {
                    emoji: "🦀".into(),
                    file_id: "f_stk_1".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(sset.set_id, "pack_1");

    let gif = http
        .upload_gif(
            tok,
            &UploadGifRequest {
                file_id: "f_gif_1".into(),
                title: Some("Wave".into()),
                tags: vec!["hello".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(gif.file_id, "f_gif_1");

    let sm = http
        .list_shared_media(
            tok,
            100,
            &SharedMediaQuery {
                media_type: "photos".into(),
                limit: Some(15),
                offset_id: Some(50),
                topic_id: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(sm.next_offset_id, Some(40));
    let last_sm = state.last();
    assert_eq!(last_sm.query.get("media_type").map(String::as_str), Some("photos"));
    assert_eq!(last_sm.query.get("offset_id").map(String::as_str), Some("50"));
    assert_eq!(last_sm.query.get("topic_id").map(String::as_str), Some("2"));

    let sres = http
        .search_unified_extended(
            tok,
            &UnifiedSearchQuery {
                q: "".into(),
                category: Some("all".into()),
                chat_id: Some(100),
                sender_id: Some(7),
                from_date: Some(1_700_000_000_000),
                to_date: Some(1_800_000_000_000),
                media_type: Some("photo".into()),
                hashtag: Some("#rust".into()),
                include_public: true,
                limit: Some(25),
            },
        )
        .await
        .unwrap();
    assert_eq!(sres.public_peers[0].peer_id, 9001);
    let last_sr = state.last();
    assert_eq!(last_sr.query.get("q").map(String::as_str), Some("%23rust"));
    assert_eq!(last_sr.query.get("hashtag").map(String::as_str), Some("%23rust"));
    assert_eq!(last_sr.query.get("sender_id").map(String::as_str), Some("7"));
    assert_eq!(last_sr.query.get("include_public").map(String::as_str), Some("true"));

    // H. Story reply, Secret chats, Group calls SFU (36-47 + get_secret_chat)
    let sr: StoryReplyResponse = http.reply_to_story(tok, "story_1", "Awesome!").await.unwrap();
    assert_eq!(sr.message_id, 910);

    let sc1 = http
        .init_secret_chat(tok, &InitSecretChatRequest { peer_user_id: 8, dh_public_key_b64: "aW5pdA==".into(), ttl_seconds: Some(30) })
        .await
        .unwrap();
    assert_eq!(sc1.state, "requested");
    let sc2 = http
        .accept_secret_chat(tok, &AcceptSecretChatRequest { chat_id: 500, dh_public_key_b64: "cmVjcA==".into(), key_fingerprint: None })
        .await
        .unwrap();
    assert_eq!(sc2.state, "ready");
    let sc3 = http
        .rekey_secret_chat(tok, &RekeySecretChatRequest { chat_id: 500, new_dh_public_key_b64: "bmV3".into(), key_fingerprint: None })
        .await
        .unwrap();
    assert_eq!(sc3.state, "rekeyed");
    let sc_get = http.get_secret_chat(tok, 500).await.unwrap();
    assert_eq!(sc_get.chat_id, 500);
    let sc4 = http.destroy_secret_chat(tok, 500).await.unwrap();
    assert_eq!(sc4.state, "destroyed");

    let gc = http
        .create_group_call(tok, &CreateGroupCallRequest { chat_id: 100, title: Some("Standup".into()), join_muted: true })
        .await
        .unwrap();
    assert!(gc.active);
    assert!(state.last().body.contains("\"muted\":true"));
    let _ = http.join_group_call(tok, &JoinGroupCallRequest { chat_id: 100, muted: false, video_enabled: true, sdp_offer: None }).await.unwrap();
    let _ = http.mute_group_call_participant(tok, &MuteGroupCallParticipantRequest { chat_id: 100, target_user_id: Some(8), muted: true }).await.unwrap();
    let _ = http.raise_hand_group_call(tok, 100, true).await.unwrap();
    let _ = http.screen_share_group_call(tok, 100, true).await.unwrap();
    assert!(http.get_group_call(tok, 100).await.unwrap().is_some());
    assert!(http.get_group_call(tok, 999_999).await.unwrap().is_none());
    let left_gc = http.leave_group_call(tok, 100).await.unwrap();
    assert!(!left_gc.active);

    // I. Bot management & Inline Query (48-57) + bot_ws_url
    let rot = http.rotate_bot_token(tok, 9001).await.unwrap();
    assert_eq!(rot.bot_token, "9001:ROTATED");

    let locs: Vec<BotLocalizedInfoDto> = http.get_bot_localized_info(tok, 9001, Some("zh")).await.unwrap();
    assert_eq!(locs[0].language_code, "zh");
    assert_eq!(state.last().query.get("language_code").map(String::as_str), Some("zh"));

    let upd_loc = http
        .update_bot_localized_info(
            tok,
            9001,
            &UpdateBotLocalizedInfoRequest {
                language_code: "zh".into(),
                name: Some("新助手".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(upd_loc.name.as_deref(), Some("新助手"));

    let pvs = http.list_bot_media_previews(tok, 9001, Some("en")).await.unwrap();
    assert_eq!(pvs[0].media_type, "photo");

    let added_pv = http
        .add_bot_media_preview(
            tok,
            9001,
            &AddBotMediaPreviewRequest {
                language_code: Some("en".into()),
                media_type: "video".into(),
                file_id: "f2".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(added_pv.preview_id, "pv_2");
    http.delete_bot_media_preview(tok, 9001, "pv_2").await.unwrap();

    let bx = http
        .transfer_bot_ownership(tok, 9001, &TransferBotOwnershipRequest { new_owner_user_id: 55, password: None })
        .await
        .unwrap();
    assert_eq!(bx.new_owner_id, 55);

    let bp = http.update_bot_privacy_mode(tok, 9001, true).await.unwrap();
    assert!(bp.can_read_all_group_messages);
    assert!(state.last().body.contains("\"can_read_all_group_messages\":true"));

    let iq = http
        .query_inline_bot(
            tok,
            &InlineBotQueryRequest {
                bot_username: "helper_bot".into(),
                query: "rust async".into(),
                chat_id: Some(100),
                offset: Some("0".into()),
                limit: Some(10),
            },
        )
        .await
        .unwrap();
    assert_eq!(iq.results.len(), 1);
    assert_eq!(state.last().query.get("query").map(String::as_str), Some("rust%20async"));

    let chosen: ChosenInlineResultAckResponse = http
        .report_chosen_inline_result(
            tok,
            &ChosenInlineResultReportRequest {
                bot_username: "helper_bot".into(),
                query_id: Some("iq_9".into()),
                result_id: "r1".into(),
                query: "rust async".into(),
                inline_message_id: None,
                chat_id: Some(100),
            },
        )
        .await
        .unwrap();
    assert!(chosen.success);
    assert_eq!(chosen.result_id, "r1");

    // bot_ws_url self-hosted conversion + Zero-Telegram purity
    let http_ws = http.bot_ws_url("9001:abc+def/1");
    assert!(http_ws.starts_with("ws://127.0.0.1:"));
    assert!(http_ws.ends_with("/api/v1/bots/ws?token=9001%3Aabc%2Bdef%2F1"));
    let tls_client = HttpClient::new("https://connect.ombhrum.com/".into());
    let wss_url = tls_client.bot_ws_url("9001:secret");
    assert_eq!(wss_url, "wss://connect.ombhrum.com/api/v1/bots/ws?token=9001%3Asecret");
    assert!(!wss_url.contains("telegram.org"));
}

#[tokio::test]
async fn test_m2_telegram_client_session_pinning_local_store_g2_and_g8() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = MockState::default();
    let app = Router::new()
        .fallback(any(m2_mock_handler))
        .with_state(state.clone());
    let srv = spawn_router(app).await;

    let mut cfg = ClientConfig::default();
    cfg.server_url = srv.base_url.clone();
    let client = TelegramClient::open_with_dir(cfg, dir.path()).expect("open client");

    // Without active token, pinned calls reject with Unauthorized
    let no_tok = client.list_saved_tags().await;
    assert!(matches!(no_tok, Err(HttpClientError::Unauthorized(_))));

    client.set_auth_session(make_auth_session(7, "alice", "tok_alice"));
    assert!(client.bot_ws_url("9001:x").contains("/api/v1/bots/ws?token="));

    // Seed LocalStore with chats & messages
    let chat_100 = ChatId(100);
    let chat_500 = ChatId(500);
    client.local_store.upsert_chat(ChatDetailDto {
        chat_id: 100,
        title: "Work Group".into(),
        kind: "supergroup".into(),
        chat_type: 2,
        creator_id: 7,
        username: None,
        about: None,
        is_group: true,
        is_channel: false,
        is_bot: false,
        is_forum: false,
        is_archived: false,
        is_pinned: false,
        is_muted: false,
        mute_until_ms: None,
        pts: 10,
        last_message_id: 901,
        last_message_date_ms: 1000,
        unread_count: 0,
        read_inbox_max_id: 901,
        read_outbox_max_id: 901,
        member_count: 3,
        pinned_message_id: None,
        draft: None,
    });
    client.local_store.upsert_chat(ChatDetailDto {
        chat_id: 500,
        title: "Secret".into(),
        kind: "direct".into(),
        chat_type: 0,
        creator_id: 7,
        username: None,
        about: None,
        is_group: false,
        is_channel: false,
        is_bot: false,
        is_forum: false,
        is_archived: false,
        is_pinned: false,
        is_muted: false,
        mute_until_ms: None,
        pts: 1,
        last_message_id: 1,
        last_message_date_ms: 1000,
        unread_count: 0,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        member_count: 2,
        pinned_message_id: None,
        draft: None,
    });
    for mid in [11i64, 12, 13] {
        client.local_store.insert_message(MessageItem::new(
            MessageId(mid),
            chat_100,
            UserId(7),
            PeerId::Chat(chat_100),
            MessageContent::plain_text(format!("msg {mid}")),
        ));
    }
    let init_todo = TodoCard::new(
        "todo_1",
        "Initial Checklist",
        vec![TodoItem::new("item_1", "Ship M2")],
    );
    client.local_store.insert_message(MessageItem::new(
        MessageId(901),
        chat_100,
        UserId(7),
        PeerId::Chat(chat_100),
        MessageContent::Todo(init_todo),
    ));

    // 1. delete_messages_scoped removes [11, 12] from LocalStore & SQLite
    let del = client
        .delete_messages_scoped(&DeleteMessagesScopedRequest::new(100, vec![11, 12], false))
        .await
        .unwrap();
    assert_eq!(del.deleted_ids, vec![11, 12]);
    let rem_ids: Vec<i64> = client
        .get_messages(chat_100)
        .unwrap()
        .into_iter()
        .map(|m| m.id.0)
        .collect();
    assert!(!rem_ids.contains(&11) && !rem_ids.contains(&12));
    assert!(rem_ids.contains(&13));

    // 2. toggle_todo_item & append_todo_items update cached MessageContent::Todo
    let _ = client.toggle_todo_item(100, 901, "item_1", true).await.unwrap();
    let _ = client
        .append_todo_items(100, 901, &[NewTodoItemInput { id: None, title: "Next".into(), assignee: None }])
        .await
        .unwrap();
    let cached_todo_msg = client
        .get_messages(chat_100)
        .unwrap()
        .into_iter()
        .find(|m| m.id == MessageId(901))
        .expect("todo msg");
    match cached_todo_msg.content {
        MessageContent::Todo(ref card) => {
            assert_eq!(card.title, "Release Checklist");
            assert!(card.items[0].completed);
        }
        other => panic!("expected updated TodoCard, got {other:?}"),
    }

    // 3. mark_chat_unread updates LocalStore chat unread_count + SQLite
    let mu = client.mark_chat_unread(100, true).await.unwrap();
    assert!(mu.marked_unread);
    assert_eq!(client.local_store.get_chat(chat_100).unwrap().unread_count, 1);

    // 4. destroy_secret_chat removes chat 500 from LocalStore
    let destroyed = client.destroy_secret_chat(500).await.unwrap();
    assert_eq!(destroyed.state, "destroyed");
    assert!(client.local_store.get_chat(chat_500).is_none());

    // Verify SQLite persistence across LocalStore reopen
    let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen");
    assert_eq!(reopened.get_chat(chat_100).unwrap().unread_count, 1);
    let reopened_ids: Vec<i64> = reopened
        .get_messages(chat_100)
        .unwrap()
        .into_iter()
        .map(|m| m.id.0)
        .collect();
    assert!(!reopened_ids.contains(&11) && !reopened_ids.contains(&12));

    // 5. G2: stage_provisional_message preserves M1 fields AND skips scheduled messages
    let before_count = client.get_messages(chat_100).unwrap().len();
    let sched_req = RichSendMessageRequest {
        chat_id: 100,
        text: Some("Scheduled future note".into()),
        scheduled_at_ms: Some(1_900_000_000_000),
        ..Default::default()
    };
    let _ = client.enqueue_message(sched_req).unwrap();
    assert_eq!(
        client.get_messages(chat_100).unwrap().len(),
        before_count,
        "scheduled message must NOT pollute live LocalStore history"
    );

    let live_req = RichSendMessageRequest {
        chat_id: 100,
        text: Some("Spoiler album".into()),
        grouped_id: Some(4242),
        media_spoiler: true,
        invert_caption: true,
        ttl_seconds: Some(120),
        inline_keyboard: Some(vec![vec![InlineKeyboardButton::callback("Tap", "tap")]]),
        reply_markup: Some(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
            inline_keyboard: vec![vec![InlineKeyboardButton::callback("Tap", "tap")]],
        })),
        ..Default::default()
    };
    let live_rec = client.enqueue_message(live_req).unwrap();
    let staged = client
        .get_messages(chat_100)
        .unwrap()
        .into_iter()
        .find(|m| m.client_nonce == Some(live_rec.client_nonce))
        .expect("staged provisional message");
    assert_eq!(staged.grouped_id, Some(4242));
    assert!(staged.media_spoiler && staged.invert_caption);
    assert_eq!(staged.ttl_seconds, Some(120));
    assert!(staged.reply_markup.is_some());
    assert!(staged.inline_keyboard.is_some());

    // 6. G8: Outbox preview_from_request covers all 11+ new M1 MessageContent variants
    let content_cases: Vec<(MessageContent, &str)> = vec![
        (MessageContent::Todo(TodoCard::new("t", "Tasks", vec![])), "[Checklist: Tasks]"),
        (MessageContent::Voice(VoiceItem { file_id: "v".into(), duration_seconds: 9, waveform: vec![], mime_type: "audio/ogg".into(), size_bytes: 10 }), "[Voice 9s]"),
        (MessageContent::VideoNote(VideoNoteItem { file_id: "vn".into(), duration_seconds: 12, diameter: 240, thumbnail: None, size_bytes: 20 }), "[Video Note 12s]"),
        (MessageContent::Audio { file_id: "a".into(), duration: 60, title: Some("Track".into()), performer: None }, "[Audio: Track]"),
        (MessageContent::Sticker(StickerItem { file_id: "s".into(), emoji: Some("🦀".into()), set_name: None, width: 512, height: 512, is_animated: false, is_video: false, mime_type: None, thumbnail: None, size_bytes: 1 }), "[Sticker 🦀]"),
        (MessageContent::Animation(AnimationItem { file_id: "g".into(), file_name: None, mime_type: "video/mp4".into(), width: 100, height: 100, duration_seconds: 2, size_bytes: 1, thumbnail: None, caption: Some("Dance".into()) }), "[GIF] Dance"),
        (MessageContent::Contact(ContactItem { phone_number: "+123".into(), first_name: "Ada".into(), last_name: None, user_id: None, vcard: None }), "[Contact: Ada]"),
        (MessageContent::Location(LocationItem { latitude: 37.7749, longitude: -122.4194, horizontal_accuracy: None }), "[Location: 37.7749, -122.4194]"),
        (MessageContent::LiveLocation(LiveLocationItem { latitude: 1.0, longitude: 2.0, horizontal_accuracy: None, live_period_seconds: 300, heading: None, proximity_alert_radius: None, expires_at_ms: None }), "[Live Location: 1.0000, 2.0000]"),
        (MessageContent::Venue(VenueItem { latitude: 1.0, longitude: 2.0, title: "Cafe".into(), address: "Main St".into(), foursquare_id: None, foursquare_type: None }), "[Venue: Cafe]"),
        (MessageContent::WebPage(WebPageItem { url: "https://example.org".into(), display_url: None, site_name: None, title: Some("Docs".into()), description: None, image_url: None, media_type: None, has_instant_view: true, force_large_media: false, force_small_media: false }), "[Link: Docs]"),
        (MessageContent::Dice(DiceItem { emoji: "🎲".into(), value: 6 }), "[Dice 🎲 6]"),
        (MessageContent::Call(CallItem { call_id: "c1".into(), is_video: true, duration_seconds: None, discard_reason: None }), "[Video Call]"),
        (MessageContent::ServiceAction(ServiceActionItem { action: "pin".into(), text: "Pinned a message".into(), actor_user_id: None, target_user_ids: vec![], payload_json: None }), "Pinned a message"),
        (MessageContent::HtmlWidget(HtmlWidgetItem { widget_id: "w1".into(), bot_id: 9001, title: "Chart".into(), widget_url: "https://connect.ombhrum.com/w".into(), height_px: Some(240), state_json: None, fallback_text: None }), "[Widget: Chart]"),
    ];
    for (content, expected_preview) in content_cases {
        let rec = client
            .enqueue_message(RichSendMessageRequest {
                chat_id: 100,
                content: Some(content),
                scheduled_at_ms: Some(1_950_000_000_000),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rec.text_preview, expected_preview);
    }

    // 7. Session-epoch pinning:
    // (a) epoch bump rejects stale future without mutating Alice's LocalStore
    let stale_epoch_fut = client.mark_chat_unread(100, false);
    client.bump_session_epoch();
    assert!(matches!(
        stale_epoch_fut.await,
        Err(HttpClientError::Unauthorized(_))
    ));
    assert_eq!(client.local_store.get_chat(chat_100).unwrap().unread_count, 1);

    // (b) account switch rejects stale future AND preserves clean isolated LocalStore for Bob
    let stale_acct_fut = client.mark_chat_unread(100, false);
    client.set_auth_session(make_auth_session(99, "bob", "tok_bob"));
    assert!(matches!(
        stale_acct_fut.await,
        Err(HttpClientError::Unauthorized(_))
    ));
    assert!(client.local_store.get_chat(chat_100).is_none());
}

async fn ws_m2_push_handler(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(handle_m2_ws_socket)
}

async fn handle_m2_ws_socket(mut socket: WebSocket) {
    let chat_id = ChatId(700);
    // 1. Malformed frame (G5: must be logged and ignored without breaking subsequent frames)
    let _ = socket
        .send(Message::Text("{not-valid-ws-frame".into()))
        .await;

    // 2. PtsPush(NewMessage) carrying M1 envelope + Dice + ReplyMarkup
    let mut dice_msg = MessageItem::new(
        MessageId(1),
        chat_id,
        UserId(10),
        PeerId::Chat(chat_id),
        MessageContent::Dice(DiceItem { emoji: "🎲".into(), value: 6 }),
    )
    .with_grouped_id(555)
    .with_media_spoiler(true)
    .with_invert_caption(true)
    .with_ttl_seconds(45)
    .with_reply_markup(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
        inline_keyboard: vec![vec![InlineKeyboardButton::callback("Roll", "roll")]],
    }));
    dice_msg.id = MessageId(1);

    let widget_msg = MessageItem::new(
        MessageId(2),
        chat_id,
        UserId(9001),
        PeerId::Chat(chat_id),
        MessageContent::HtmlWidget(HtmlWidgetItem {
            widget_id: "w_live".into(),
            bot_id: 9001,
            title: "Live Poll".into(),
            widget_url: "https://connect.ombhrum.com/widgets/w_live".into(),
            height_px: Some(260),
            state_json: Some("{}".into()),
            fallback_text: Some("Open widget".into()),
        }),
    );

    let web_msg = MessageItem::new(
        MessageId(3),
        chat_id,
        UserId(10),
        PeerId::Chat(chat_id),
        MessageContent::WebPage(WebPageItem {
            url: "https://example.org/rust".into(),
            display_url: Some("example.org/rust".into()),
            site_name: Some("Example".into()),
            title: Some("Rust".into()),
            description: Some("Systems".into()),
            image_url: None,
            media_type: Some("article".into()),
            has_instant_view: true,
            force_large_media: false,
            force_small_media: false,
        }),
    );

    let todo_card = TodoCard::new(
        "td_1",
        "WS Checklist",
        vec![TodoItem::new("i1", "Check WS").with_completed(true, Some(1000))],
    );
    let poll_card = PollCard::new(
        "88",
        "WS Poll?",
        vec![PollOption::new(0, "Yes"), PollOption::new(1, "No")],
        false,
    );
    let story = StoryDto {
        story_id: "st_99".into(),
        user_id: 10,
        username: Some("alice".into()),
        first_name: "Alice".into(),
        media_id: Some("m1".into()),
        media_type: "photo".into(),
        caption: Some("Hi".into()),
        privacy: "contacts".into(),
        views_count: 1,
        is_viewed: false,
        created_at_ms: 1000,
        expires_at_ms: 90_000,
    };

    // Gap-recovered SyncDiff: msg 4 appears in BOTH new_messages and updates; msg 5 appears ONLY in new_messages!
    let diff_msg_4 = MessageItem::new(
        MessageId(4),
        chat_id,
        UserId(10),
        PeerId::Chat(chat_id),
        MessageContent::Text {
            text: "In both".into(),
            entities: vec![MessageEntity::new(0, 2, MessageEntityType::Bold)],
        },
    );
    let diff_msg_5 = MessageItem::new(
        MessageId(5),
        chat_id,
        UserId(10),
        PeerId::Chat(chat_id),
        MessageContent::plain_text("Recovered only in new_messages"),
    );
    let diff = SyncGetDifferenceResponse {
        chat_id,
        pts: 12,
        current_pts: 12,
        has_more: false,
        snapshot_required: false,
        new_messages: vec![diff_msg_4.clone(), diff_msg_5],
        other_updates: Vec::new(),
        updates: vec![PtsUpdate::new(
            chat_id,
            11,
            1,
            UpdateEvent::NewMessage(diff_msg_4),
            2000,
        )],
    };

    let frames: Vec<WsServerFrame> = vec![
        WsServerFrame::PtsPush(PtsUpdate::new(chat_id, 1, 1, UpdateEvent::NewMessage(dice_msg), 1001)),
        WsServerFrame::PtsPush(PtsUpdate::new(chat_id, 2, 1, UpdateEvent::NewMessage(widget_msg), 1002)),
        WsServerFrame::PtsPush(PtsUpdate::new(chat_id, 3, 1, UpdateEvent::NewMessage(web_msg), 1003)),
        WsServerFrame::Update(UpdateEvent::CallbackQueryAnswered {
            query_id: "cbq_1".into(),
            chat_id,
            message_id: MessageId(1),
            text: Some("Confirmed!".into()),
            show_alert: true,
            url: Some("https://connect.ombhrum.com/ok".into()),
        }),
        WsServerFrame::Update(UpdateEvent::GroupCallUpdated {
            chat_id,
            room_id: "gcall_700".into(),
            participants: vec![GroupCallParticipantDto {
                user_id: UserId(10),
                muted: false,
                hand_raised: true,
                screen_sharing: true,
                video_enabled: true,
            }],
            active_speakers: vec![UserId(10)],
            screen_sharer: Some(UserId(10)),
        }),
        WsServerFrame::Update(UpdateEvent::SecretChatUpdated {
            chat_id: ChatId(701),
            state: "ready".into(),
            peer_public_key_b64: Some("cGVlcl9wdWI=".into()),
            key_fingerprint: Some("aabbccdd".into()),
            ttl_seconds: Some(60),
        }),
        WsServerFrame::Update(UpdateEvent::AdminLogEntryAdded {
            chat_id,
            entry_id: 99,
        }),
        WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
            chat_id,
            user_id: UserId(55),
            status: "approved".into(),
        }),
        WsServerFrame::PtsPush(PtsUpdate::new(
            chat_id,
            4,
            1,
            UpdateEvent::TodoUpdated { chat_id, message_id: MessageId(2), todo: todo_card },
            1004,
        )),
        WsServerFrame::PtsPush(PtsUpdate::new(
            chat_id,
            5,
            1,
            UpdateEvent::PollUpdated { chat_id, message_id: MessageId(3), poll: poll_card },
            1005,
        )),
        WsServerFrame::Update(UpdateEvent::StoryUpdated { story }),
        WsServerFrame::SyncDiff(diff),
    ];

    for frame in frames {
        let payload = serde_json::to_string(&frame).expect("serialize frame");
        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
}

#[tokio::test]
async fn test_m2_ws_live_decode_and_pts_dispatch_all_m1_m2_update_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let app = Router::new().route("/api/v1/ws", get(ws_m2_push_handler));
    let srv = spawn_router(app).await;

    let mut cfg = ClientConfig::default();
    cfg.server_url = srv.base_url.clone();
    let client = TelegramClient::open_with_dir(cfg, dir.path()).expect("open client");
    client.set_auth_session(make_auth_session(7, "alice", "tok_ws_alice"));
    client.connect_ws();

    let mut collected: Vec<ClientDomainEvent> = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        collected.extend(client.poll_events());
        let got_diff_msg_5 = collected.iter().any(|ev| {
            matches!(ev, ClientDomainEvent::NewMessage(m) if m.id == MessageId(5))
        });
        if got_diff_msg_5 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    client.disconnect_ws();

    // Verify all M1/M2 domain events arrived cleanly after malformed frame
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::NewMessage(m)
            if m.id == MessageId(1)
                && m.grouped_id == Some(555)
                && m.media_spoiler
                && m.invert_caption
                && m.ttl_seconds == Some(45)
                && m.reply_markup.is_some()
                && matches!(m.content, MessageContent::Dice(_))
    )));
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::CallbackQueryAnswered { query_id, show_alert: true, text: Some(t), .. }
            if query_id == "cbq_1" && t == "Confirmed!"
    )));
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::GroupCallUpdated { room_id, screen_sharer: Some(UserId(10)), participants, .. }
            if room_id == "gcall_700" && participants.len() == 1
    )));
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::SecretChatUpdated { chat_id: ChatId(701), state, key_fingerprint: Some(fp), ttl_seconds: Some(60), .. }
            if state == "ready" && fp == "aabbccdd"
    )));
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::AdminLogEntryAdded { chat_id: ChatId(700), entry_id: 99 }
    )));
    assert!(collected.iter().any(|ev| matches!(
        ev,
        ClientDomainEvent::JoinRequestUpdated { chat_id: ChatId(700), user_id: UserId(55), status }
            if status == "approved"
    )));
    assert!(collected.iter().any(|ev| matches!(ev, ClientDomainEvent::TodoUpdated { message_id, .. } if *message_id == MessageId(2))));
    assert!(collected.iter().any(|ev| matches!(ev, ClientDomainEvent::PollUpdated { message_id, .. } if *message_id == MessageId(3))));
    assert!(collected.iter().any(|ev| matches!(ev, ClientDomainEvent::StoryUpdated { story } if story.story_id == "st_99")));

    // G6: SyncDiff msg 4 emitted ONCE (no duplicate) and msg 5 emitted from new_messages
    let count_msg_4 = collected
        .iter()
        .filter(|ev| matches!(ev, ClientDomainEvent::NewMessage(m) if m.id == MessageId(4)))
        .count();
    let count_msg_5 = collected
        .iter()
        .filter(|ev| matches!(ev, ClientDomainEvent::NewMessage(m) if m.id == MessageId(5)))
        .count();
    assert_eq!(count_msg_4, 1, "SyncDiff must not duplicate NewMessage already in updates");
    assert_eq!(count_msg_5, 1, "SyncDiff must emit NewMessage for gap-recovered new_messages");

    let stored_ids: Vec<i64> = client
        .get_messages(ChatId(700))
        .unwrap()
        .into_iter()
        .map(|m| m.id.0)
        .collect();
    assert!(stored_ids.contains(&4) && stored_ids.contains(&5));
}
