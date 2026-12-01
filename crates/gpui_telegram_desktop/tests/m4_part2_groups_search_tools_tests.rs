//! Milestone M4 Part 2 — Groups, Forums, Channels, Search, Shared Media, Translation,
//! Instant View, Deep Links, QR Cards, Contacts CRUD, and Chat Export integration tests.

use gpui_telegram_client::config::ClientConfig;
use gpui_telegram_client::net::m2_dtos::{
    AdminLogQuery, InstantViewPageDto, JoinInviteOutcomeDto, ResolvedPeerDto,
    RestrictChatMemberRequest, SharedMediaItemDto, SharedMediaPageDto, SharedMediaQuery,
    TransferChatOwnershipRequest, UnifiedSearchQuery, UpdateChatMemberRightsRequest,
};
use gpui_telegram_client::net::{AuthResponse, HistoricalMessage, TranslateMessageRequest};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_desktop::views::app_shell::shell_modals::{
    extract_invite_code_from_input, render_chat_export_html, write_chat_export_to_downloads,
};
use gpui_telegram_desktop::views::app_shell::shell_truth::extract_historical_message_meta;
use gpui_telegram_desktop::views::app_shell::window_session_controller_link_info::{
    LinkInfoType, RepliesByLinkInfo, WindowSessionControllerLinkInfo,
};
use gpui_telegram_desktop::views::apple_sidebar::OPENBOT_PAGE_RAIL_WIDTH;
use gpui_telegram_desktop::views::boxes::modal_render_admin::{
    build_unlink_discussion_request, is_permission_allowed, parse_slowmode_retry_after_secs,
    set_permission_allowed, ADMIN_RIGHTS_ALL_20, ADMIN_RIGHTS_DEFS, RESTRICT_ALL_18,
    RESTRICT_RIGHTS_DEFS, RESTRICT_SEND_MESSAGES, RESTRICT_VIEW_MESSAGES,
};
use gpui_telegram_desktop::views::boxes::modal_render_media_bg::{
    map_translation_lang_to_iso, TRANSLATION_LANGUAGES,
};
use gpui_telegram_desktop::views::boxes::modal_types::ModalDialogKind;
use gpui_telegram_desktop::views::chat_sidebar::{ChatSidebar, SidebarForumAction};
use gpui_telegram_desktop::views::context_inspector::{ContextInspector, DRAWER_WIDTH};
use gpui_telegram_desktop::views::conversation_stage::InChatDateFilter;
use gpui_telegram_desktop::views::drawer::inspector_tabs::SharedMediaSubTab;
use gpui_telegram_desktop::views::drawer::profile::info_profile_qr_link::InfoProfileQrLinkProfile;
use gpui_telegram_desktop::views::iv::iv_rich_page::{iv_page_dto_to_rich_page, RichBlock};
use gpui_telegram_desktop::views::iv::iv_viewer::IvViewer;
use gpui_telegram_desktop::views::modal_boxes_suite::ActiveModalDialog;
use gpui_telegram_desktop::views::openbot::agent_studio::{
    GlobalSearchSectionKind, GlobalSearchTab,
};
use gpui_telegram_desktop::views::sidebar::ui::dialogs_topics_view::{
    DialogsTopicsViewUi, ForumTopicEntry,
};
use gpui_telegram_desktop::views::stage::stage_bars::{CHAT_SEARCH_HEIGHT_PX, CHAT_SEARCH_WIDTH_PX};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn test_admin_and_restriction_bitmasks_match_server_contract() {
    assert_eq!(ADMIN_RIGHTS_DEFS.len(), 20);
    assert_eq!(RESTRICT_RIGHTS_DEFS.len(), 18);
    let admin_union = ADMIN_RIGHTS_DEFS.iter().fold(0u32, |acc, &(_, _, b)| acc | b);
    let restrict_union = RESTRICT_RIGHTS_DEFS.iter().fold(0u32, |acc, &(_, _, b)| acc | b);
    assert_eq!(admin_union, ADMIN_RIGHTS_ALL_20);
    assert_eq!(restrict_union, RESTRICT_ALL_18);

    // Inverted Default Permissions toggle semantics (bit=1 means banned)
    assert!(is_permission_allowed(0, RESTRICT_SEND_MESSAGES));
    let banned = set_permission_allowed(0, RESTRICT_SEND_MESSAGES, false);
    assert_eq!(banned, RESTRICT_SEND_MESSAGES);
    assert!(!is_permission_allowed(banned, RESTRICT_SEND_MESSAGES));
    let reallowed = set_permission_allowed(banned, RESTRICT_SEND_MESSAGES, true);
    assert_eq!(reallowed, 0);

    // Unlink discussion group sends linked_chat_id: Some(0) (not None!)
    let unlink = build_unlink_discussion_request();
    assert_eq!(unlink.linked_chat_id, Some(0));
    let serialized = serde_json::to_value(&unlink).unwrap();
    assert_eq!(serialized.get("linked_chat_id").and_then(|v| v.as_i64()), Some(0));

    // Slowmode 429 retry_after parsing
    assert_eq!(
        parse_slowmode_retry_after_secs(r#"{"error":"slowmode","retry_after_seconds":27}"#),
        Some(27)
    );
    assert_eq!(
        parse_slowmode_retry_after_secs(r#"{"retry_after":15}"#),
        Some(15)
    );
    assert_eq!(
        parse_slowmode_retry_after_secs("HTTP 429: please wait 42s"),
        Some(42)
    );
}

#[test]
fn test_deep_links_and_invite_code_extraction() {
    let custom_join = WindowSessionControllerLinkInfo::parse_deep_link(
        "http://127.0.0.1:8080/join/inv_alpha_99",
    );
    match custom_join {
        LinkInfoType::Peer(p) => {
            assert_eq!(p.chat_link_slug.as_deref(), Some("inv_alpha_99"));
            assert!(p.join_channel);
        }
        other => panic!("expected Peer invite, got {other:?}"),
    }

    let joinchat = WindowSessionControllerLinkInfo::parse_deep_link(
        "https://connect.ombhrum.com/joinchat/secret_slug_42",
    );
    match joinchat {
        LinkInfoType::Peer(p) => {
            assert_eq!(p.chat_link_slug.as_deref(), Some("secret_slug_42"));
            assert!(p.join_channel);
        }
        other => panic!("expected joinchat Peer invite, got {other:?}"),
    }

    let plus_link = WindowSessionControllerLinkInfo::parse_deep_link(
        "https://connect.ombhrum.com/+plus_code_7",
    );
    match plus_link {
        LinkInfoType::Peer(p) => {
            assert_eq!(p.chat_link_slug.as_deref(), Some("plus_code_7"));
        }
        other => panic!("expected +code Peer invite, got {other:?}"),
    }

    let topic_link = WindowSessionControllerLinkInfo::parse_deep_link(
        "tg://resolve?domain=rust_forum&topic=55",
    );
    match topic_link {
        LinkInfoType::Peer(p) => {
            assert_eq!(p.username_or_id.as_deref(), Some("rust_forum"));
            assert_eq!(p.replies_info, RepliesByLinkInfo::Thread(55));
        }
        other => panic!("expected topic Peer link, got {other:?}"),
    }

    let comment_link = WindowSessionControllerLinkInfo::parse_deep_link(
        "tg://resolve?domain=news_chan&comment=901",
    );
    match comment_link {
        LinkInfoType::Peer(p) => {
            assert_eq!(p.username_or_id.as_deref(), Some("news_chan"));
            assert_eq!(p.replies_info, RepliesByLinkInfo::Comment(901));
        }
        other => panic!("expected comment Peer link, got {other:?}"),
    }

    assert_eq!(
        extract_invite_code_from_input("https://connect.ombhrum.com/join/abc_123"),
        "abc_123"
    );
    assert_eq!(
        extract_invite_code_from_input("tg://join?invite=xyz_789"),
        "xyz_789"
    );
    assert_eq!(extract_invite_code_from_input("+bare_code"), "bare_code");
}

#[test]
fn test_translation_iso_mapping_and_iv_8_blocks_and_real_qr_and_export() {
    assert_eq!(TRANSLATION_LANGUAGES.len(), 8);
    assert_eq!(map_translation_lang_to_iso("简体中文"), "zh-CN");
    assert_eq!(map_translation_lang_to_iso("日本語"), "ja");
    assert_eq!(map_translation_lang_to_iso("한국어"), "ko");
    assert_eq!(map_translation_lang_to_iso("Français"), "fr");
    assert_eq!(map_translation_lang_to_iso("Deutsch"), "de");
    assert_eq!(map_translation_lang_to_iso("Русский"), "ru");
    assert_eq!(map_translation_lang_to_iso("Español"), "es");
    assert_eq!(map_translation_lang_to_iso("English"), "en");
    for &(_, code) in TRANSLATION_LANGUAGES {
        assert!(code.is_ascii() && (2..=16).contains(&code.len()));
    }

    // Instant View all 8 server block kinds
    let iv_dto: InstantViewPageDto = serde_json::from_value(json!({
        "url": "https://example.org/post",
        "title": "Real IV Title",
        "subtitle": "Sub",
        "author": "Author",
        "published_at": "2026-12-01",
        "site_name": "Example",
        "cover_image_url": "https://example.org/cover.png",
        "blocks": [
            {"kind": "heading", "level": 1, "text": "H1"},
            {"kind": "paragraph", "text": "Body"},
            {"kind": "blockquote", "text": "Quote"},
            {"kind": "code", "language": "rust", "text": "fn main() {}"},
            {"kind": "list", "ordered": true, "items": ["One", "Two"]},
            {"kind": "list", "ordered": false, "items": ["Bullet"]},
            {"kind": "table", "rows": [["Col"], ["Val"]]},
            {"kind": "image", "url": "https://example.org/pic.png", "caption": "Cap"},
            {"kind": "divider"}
        ]
    }))
    .expect("deserialize InstantViewPageDto");
    let page = iv_page_dto_to_rich_page(&iv_dto);
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Heading { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Paragraph { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Blockquote { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Code { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::List { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::UnorderedList { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Table { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Image { .. })));
    assert!(page.blocks.iter().any(|b| matches!(b, RichBlock::Divider)));

    let mut viewer = IvViewer::new_loading("https://example.org/post", "");
    assert!(viewer.is_loading);
    assert!(viewer.page.blocks.is_empty());
    viewer.apply_fetched_page(iv_dto);
    assert!(!viewer.is_loading);
    assert_eq!(viewer.page.title, "Real IV Title");

    // Real Reed-Solomon QR matrix (no static placeholder text)
    let qr = InfoProfileQrLinkProfile::new("https://connect.ombhrum.com/alice", "Alice");
    let (w, modules) = qr.build_qr_matrix().expect("QR matrix generated");
    assert!(w >= 21);
    assert_eq!(modules.len(), w * w);
    assert!(modules.iter().any(|&m| m) && modules.iter().any(|&m| !m));

    // Real chat export HTML escaping & disk write
    let raw_json = r#"{"messages":[{"id":1,"sender_name":"<Alice>","text":"Hello <script>alert(1)</script> & world"}]}"#;
    let html = render_chat_export_html("Test <Chat>", raw_json);
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    let exported_path = write_chat_export_to_downloads(999_001, "M4 Test Export", false, raw_json)
        .expect("write html export");
    assert!(exported_path.exists());
    let content = std::fs::read_to_string(&exported_path).unwrap();
    assert!(content.contains("&lt;Alice&gt;"));
    let _ = std::fs::remove_file(&exported_path);
}

#[test]
fn test_layout_preservation_modal_text_inputs_and_forum_sidebar_state() {
    assert_eq!(OPENBOT_PAGE_RAIL_WIDTH, 52.0);
    assert_eq!(DRAWER_WIDTH, 320.0);
    assert_eq!(CHAT_SEARCH_WIDTH_PX, 308.0);
    assert_eq!(CHAT_SEARCH_HEIGHT_PX, 34.0);
    assert_eq!(GlobalSearchTab::ALL.len(), 6);
    assert_eq!(GlobalSearchSectionKind::ALL.len(), 7);
    assert_eq!(InChatDateFilter::Any.next(), InChatDateFilter::Today);
    assert_eq!(InChatDateFilter::Last30Days.next(), InChatDateFilter::Any);

    // Forum sidebar subtree state
    let mut sb = ChatSidebar::new();
    sb.forum_chat_ids.insert(700);
    let mut ui = DialogsTopicsViewUi::new(700);
    ui.topics.push(ForumTopicEntry {
        topic_id: 11,
        title: "General".into(),
        icon_emoji: String::new(),
        unread_count: 3,
        is_closed: false,
        is_hidden: false,
        is_pinned: true,
        icon_color: 0x6FB9F0,
    });
    sb.set_forum_topics(ui);
    sb.toggle_forum_topics(700);
    assert!(matches!(
        sb.take_pending_forum_action(),
        Some(SidebarForumAction::ExpandForum { chat_id: 700 })
    ));

    // Modal text input registration & password zeroize on TransferOwnership close
    let mut dlg = ActiveModalDialog::new(Vec::new());
    dlg.open(
        ModalDialogKind::TransferOwnership {
            chat_id: 700,
            candidates: vec![(202, "Bob".into())],
        },
        Vec::new(),
    );
    assert!(dlg.has_text_input());
    dlg.primary_input = "super_secret_2fa".into();
    dlg.close();
    assert!(dlg.primary_input.is_empty());

    // Channel post discussion metadata hydration
    let hm = HistoricalMessage {
        message_id: 55,
        sender_id: 101,
        text: "Channel announcement".into(),
        discussion_chat_id: Some(888),
        comments_count: Some(12),
        ..Default::default()
    };
    let meta = extract_historical_message_meta(&hm);
    assert_eq!(meta.discussion_chat_id, Some(888));
    assert_eq!(meta.comments_count, Some(12));
}

async fn read_http_req(
    stream: &mut tokio::net::TcpStream,
) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&buf[..pos]);
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(he) = header_end {
            if buf.len() >= he + content_len {
                let head = String::from_utf8_lossy(&buf[..he - 4]).to_string();
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&buf[he..he + content_len]).to_string();
                return Some((method, path, body));
            }
        }
    }
    None
}

#[tokio::test]
async fn test_part2_end_to_end_http_wire_contracts_and_inspector_sync() {
    let seen_paths: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = seen_paths.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen = seen_srv.clone();
            tokio::spawn(async move {
                let Some((method, path, body)) = read_http_req(&mut sock).await else {
                    return;
                };
                seen.lock().unwrap().push((method.clone(), path.clone(), body.clone()));
                let (status, resp_json) = match (method.as_str(), path.as_str()) {
                    ("POST", "/api/v1/chats/700/topics") => (
                        200,
                        json!({"topic_id": 11, "title": "Announcements", "icon_color": 7322096, "is_pinned": false, "is_closed": false, "is_hidden": false, "unread_count": 0}),
                    ),
                    ("GET", "/api/v1/chats/700/topics") => (
                        200,
                        json!({"topics": [{"topic_id": 11, "title": "Announcements", "icon_color": 7322096, "is_pinned": true, "is_closed": false, "is_hidden": false, "unread_count": 2}]}),
                    ),
                    ("PUT", "/api/v1/chats/700/topics/11")
                    | ("PATCH", "/api/v1/chats/700/topics/11") => (
                        200,
                        json!({"ok": true}),
                    ),
                    ("DELETE", "/api/v1/chats/700/topics/11") => (200, json!({"ok": true})),
                    ("GET", p) if p.starts_with("/api/v1/chats/700/messages") => (
                        200,
                        json!({"messages": [{"message_id": 401, "sender_id": 101, "text": "Topic hello", "topic_id": 11}]}),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/chats/700/draft") => (
                        200,
                        json!({"draft": {"chat_id": 700, "text": "Topic draft", "entities": [], "topic_id": 11, "date_ms": 1700000000000_i64}}),
                    ),
                    ("DELETE", p) if p.starts_with("/api/v1/chats/700/draft") => (200, json!({"ok": true})),
                    ("GET", p) if p.starts_with("/api/v1/chats/900/messages/55/comments") => (
                        200,
                        json!({
                            "chat_id": 900,
                            "message_id": 55,
                            "discussion_chat_id": 901,
                            "discussion_message_id": 550,
                            "total": 1,
                            "comments": [{"message_id": 551, "sender_id": 202, "text": "First comment!"}]
                        }),
                    ),
                    ("PUT", "/api/v1/chats/700/members/202")
                    | ("PATCH", "/api/v1/chats/700/members/202") => (
                        200,
                        json!({"success": true, "chat_id": 700, "user_id": 202, "role": "admin", "admin_rights": ADMIN_RIGHTS_ALL_20, "admin_title": "Moderator"}),
                    ),
                    ("DELETE", "/api/v1/chats/700/members/202") => (200, json!({"ok": true})),
                    ("PUT", "/api/v1/chats/900") | ("PATCH", "/api/v1/chats/900") => (
                        200,
                        json!({"chat_id": 900, "title": "News", "is_forum": false, "slowmode_seconds": 0, "linked_chat_id": null, "no_forwards": false, "join_to_send": false, "join_by_request": false, "default_banned_rights": 0}),
                    ),
                    ("POST", "/api/v1/chats/700/invites") => (
                        200,
                        json!({"invite_id": "inv1", "chat_id": 700, "code": "join_now_1", "link": "http://127.0.0.1/join/join_now_1", "creator_id": 101, "usage_count": 0, "usage_limit": 50, "request_needed": true, "is_revoked": false, "created_at_ms": 1}),
                    ),
                    ("DELETE", "/api/v1/chats/700/invites/inv1") => (200, json!({"ok": true})),
                    ("POST", "/api/v1/invites/join") if body.contains("needs_approval") => (
                        202,
                        json!({"status": "pending", "chat_id": 700, "invite_id": "inv_req_1", "request_id": 44, "pending": true, "joined": false}),
                    ),
                    ("POST", "/api/v1/invites/join") => (
                        200,
                        json!({
                            "chat_id": 700, "title": "Rust Forum", "kind": "supergroup", "chat_type": 2,
                            "creator_id": 101, "is_group": true, "is_channel": false, "is_bot": false,
                            "is_forum": true, "is_archived": false, "is_pinned": false, "is_muted": false,
                            "pts": 1, "last_message_id": 0, "last_message_date_ms": 0, "unread_count": 0,
                            "read_inbox_max_id": 0, "read_outbox_max_id": 0, "member_count": 2, "joined": true
                        }),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/chats/700/join-requests") => (
                        200,
                        json!({"requests": [{"chat_id": 700, "user_id": 303, "username": "carol", "first_name": "Carol", "status": "pending", "created_at_ms": 1}]}),
                    ),
                    ("POST", "/api/v1/chats/700/join-requests/303/approve") => (200, json!({"success": true, "chat_id": 700, "user_id": 303, "status": "approved"})),
                    ("POST", "/api/v1/chats/700/join-requests/303/decline") => (200, json!({"success": true, "chat_id": 700, "user_id": 303, "status": "declined"})),
                    ("GET", p) if p.starts_with("/api/v1/chats/700/admin-log") => (
                        200,
                        json!({"chat_id": 700, "entries": [{"entry_id": 9, "chat_id": 700, "actor_user_id": 101, "action": "edit_admin", "created_at_ms": 1}], "has_more": false}),
                    ),
                    ("POST", "/api/v1/chats/700/transfer-ownership") => (
                        200,
                        json!({"success": true, "chat_id": 700, "previous_owner_id": 101, "new_owner_id": 202}),
                    ),
                    ("POST", "/api/v1/chats/900/boosts") | ("GET", "/api/v1/chats/900/boosts") => (
                        200,
                        json!({"chat_id": 900, "level": 2, "boost_count": 5, "next_level_boosts": 10, "my_boosts": 1, "boosts": []}),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/search") => (
                        200,
                        json!({
                            "query": "rust",
                            "total": 2,
                            "hits": [{"chat_id": 700, "message_id": 401, "sender_id": 101, "date_ms": 1, "text": "Topic hello #rust", "snippet_html": "Topic hello #rust"}],
                            "results": [],
                            "public_peers": [{"kind": "channel", "peer_id": 900, "username": "rust_news", "title": "Rust News", "is_verified": true, "is_bot": false}]
                        }),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/chats/700/shared_media") => (
                        200,
                        json!({
                            "chat_id": 700,
                            "media_type": "polls",
                            "items": [{"message_id": 88, "chat_id": 700, "media_type": "poll", "text": "Favorite crate?"}],
                            "next_offset_id": 88,
                            "has_more": true,
                            "total": 2
                        }),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/peers/resolve") => (
                        200,
                        json!({"kind": "chat", "chat_id": 900, "username": "rust_news", "title": "Rust News"}),
                    ),
                    ("DELETE", "/api/v1/contacts/303") => (200, json!({"ok": true})),
                    ("POST", "/api/v1/messages/translate") => (
                        200,
                        json!({"translated_text": "你好世界", "detected_source_lang": "en", "target_lang": "zh-CN", "provider": "deepl"}),
                    ),
                    ("POST", "/api/v1/media/webpage-preview") => (
                        200,
                        json!({"url": "https://example.org", "site_name": "Example", "title": "Example Page", "description": "Summary", "has_instant_view": true}),
                    ),
                    ("GET", p) if p.starts_with("/api/v1/iv/fetch") => (
                        200,
                        json!({"url": "https://example.org", "title": "Instant Article", "blocks": [{"kind": "paragraph", "text": "Hello IV"}]}),
                    ),
                    _ => (404, json!({"error": format!("unhandled {method} {path}")})),
                };
                let body_bytes = serde_json::to_vec(&resp_json).unwrap();
                let status_txt = if status == 202 { "Accepted" } else if status == 200 { "OK" } else { "Not Found" };
                let header = format!(
                    "HTTP/1.1 {status} {status_txt}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body_bytes.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body_bytes).await;
            });
        }
    });

    let mut cfg = ClientConfig::default();
    cfg.server_url = format!("http://{addr}");
    let client = TelegramClient::new(cfg);
    client.set_auth_session(AuthResponse {
        user_id: 101,
        username: "alice".into(),
        token: "tok_part2".into(),
        session_id: "sess_part2".into(),
        first_name: Some("Alice".into()),
        created_at: None,
        expires_at: None,
    });
    let epoch = client.session_epoch();

    // 1. Forum Topics CRUD + Topic-scoped messages & drafts
    let created_topic = client
        .create_forum_topic(700, "Announcements", 0x6FB9F0, None)
        .await
        .expect("create topic");
    assert_eq!(created_topic.topic_id, 11);
    let topics = client.list_forum_topics(700).await.expect("list topics");
    assert_eq!(topics.len(), 1);
    assert!(
        client
            .update_forum_topic(700, 11, Some("Announcements (Closed)"), Some(true), Some(true))
            .await
            .expect("update topic")
    );
    let topic_msgs = client
        .get_chat_messages_in_topic_for_session("tok_part2", epoch, 700, Some(20), Some(11))
        .await
        .expect("topic messages");
    assert_eq!(topic_msgs[0].message_id, 401);
    let topic_draft = client
        .get_draft_in_topic_with_token("tok_part2", epoch, 700, Some(11))
        .await
        .expect("topic draft");
    assert_eq!(topic_draft.as_ref().map(|d| d.text.as_str()), Some("Topic draft"));
    client
        .clear_draft_in_topic_with_token("tok_part2", epoch, 700, Some(11))
        .await
        .expect("clear topic draft");
    client.delete_forum_topic(700, 11).await.expect("delete topic");

    // 2. Channel comments & discussion unlink
    let comments = client
        .get_channel_post_comments(900, 55, Some(50))
        .await
        .expect("comments");
    assert_eq!(comments.discussion_chat_id, Some(901));
    assert_eq!(comments.comments.len(), 1);
    client
        .update_chat_settings_extended(900, &build_unlink_discussion_request())
        .await
        .expect("unlink discussion");

    // 3. Admin rights, restrict, kick, invites, 200 vs 202 join, join requests, admin log, transfer, boosts
    client
        .update_chat_member_rights(
            700,
            202,
            &UpdateChatMemberRightsRequest {
                role: "admin".into(),
                admin_rights: ADMIN_RIGHTS_ALL_20,
                admin_title: Some("Moderator".into()),
                is_anonymous: Some(false),
            },
        )
        .await
        .expect("admin rights");
    client
        .restrict_chat_member(
            700,
            202,
            &RestrictChatMemberRequest {
                role: None,
                banned_rights: RESTRICT_VIEW_MESSAGES,
                until_date_ms: None,
            },
        )
        .await
        .expect("restrict");
    client.remove_chat_member(700, 202).await.expect("kick");
    let inv = client
        .create_invite(700, Some("Launch"), Some(50), None, true)
        .await
        .expect("create invite");
    assert!(inv.request_needed);
    client.revoke_invite(700, "inv1").await.expect("revoke invite");
    assert!(matches!(
        client.join_invite_outcome("direct_ok").await.expect("join 200"),
        JoinInviteOutcomeDto::Joined(j) if j.chat_id == 700
    ));
    assert!(matches!(
        client.join_invite_outcome("needs_approval").await.expect("join 202"),
        JoinInviteOutcomeDto::PendingApproval { chat_id: 700, .. }
    ));
    let reqs = client
        .list_join_requests(700, Some("pending"))
        .await
        .expect("list join requests");
    assert_eq!(reqs.len(), 1);
    client.approve_join_request(700, 303).await.expect("approve");
    client.decline_join_request(700, 303).await.expect("decline");
    let log = client
        .get_chat_admin_log(700, &AdminLogQuery::default())
        .await
        .expect("admin log");
    assert_eq!(log.entries.len(), 1);
    client
        .transfer_chat_ownership(
            700,
            &TransferChatOwnershipRequest {
                new_owner_user_id: 202,
                password: Some("test_2fa_password".into()),
            },
        )
        .await
        .expect("transfer ownership");
    let boost = client.boost_chat(900, 1).await.expect("boost");
    assert_eq!(boost.level, 2);

    // 4. Unified search, Shared Media pagination -> ContextInspector, Resolve Peer, Contacts Delete, Translate, Preview, IV
    let search = client
        .search_unified_extended(&UnifiedSearchQuery {
            q: "rust".into(),
            chat_id: Some(700),
            include_public: true,
            ..Default::default()
        })
        .await
        .expect("search");
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.public_peers.len(), 1);

    let media_page = client
        .list_shared_media(
            700,
            &SharedMediaQuery {
                media_type: SharedMediaSubTab::Polls.api_media_type().into(),
                limit: Some(30),
                offset_id: None,
                topic_id: None,
            },
        )
        .await
        .expect("shared media");
    let mut insp = ContextInspector::new();
    insp.sync_shared_media_page(media_page, false);
    assert_eq!(
        insp.shared_media
            .remote_items_by_tab
            .get("polls")
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(insp.shared_media.has_more_by_tab.get("polls"), Some(&true));
    // Verify pagination append deduplicates cleanly
    insp.sync_shared_media_page(
        SharedMediaPageDto {
            chat_id: 700,
            media_type: "polls".into(),
            items: vec![
                SharedMediaItemDto {
                    message_id: 88,
                    chat_id: 700,
                    media_type: "poll".into(),
                    text: Some("Favorite crate?".into()),
                    ..Default::default()
                },
                SharedMediaItemDto {
                    message_id: 87,
                    chat_id: 700,
                    media_type: "poll".into(),
                    text: Some("Second poll".into()),
                    ..Default::default()
                },
            ],
            next_offset_id: None,
            has_more: false,
            total: 2,
        },
        true,
    );
    assert_eq!(
        insp.shared_media
            .remote_items_by_tab
            .get("polls")
            .map(Vec::len),
        Some(2)
    );

    assert!(matches!(
        client.resolve_peer_typed("rust_news").await.expect("resolve peer"),
        ResolvedPeerDto::Chat { chat_id: 900, .. }
    ));
    client.delete_contact(303).await.expect("delete contact");

    let tr = client
        .http_client
        .translate_message(
            "tok_part2",
            &TranslateMessageRequest {
                text: Some("Hello world".into()),
                chat_id: Some(700),
                message_id: Some(401),
                target_lang: map_translation_lang_to_iso("简体中文").into(),
                source_lang: None,
            },
        )
        .await
        .expect("translate");
    assert_eq!(tr.translated_text, "你好世界");
    assert!(!tr.translated_text.starts_with('['));

    let wp = client
        .fetch_webpage_preview("https://example.org")
        .await
        .expect("webpage preview");
    assert!(wp.has_instant_view);
    let iv = client
        .fetch_instant_view("https://example.org")
        .await
        .expect("instant view");
    assert_eq!(iv.title, "Instant Article");

    // Verify topic_id query param and linked_chat_id=0 wire payload actually hit the server
    let recorded = seen_paths.lock().unwrap().clone();
    assert!(recorded.iter().any(|(m, p, _)| m == "GET" && p.contains("/chats/700/messages") && p.contains("topic_id=11")));
    assert!(recorded.iter().any(|(m, p, _)| m == "GET" && p.contains("/chats/700/draft") && p.contains("topic_id=11")));
    assert!(recorded.iter().any(|(m, p, b)| (m == "PUT" || m == "PATCH") && p == "/api/v1/chats/900" && b.contains("\"linked_chat_id\":0")));

    server_task.abort();
    let _ = HashMap::<u64, u64>::new();
}
