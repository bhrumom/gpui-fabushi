//! M4 Messaging & Rich Interaction Parity Tests
//!
//! Verifies end-to-end UTF-16 entity parsing/rendering, all 11+ newly rendered typed
//! MessageContent decoders & album coalescing, no_forwards enforcement, HTML widget
//! sanitization, saved-tag filtering, sticker/GIF DTO hydration, and live HTTP round-trips
//! against an ephemeral local server.

use gpui_telegram_client::config::ClientConfig;
use gpui_telegram_client::net::{
    AddSavedTagRequest, CreatePollExtendedRequest, CreateStickerInput, CreateStickerSetRequest,
    EditScheduledMessageRequest, ExtendedSendMessageRequest, ForwardMessagesRequest,
    HistoricalMessage, NewTodoItemInput, SavedTagDto, ScheduledMessageDto,
    TranslateMessageRequest, UploadGifRequest,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    apply_fenced_history_response_preserving, apply_poll_card_meta, decode_historical_content,
    extract_historical_message_meta, proto_poll_card_to_stage_content, SessionRequestFence,
};
use gpui_telegram_desktop::views::chat_sidebar::{
    ChatSidebar, DialogDeliveryStatus, DialogItemModel,
};
use gpui_telegram_desktop::views::composer::formatting_bar::{FormattingBar, TextStyleKind};
use gpui_telegram_desktop::views::composer::gifs_list_widget::GifsListWidget;
use gpui_telegram_desktop::views::composer::stickers_list_widget::StickersListWidget;
use gpui_telegram_desktop::views::conversation_stage::{ConversationStage, RowHeightCache};
use gpui_telegram_desktop::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel, PollType,
};
use gpui_telegram_desktop::views::stage::cards_interactive::{
    format_dice_result_badge, sanitize_html_widget_summary,
};
use gpui_telegram_desktop::views::stage::entities::{
    parse_composer_markup_to_entities, parse_rich_blocks, proto_entity_to_rich,
    strip_composer_formatting, RichBlock,
};
use gpui_telegram_desktop::views::stage::rich_meta::MessageRichMeta;
use gpui_telegram_proto::cards::{PollCard, PollOption as ProtoPollOption, TodoCard, TodoItem};
use gpui_telegram_proto::message::{MessageEntity, MessageEntityType};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

#[test]
fn test_utf16_entities_roundtrip_ascii_cjk_emoji() {
    let raw = "🚀 你好 **加粗** *斜体* <u>下划线</u> ~~删除~~ `code` ||剧透|| [链接](https://example.com)";
    let (plain, entities) = parse_composer_markup_to_entities(raw);
    assert!(!plain.contains("**"));
    assert!(!plain.contains("<u>"));
    assert!(!plain.contains("||"));
    assert!(plain.contains("加粗"));
    assert!(plain.contains("链接"));
    assert!(entities.len() >= 7, "expected >= 7 entities, got {entities:?}");

    // Verify exact UTF-16 slice decoding for the bold CJK span after 4-byte emoji 🚀 (2 UTF-16 units!)
    let utf16_units: Vec<u16> = plain.encode_utf16().collect();
    let bold_ent = entities
        .iter()
        .find(|e| e.entity_type == MessageEntityType::Bold)
        .expect("Bold entity present");
    let slice = &utf16_units[bold_ent.offset as usize..(bold_ent.offset + bold_ent.length) as usize];
    assert_eq!(String::from_utf16(slice).unwrap(), "加粗");

    let link_ent = entities
        .iter()
        .find(|e| matches!(e.entity_type, MessageEntityType::TextUrl { .. }))
        .expect("TextUrl entity present");
    assert!(matches!(
        &link_ent.entity_type,
        MessageEntityType::TextUrl { url } if url == "https://example.com"
    ));
    let link_slice =
        &utf16_units[link_ent.offset as usize..(link_ent.offset + link_ent.length) as usize];
    assert_eq!(String::from_utf16(link_slice).unwrap(), "链接");

    // Round-trip through desktop RichEntity -> RichBlock rendering AST
    let rich_ents: Vec<_> = entities.iter().map(proto_entity_to_rich).collect();
    let blocks = parse_rich_blocks(&plain, &rich_ents);
    let mut saw_bold = false;
    let mut saw_spoiler = false;
    let mut saw_link = false;
    for b in blocks {
        if let RichBlock::Paragraph(segs) = b {
            for s in segs {
                if s.flags.bold && s.text == "加粗" {
                    saw_bold = true;
                }
                if s.flags.spoiler && s.text == "剧透" {
                    saw_spoiler = true;
                }
                if s.flags.link_url.as_deref() == Some("https://example.com") && s.text == "链接" {
                    saw_link = true;
                }
            }
        }
    }
    assert!(saw_bold && saw_spoiler && saw_link);

    // PreCode + Blockquote round-trip
    let fenced = "> Quote line\n```rust\nlet x = 1;\n```";
    let (plain2, ents2) = parse_composer_markup_to_entities(fenced);
    assert!(ents2
        .iter()
        .any(|e| matches!(e.entity_type, MessageEntityType::Blockquote { .. })));
    let pre = ents2
        .iter()
        .find(|e| matches!(e.entity_type, MessageEntityType::Pre { .. }))
        .expect("Pre entity present");
    assert!(matches!(
        &pre.entity_type,
        MessageEntityType::Pre { language: Some(l) } if l == "rust"
    ));
    let rich2: Vec<_> = ents2.iter().map(proto_entity_to_rich).collect();
    let blocks2 = parse_rich_blocks(&plain2, &rich2);
    assert!(blocks2.iter().any(|b| matches!(b, RichBlock::Blockquote { .. })));
    assert!(blocks2
        .iter()
        .any(|b| matches!(b, RichBlock::PreCode { language, .. } if language == "rust")));

    // ClearFormatting strips markdown delimiters
    assert_eq!(
        strip_composer_formatting("**hello** *world* <u>u</u> ~~s~~ ||sp||"),
        "hello world u s sp"
    );
}

fn sample_hm(id: u64, content_type: &str, text: &str, payload: serde_json::Value) -> HistoricalMessage {
    HistoricalMessage {
        message_id: id,
        sender_id: 7,
        text: text.to_string(),
        content: Some(json!({"type": content_type, "data": payload})),
        date: Some(1_700_000_000_000 + (id as i64) * 1000),
        is_outgoing: Some(false),
        ..Default::default()
    }
}

#[test]
fn test_decode_all_typed_message_contents_and_album_coalescing() {
    // 1. Document
    let doc = decode_historical_content(&sample_hm(
        1,
        "Document",
        "Report PDF",
        json!({"file_id": "f_doc_1", "file_name": "q4.pdf", "mime_type": "application/pdf", "size_bytes": 4096}),
    ));
    assert!(matches!(doc, MessageContent::Document { ref file_name, size_bytes: 4096, .. } if file_name == "q4.pdf"));

    // 2. Audio
    let aud = decode_historical_content(&sample_hm(
        2,
        "Audio",
        "",
        json!({"file_id": "f_aud_1", "duration": 185, "title": "Nocturne", "performer": "Chopin"}),
    ));
    assert!(matches!(aud, MessageContent::Audio { duration_secs: 185, ref title, .. } if title.as_deref() == Some("Nocturne")));

    // 3. Sticker
    let stk = decode_historical_content(&sample_hm(
        3,
        "Sticker",
        "",
        json!({"file_id": "f_stk_1", "emoji": "🔥", "width": 512, "height": 512, "is_animated": true}),
    ));
    assert!(matches!(stk, MessageContent::Sticker { ref emoji, is_animated: true, .. } if emoji == "🔥"));

    // 4. Animation (GIF)
    let anim = decode_historical_content(&sample_hm(
        4,
        "Animation",
        "Check this",
        json!({"file_id": "f_gif_1", "width": 320, "height": 240, "duration_seconds": 4}),
    ));
    assert!(matches!(anim, MessageContent::Animation { duration_secs: 4, .. }));

    // 5. Contact, LiveLocation, Venue, WebPage, Dice, Todo, HtmlWidget
    assert!(matches!(
        decode_historical_content(&sample_hm(5, "Contact", "", json!({"phone_number": "+1555", "first_name": "Bob"}))),
        MessageContent::Contact { ref first_name, .. } if first_name == "Bob"
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(6, "LiveLocation", "", json!({"latitude": 37.7, "longitude": -122.4, "live_period_seconds": 900, "heading": 180}))),
        MessageContent::LiveLocation { live_period_seconds: 900, heading: Some(180), .. }
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(7, "Venue", "", json!({"latitude": 37.7, "longitude": -122.4, "title": "Blue Bottle", "address": "66 Mint St"}))),
        MessageContent::Venue { ref title, .. } if title == "Blue Bottle"
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(8, "WebPage", "", json!({"url": "https://rust-lang.org", "title": "Rust", "has_instant_view": true}))),
        MessageContent::WebPage { has_instant_view: true, .. }
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(9, "Dice", "", json!({"emoji": "🎯", "value": 6}))),
        MessageContent::Dice { value: 6, .. }
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(10, "Todo", "", json!({"id": "t1", "list_id": "t1", "title": "Launch", "items": [{"id": "i1", "title": "Ship", "completed": false}], "completed_count": 0}))),
        MessageContent::Todo(ref todo) if todo.title == "Launch" && todo.items.len() == 1
    ));
    assert!(matches!(
        decode_historical_content(&sample_hm(11, "HtmlWidget", "", json!({"title": "Widget", "widget_url": "https://example.com/w"}))),
        MessageContent::HtmlWidget { title: Some(ref t), .. } if t == "Widget"
    ));

    // 6. Rich metadata envelope extraction
    let mut hm_meta = sample_hm(12, "Text", "hello", json!({}));
    hm_meta.media_spoiler = true;
    hm_meta.invert_caption = true;
    hm_meta.via_bot_id = Some(999);
    hm_meta.post_author = Some("Editor".to_string());
    hm_meta.views = Some(1234);
    hm_meta.entities = vec![MessageEntity::new(0, 5, MessageEntityType::Bold)];
    let meta = extract_historical_message_meta(&hm_meta);
    assert!(meta.is_spoiler_media && meta.invert_caption);
    assert_eq!(meta.via_bot_id, Some(999));
    assert_eq!(meta.post_author.as_deref(), Some("Editor"));
    assert_eq!(meta.views_count, Some(1234));
    assert_eq!(meta.entities.len(), 1);
}

#[test]
fn test_no_forwards_html_sanitizer_dice_saved_tags_and_remap_meta() {
    let mut stage = ConversationStage::new();
    let mut sb = ChatSidebar::new();
    sb.dialogs.push(DialogItemModel {
        id: 500,
        peer_name: "Protected Group".into(),
        avatar_initials: "PG".into(),
        avatar_color: 0x3498DB,
        last_message: String::new(),
        timestamp: "10:00".into(),
        unread_count: 0,
        is_muted: false,
        is_pinned: false,
        is_online: false,
        typing_indicator: None,
        delivery_status: DialogDeliveryStatus::Read,
        folder: "All".into(),
    });
    sb.active_chat_id = Some(500);
    stage.set_chat(500, "Protected Group", "", "PG", 0x3498DB);
    stage.add_message(MessageItemModel {
        id: 9001,
        sender_id: 2,
        sender_name: "Bob".into(),
        avatar_initials: "B".into(),
        avatar_color: 0x3498DB,
        direction: MessageDirection::Incoming,
        timestamp: "10:00".into(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: vec![],
        content: MessageContent::Text { text: "Confidential secret".into(), is_edited: false },
        bot_keyboard: None,
        is_pinned: false,
    });
    stage.message_meta.entry(9001).or_default().post_author = Some("CEO".into());

    // Allowed before no_forwards
    assert_eq!(stage.copy_message_text(9001).as_deref(), Some("Confidential secret"));

    // Blocked once no_forwards = true
    stage.set_chat_no_forwards(500, true);
    assert!(stage.no_forwards);
    assert_eq!(stage.copy_message_text(9001), None);

    // Remap optimistic ID preserves sidecar MessageRichMeta!
    stage.remap_message_id(9001, 4242);
    assert_eq!(
        stage.message_meta.get(&4242).and_then(|m| m.post_author.as_deref()),
        Some("CEO")
    );
    assert!(stage.message_meta.get(&9001).is_none());

    // HTML widget sanitizer removes <script> and <style> completely
    let dirty = "<script>alert('xss')</script><style>body{color:red}</style><h3>Order #9</h3><p>Ready</p>";
    let clean = sanitize_html_widget_summary(dirty);
    assert!(!clean.to_lowercase().contains("script"));
    assert!(!clean.to_lowercase().contains("alert"));
    assert!(clean.contains("Order #9"));
    assert!(clean.contains("Ready"));

    // Dice badges across all 6 emojis
    assert!(format_dice_result_badge("🎯", 6, "en").contains("Bullseye"));
    assert!(format_dice_result_badge("🏀", 5, "en").contains("Swish"));
    assert!(format_dice_result_badge("⚽", 4, "en").contains("Goal"));
    assert!(format_dice_result_badge("🎳", 6, "en").contains("Strike"));
    assert!(format_dice_result_badge("🎰", 64, "en").contains("Jackpot"));
    assert!(format_dice_result_badge("🎲", 3, "en").contains("3"));

    // Saved tag filter isolates only tagged message IDs
    stage.is_saved_messages = true;
    stage.saved_tags = vec![SavedTagDto {
        tag_id: "t1".into(),
        emoji: "⭐".into(),
        custom_emoji_id: None,
        title: Some("Important".into()),
        message_count: 1,
        message_ids: vec![4242],
        chat_id: Some(500),
        message_id: Some(4242),
    }];
    stage.active_saved_tag_filter = Some("⭐".into());
    let allowed = stage.active_saved_tag_message_ids().expect("filter active");
    assert!(allowed.contains(&4242));
    assert!(!allowed.contains(&9999));

    // Poll card conversion & meta extraction
    let poll = PollCard {
        id: "77".into(),
        poll_id: 77,
        question: "Pick languages".into(),
        options: vec![
            ProtoPollOption { option_id: 0, text: "Rust".into(), vote_count: 3, percentage: 75.0, is_chosen: true },
            ProtoPollOption { option_id: 1, text: "Go".into(), vote_count: 1, percentage: 25.0, is_chosen: false },
        ],
        answers: vec![],
        total_votes: 4,
        total_voters: 4,
        is_closed: false,
        is_anonymous: false,
        allows_multiple_answers: true,
        is_quiz: false,
        correct_option_id: None,
        solution: Some("Systems first".into()),
        solution_entities: vec![],
        close_period: None,
        close_date: Some(2_000_000_000),
    };
    let stage_poll = proto_poll_card_to_stage_content(&poll);
    assert!(matches!(stage_poll, MessageContent::Poll { poll_type: PollType::Regular, total_votes: 4, .. }));
    let mut poll_meta = MessageRichMeta::default();
    apply_poll_card_meta(&mut poll_meta, &poll);
    assert_eq!(poll_meta.poll_id, Some(77));
    assert!(poll_meta.poll_allows_multiple);
    assert!(!poll_meta.poll_is_anonymous);
    assert_eq!(poll_meta.quiz_explanation.as_deref(), Some("Systems first"));

    // Verify fenced history apply populates message_meta & coalesces grouped album!
    let mut hm1 = sample_hm(201, "Photo", "Album cap", json!({"file_id": "p1", "width": 640, "height": 480}));
    hm1.grouped_id = Some(888);
    hm1.media_spoiler = true;
    hm1.invert_caption = true;
    let mut hm2 = sample_hm(202, "Photo", "", json!({"file_id": "p2", "width": 640, "height": 480}));
    hm2.grouped_id = Some(888);
    let fence = SessionRequestFence {
        auth_generation: 1,
        request_generation: 1,
        token: "tok".into(),
        user_id: 1,
    };
    let applied = apply_fenced_history_response_preserving(
        &fence,
        true,
        1,
        1,
        Some("tok"),
        Some(1),
        &mut sb,
        &mut stage,
        500,
        vec![hm1, hm2],
        &HashSet::new(),
    );
    assert!(applied);
    assert_eq!(stage.messages.len(), 1);
    assert!(matches!(stage.messages[0].content, MessageContent::Album { ref items, .. } if items.len() == 2));
    assert!(stage.message_meta.get(&201).is_some_and(|m| m.is_spoiler_media && m.invert_caption));
}

#[test]
fn test_m4_preserves_openbot_and_m3_contracts() {
    assert_eq!(gpui_telegram_desktop::views::nav_rail::NAV_RAIL_WIDTH, 52.0);
    assert_eq!(gpui_telegram_desktop::views::chat_sidebar::DEFAULT_WIDTH, 288.0);
    assert_eq!(gpui_telegram_desktop::views::chat_sidebar::ROW_HEIGHT, 62.0);
    assert_eq!(gpui_telegram_desktop::views::context_inspector::DRAWER_WIDTH, 320.0);
    assert_eq!(gpui_telegram_desktop::views::stage::history_element::MSG_MIN_WIDTH, 160.0);
    assert_eq!(gpui_telegram_desktop::views::stage::history_element::MSG_MAX_WIDTH, 430.0);

    let mut fmt = FormattingBar::new();
    fmt.toggle_style(TextStyleKind::Blockquote);
    fmt.toggle_style(TextStyleKind::PreCode);
    assert!(fmt.has_style(TextStyleKind::Blockquote));
    assert!(fmt.has_style(TextStyleKind::PreCode));
    fmt.toggle_style(TextStyleKind::ClearFormatting);
    assert!(!fmt.has_style(TextStyleKind::Blockquote));

    // RowHeightCache produces non-zero bounded estimates for every new variant
    let mut cache = RowHeightCache::new();
    let sample_todo = TodoCard::new("td1", "Checklist", vec![TodoItem::new("i1", "Task 1")]);
    let items = vec![
        MessageContent::Document { file_id: "d".into(), file_name: "a.pdf".into(), mime_type: "application/pdf".into(), size_bytes: 100, caption: None },
        MessageContent::Audio { file_id: "a".into(), duration_secs: 60, title: None, performer: None, mime_type: "audio/mpeg".into(), size_bytes: 100, playback_position_secs: 0.0, is_playing: false, playback_speed: 1.0 },
        MessageContent::Sticker { file_id: "s".into(), emoji: "✨".into(), width: 192, height: 192, is_animated: false, is_video: false },
        MessageContent::Animation { file_id: "g".into(), width: 320, height: 240, duration_secs: 3, mime_type: "image/gif".into(), caption: None },
        MessageContent::Contact { phone_number: "+1".into(), first_name: "A".into(), last_name: None, user_id: None },
        MessageContent::LiveLocation { latitude: 0.0, longitude: 0.0, heading: None, live_period_seconds: 900, expires_at_ms: None },
        MessageContent::Venue { latitude: 0.0, longitude: 0.0, title: "V".into(), address: "Addr".into(), provider: None, venue_id: None },
        MessageContent::WebPage { url: "https://example.com".into(), display_url: None, site_name: None, title: None, description: None, image_file_id: None, has_instant_view: true },
        MessageContent::Dice { emoji: "🎲".into(), value: 6 },
        MessageContent::Todo(sample_todo),
        MessageContent::HtmlWidget { html: "<b>Hi</b>".into(), title: None, height: Some(120) },
    ];
    let models: Vec<_> = items
        .into_iter()
        .enumerate()
        .map(|(i, content)| MessageItemModel {
            id: i as u64 + 1,
            sender_id: 1,
            sender_name: "U".into(),
            avatar_initials: "U".into(),
            avatar_color: 0x3498DB,
            direction: MessageDirection::Outgoing,
            timestamp: "10:00".into(),
            delivery_status: DeliveryStatus::Sent,
            reply_to: None,
            reactions: vec![],
            content,
            bot_keyboard: None,
            is_pinned: false,
        })
        .collect();
    cache.rebuild_prefix_sums(&models);
    assert_eq!(cache.len(), 11);
    assert!(cache.total_height > 800.0);
}

async fn spawn_m4_test_http_server() -> (String, Arc<Mutex<Vec<(String, String, serde_json::Value)>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let log: Arc<Mutex<Vec<(String, String, serde_json::Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_bg = log.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let log_req = log_bg.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else { return; };
                    if n == 0 { break; }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&buf[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        if buf.len() >= he + content_len {
                            break;
                        }
                    }
                }
                let he = header_end.unwrap_or(buf.len());
                let hdr_str = String::from_utf8_lossy(&buf[..he]);
                let first_line = hdr_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                let body_bytes = if he <= buf.len() { &buf[he..] } else { &[] };
                let body_json: serde_json::Value =
                    serde_json::from_slice(body_bytes).unwrap_or(serde_json::Value::Null);
                log_req.lock().unwrap().push((method.clone(), path.clone(), body_json.clone()));

                let resp_json = match (method.as_str(), path.as_str()) {
                    ("POST", "/api/v1/messages/send") => json!({
                        "message_id": 501,
                        "scheduled_id": 701,
                        "pts": 10,
                        "pts_count": 1,
                        "chat_id": 42,
                        "sender_id": 1,
                        "date_ms": 1700000100000i64,
                        "text": body_json.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                        "status": "scheduled",
                        "grouped_id": body_json.get("grouped_id"),
                        "media_spoiler": body_json.get("media_spoiler").and_then(|v| v.as_bool()).unwrap_or(false),
                        "invert_caption": body_json.get("invert_caption").and_then(|v| v.as_bool()).unwrap_or(false)
                    }),
                    ("GET", "/api/v1/chats/42/scheduled") => json!([
                        {
                            "scheduled_id": 701,
                            "chat_id": 42,
                            "sender_id": 1,
                            "text": "Standup reminder",
                            "scheduled_at_ms": 1800000000000i64,
                            "send_when_online": false,
                            "repeat_period_seconds": 86400,
                            "silent": true,
                            "status": "pending"
                        }
                    ]),
                    ("PUT", "/api/v1/chats/42/scheduled/701") => json!({
                        "scheduled_id": 701,
                        "chat_id": 42,
                        "sender_id": 1,
                        "text": "Updated reminder",
                        "scheduled_at_ms": 1800003600000i64,
                        "send_when_online": true,
                        "repeat_period_seconds": 604800,
                        "silent": false,
                        "status": "pending"
                    }),
                    ("POST", "/api/v1/chats/42/scheduled/701/send-now") => json!({
                        "message_id": 502,
                        "pts": 11,
                        "pts_count": 1,
                        "chat_id": 42,
                        "sender_id": 1,
                        "date_ms": 1700000200000i64,
                        "text": "Updated reminder",
                        "status": "sent"
                    }),
                    ("DELETE", "/api/v1/chats/42/scheduled/701") => json!({"success": true}),
                    ("POST", "/api/v1/chats/42/polls") => json!({
                        "success": true,
                        "chat_id": 42,
                        "message_id": 503,
                        "pts": 12,
                        "poll": {
                            "id": "88",
                            "poll_id": 88,
                            "question": "M4 ready?",
                            "options": [
                                {"option_id": 0, "text": "Yes", "vote_count": 0, "voter_count": 0, "percentage": 0.0, "is_chosen": false},
                                {"option_id": 1, "text": "Definitely", "vote_count": 0, "voter_count": 0, "percentage": 0.0, "is_chosen": false}
                            ],
                            "total_votes": 0,
                            "total_voters": 0,
                            "is_closed": false,
                            "is_anonymous": false,
                            "allows_multiple_answers": true,
                            "is_quiz": false,
                            "solution": "All green"
                        }
                    }),
                    ("POST", "/api/v1/polls/88/vote") => json!({
                        "success": true,
                        "pts": 13,
                        "poll": {
                            "id": "88",
                            "poll_id": 88,
                            "question": "M4 ready?",
                            "options": [
                                {"option_id": 0, "text": "Yes", "vote_count": 0, "voter_count": 0, "percentage": 0.0, "is_chosen": false},
                                {"option_id": 1, "text": "Definitely", "vote_count": 0, "voter_count": 0, "percentage": 0.0, "is_chosen": false}
                            ],
                            "total_votes": 0,
                            "total_voters": 0,
                            "is_closed": false,
                            "is_anonymous": false,
                            "allows_multiple_answers": true,
                            "is_quiz": false
                        }
                    }),
                    ("GET", p) if p.starts_with("/api/v1/polls/88/voters") => json!({
                        "poll_id": 88,
                        "total": 1,
                        "voters": [{"user_id": 7, "username": "alice", "first_name": "Alice", "option_id": 0, "option_ids": [0], "voted_at_ms": 1700000200000i64}]
                    }),
                    ("POST", "/api/v1/polls/88/close") => json!({
                        "success": true,
                        "pts": 14,
                        "poll": {
                            "id": "88",
                            "poll_id": 88,
                            "question": "M4 ready?",
                            "options": [],
                            "total_votes": 1,
                            "total_voters": 1,
                            "is_closed": true,
                            "is_anonymous": false,
                            "allows_multiple_answers": true,
                            "is_quiz": false
                        }
                    }),
                    ("POST", "/api/v1/messages/forward") => json!([{
                        "message_id": 504,
                        "pts": 15,
                        "pts_count": 1,
                        "chat_id": 99,
                        "sender_id": 1,
                        "date_ms": 1700000300000i64,
                        "text": "Forwarded"
                    }]),
                    ("POST", "/api/v1/chats/42/messages/505/todo/toggle") => json!({
                        "success": true,
                        "chat_id": 42,
                        "message_id": 505,
                        "pts": 16,
                        "todo": {"id": "td1", "list_id": "td1", "title": "Release", "items": [{"id": "i1", "title": "Build", "completed": true}], "completed_count": 1}
                    }),
                    ("POST", "/api/v1/chats/42/messages/505/todo/append") => json!({
                        "success": true,
                        "chat_id": 42,
                        "message_id": 505,
                        "pts": 17,
                        "todo": {"id": "td1", "list_id": "td1", "title": "Release", "items": [{"id": "i1", "title": "Build", "completed": true}, {"id": "i2", "title": "Deploy", "completed": false}], "completed_count": 1}
                    }),
                    ("POST", "/api/v1/saved/tags") => json!({
                        "tag_id": "tg1", "emoji": "⭐", "title": "Pinned Work", "message_count": 1, "message_ids": [501]
                    }),
                    ("GET", "/api/v1/saved/tags") => json!([
                        {"tag_id": "tg1", "emoji": "⭐", "title": "Pinned Work", "message_count": 1, "message_ids": [501]}
                    ]),
                    ("DELETE", p) if p.starts_with("/api/v1/saved/tags/") => json!({"success": true}),
                    ("POST", "/api/v1/chats/42/mark-unread") => json!({
                        "success": true, "chat_id": 42, "marked_unread": true, "unread_count": 1
                    }),
                    ("POST", "/api/v1/messages/translate") => json!({
                        "translated_text": "你好，世界", "source_lang": "en", "target_lang": "zh", "provider": "selfhosted"
                    }),
                    ("POST", "/api/v1/stickers/sets") => json!({
                        "set_id": "pack_1", "short_name": "cats", "title": "Cool Cats", "count": 1, "is_installed": true,
                        "stickers": [{"id": "s1", "set_id": "pack_1", "emoji": "🐱", "file_id": "file_cat_1", "mime_type": "image/webp", "width": 512, "height": 512, "is_animated": false, "is_video": false}]
                    }),
                    ("GET", p) if p.starts_with("/api/v1/stickers/sets") => json!([{
                        "set_id": "pack_1", "short_name": "cats", "title": "Cool Cats", "count": 1, "is_installed": true,
                        "stickers": [{"id": "s1", "set_id": "pack_1", "emoji": "🐱", "file_id": "file_cat_1", "mime_type": "image/webp", "width": 512, "height": 512, "is_animated": false, "is_video": false}]
                    }]),
                    ("POST", "/api/v1/stickers/sets/pack_1/install") => json!({"success": true}),
                    ("POST", "/api/v1/gifs") => json!({
                        "id": "gif_1", "title": "Party Parrot", "file_id": "file_gif_1", "url": "file_gif_1", "preview_url": "file_gif_1", "width": 320, "height": 240, "mime_type": "image/gif"
                    }),
                    ("GET", p) if p.starts_with("/api/v1/gifs") => json!([{
                        "id": "gif_1", "title": "Party Parrot", "file_id": "file_gif_1", "url": "file_gif_1", "preview_url": "file_gif_1", "width": 320, "height": 240, "mime_type": "image/gif"
                    }]),
                    _ => json!({"ok": true}),
                };
                let body_str = serde_json::to_string(&resp_json).unwrap();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(response.as_bytes()).await;
            });
        }
    });
    (base_url, log)
}

#[test]
fn test_live_http_roundtrip_m4_messaging_parity() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async move {
        let (base_url, log) = spawn_m4_test_http_server().await;
        let cfg = ClientConfig {
            server_url: base_url,
            ..Default::default()
        };
        let client = TelegramClient::new(cfg);
        let tok = "test_m4_token";

        // 1. Extended send with UTF-16 entities + grouped_id + spoiler + invert_caption + schedule
        let (wire_text, ents) = parse_composer_markup_to_entities("Check **M4** ||secret||");
        let send_req = ExtendedSendMessageRequest {
            chat_id: 42,
            text: Some(wire_text),
            entities: ents,
            grouped_id: Some(900),
            media_spoiler: true,
            invert_caption: true,
            scheduled_at_ms: Some(1_800_000_000_000),
            schedule_repeat_period: Some(86_400),
            ..Default::default()
        };
        let send_resp = client.http_client.send_message_extended(tok, &send_req).await.unwrap();
        assert_eq!(send_resp.scheduled_id, Some(701));
        assert!(send_resp.media_spoiler && send_resp.invert_caption);

        // 2. Scheduled queue list -> edit -> send_now -> delete
        let sched_list: Vec<ScheduledMessageDto> =
            client.http_client.list_scheduled_messages(tok, 42).await.unwrap();
        assert_eq!(sched_list.len(), 1);
        assert_eq!(sched_list[0].repeat_period_seconds, Some(86_400));
        let edited = client
            .http_client
            .edit_scheduled_message(
                tok,
                42,
                701,
                &EditScheduledMessageRequest {
                    text: Some("Updated reminder".into()),
                    send_when_online: Some(true),
                    schedule_repeat_period: Some(604_800),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(edited.send_when_online);
        let sent_now = client.http_client.send_scheduled_now(tok, 42, 701).await.unwrap();
        assert_eq!(sent_now.message_id, 502);
        client.http_client.delete_scheduled_message(tok, 42, 701).await.unwrap();

        // 3. Extended poll create -> retract vote -> get voters -> close
        let created_poll = client
            .http_client
            .create_poll_extended(
                tok,
                42,
                &CreatePollExtendedRequest {
                    question: "M4 ready?".into(),
                    options: vec!["Yes".into(), "Definitely".into()],
                    is_anonymous: false,
                    multiple_choice: true,
                    hide_results_until_close: true,
                    revoting_disabled: false,
                    shuffle_options: true,
                    solution: Some("All green".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(created_poll.poll.poll_id, 88);
        let retracted = client.http_client.retract_poll_vote(tok, 88).await.unwrap();
        assert_eq!(retracted.poll.total_votes, 0);
        let voters = client.http_client.get_poll_voters(tok, 88, None, Some(20), None).await.unwrap();
        assert_eq!(voters.voters.len(), 1);
        assert_eq!(voters.voters[0].first_name, "Alice");
        let closed = client.http_client.close_poll(tok, 88).await.unwrap();
        assert!(closed.poll.is_closed);

        // 4. Forward with drop_author + drop_captions + silent
        let fwd_res = client
            .http_client
            .forward_messages(
                tok,
                &ForwardMessagesRequest {
                    from_chat_id: 42,
                    to_chat_id: 99,
                    message_ids: vec![501, 502],
                    drop_author: true,
                    drop_captions: true,
                    silent: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(fwd_res[0].message_id, 504);

        // 5. Todo toggle & append
        let t1 = client.http_client.toggle_todo_item(tok, 42, 505, "i1", true).await.unwrap();
        assert_eq!(t1.todo.completed_count, 1);
        let t2 = client
            .http_client
            .append_todo_items(tok, 42, 505, &[NewTodoItemInput { id: None, title: "Deploy".into(), assignee: None }])
            .await
            .unwrap();
        assert_eq!(t2.todo.items.len(), 2);

        // 6. Saved tags add/list/delete + Mark unread
        let added_tag = client
            .http_client
            .add_saved_tag(tok, &AddSavedTagRequest { emoji: "⭐".into(), custom_emoji_id: None, title: Some("Pinned Work".into()), chat_id: Some(42), message_id: Some(501) })
            .await
            .unwrap();
        assert_eq!(added_tag.emoji, "⭐");
        let tags = client.http_client.list_saved_tags(tok).await.unwrap();
        assert_eq!(tags.len(), 1);
        client.http_client.delete_saved_tag(tok, "⭐", Some(501)).await.unwrap();
        let unread_resp = client.http_client.mark_chat_unread(tok, 42, true).await.unwrap();
        assert!(unread_resp.marked_unread);

        // 7. Live translation (NO fake [Lang] prefix!)
        let tr = client
            .http_client
            .translate_message(
                tok,
                &TranslateMessageRequest {
                    text: Some("Hello world".into()),
                    chat_id: Some(42),
                    message_id: Some(501),
                    target_lang: "zh".into(),
                    source_lang: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(tr.translated_text, "你好，世界");
        assert!(!tr.translated_text.starts_with('['));

        // 8. Stickers create/list/install & GIF upload/search + desktop widget hydration!
        let _ = client
            .http_client
            .create_sticker_set(
                tok,
                &CreateStickerSetRequest {
                    short_name: "cats".into(),
                    title: "Cool Cats".into(),
                    is_animated: false,
                    is_video: false,
                    stickers: vec![CreateStickerInput {
                        emoji: "🐱".into(),
                        file_id: "file_cat_1".into(),
                        mime_type: Some("image/webp".into()),
                        width: Some(512),
                        height: Some(512),
                        is_animated: false,
                        is_video: false,
                    }],
                },
            )
            .await
            .unwrap();
        let sets = client.http_client.list_sticker_sets(tok, None).await.unwrap();
        let mut stickers_widget = StickersListWidget::new();
        stickers_widget.hydrate_from_dtos(&sets);
        assert_eq!(stickers_widget.sets.len(), 1);
        assert_eq!(stickers_widget.server_set_ids.values().next().map(String::as_str), Some("pack_1"));
        client.http_client.install_sticker_set(tok, "pack_1", true).await.unwrap();

        let _ = client
            .http_client
            .upload_gif(
                tok,
                &UploadGifRequest {
                    file_id: "file_gif_1".into(),
                    title: Some("Party Parrot".into()),
                    tags: vec!["party".into()],
                    width: Some(320),
                    height: Some(240),
                    mime_type: Some("image/gif".into()),
                    preview_file_id: None,
                },
            )
            .await
            .unwrap();
        let gifs = client.http_client.search_gifs(tok, "party", 10).await.unwrap();
        let mut gifs_widget = GifsListWidget::new();
        gifs_widget.hydrate_from_dtos(&gifs, true);
        assert_eq!(gifs_widget.search_results.len(), 1);
        assert_eq!(gifs_widget.item_meta.values().next().unwrap().file_id, "file_gif_1");

        // Confirm recorded wire payloads on the real server!
        let recorded = log.lock().unwrap();
        let fwd_entry = recorded.iter().find(|(m, p, _)| m == "POST" && p == "/api/v1/messages/forward").unwrap();
        assert_eq!(fwd_entry.2["drop_author"], json!(true));
        assert_eq!(fwd_entry.2["drop_captions"], json!(true));
        assert_eq!(fwd_entry.2["silent"], json!(true));
        let send_entry = recorded.iter().find(|(m, p, _)| m == "POST" && p == "/api/v1/messages/send").unwrap();
        assert_eq!(send_entry.2["entities"].as_array().unwrap().len(), 2);
        assert_eq!(send_entry.2["media_spoiler"], json!(true));
        assert_eq!(send_entry.2["invert_caption"], json!(true));
    });
}
