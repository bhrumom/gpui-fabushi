//! Regression & E2E tests proving strictly-local inline timeline cards (AI error cards,
//! `BrowserLivePreview` takeover cards, QR/Vault/Captcha/Connector assist cards, `AgentPlanCard`,
//! and `ContextCompactionMarker`) NEVER disappear across:
//! 1. Background `load_historical_messages` completion after switching away to another chat.
//! 2. Authoritative history reloads with chronological anchoring, deleted-anchor gaps, nonce remapping,
//!    and `anchor_id == 0` trailing preservation.
//! 3. Multiple sequential browser takeovers in the same chat/session (`#2`, `#3` allocation) and
//!    routine `FrameUpdated { needs_takeover: false }` frames after terminal status.
//! 4. Full app restart (cold SQLite `LocalStore` hydration -> live server history reload -> new
//!    browser takeover + new error card with zero ID collision and zero overwrite of prior-run cards).
//! 5. Side-thread isolation while main-chat history reloads.
//! 6. Sidebar preview priority showing the error message (not "正在思考…") on `execution_state = "failed"`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bot_browser::{AssistCardPayload, AssistCardStatus};
use gpui::{App, AppContext, Application, Entity};
use gpui_telegram_agent::hermes::browser_session::BrowserAutomationEvent;
use gpui_telegram_client::net::hermes_client::HermesRichChatDto;
use gpui_telegram_client::{
    ChatSummary, ClientConfig, HistoricalMessage, LocalStore, StoredSession, TelegramClient,
};
use gpui_telegram_desktop::components::avatar::FeltStatusBadgeState;
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    apply_authoritative_chat_history_with_locals, collect_unique_local_only_messages,
    reconcile_remote_and_local_messages, select_authoritative_dialog,
};
use gpui_telegram_desktop::views::chat_sidebar::{
    BotGrokAvatarVisual, DialogDeliveryStatus, DialogItemModel,
};
use gpui_telegram_desktop::views::sidebar::dialogs_row_view::{
    resolve_dialog_felt_badge_state, resolve_dialog_preview_priority, DialogPreviewPriority,
    SidebarDialogMeta,
};
use gpui_telegram_desktop::views::stage::cards::{
    BotAssistCardAction, BotAssistCardModel, DeliveryStatus, MessageContent, MessageDirection,
    MessageItemModel, BOT_ASSIST_LOCAL_MSG_ID_BASE,
};
use gpui_telegram_desktop::views::{AppShell, ConversationStage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CHILD_ENV: &str = "GPUI_LOCAL_CARDS_PERSIST_TEST_CHILD";
const TARGET_ENV: &str = "GPUI_LOCAL_CARDS_PERSIST_TEST_TARGET";

fn make_remote_text(id: u64, text: &str) -> MessageItemModel {
    MessageItemModel {
        id,
        sender_id: 888,
        sender_name: "Bot".to_string(),
        avatar_initials: "BT".to_string(),
        avatar_color: 0x2AABEE,
        direction: MessageDirection::Incoming,
        timestamp: "08:30".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Text {
            text: text.to_string(),
            is_edited: false,
        },
        bot_keyboard: None,
        is_pinned: false,
    }
}

fn make_local_error(local_id: u64, text: &str) -> MessageItemModel {
    MessageItemModel {
        id: local_id,
        sender_id: 9,
        sender_name: "微信公众号".to_string(),
        avatar_initials: "微".to_string(),
        avatar_color: 0x7C3AED,
        direction: MessageDirection::Incoming,
        timestamp: "08:34".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Text {
            text: text.to_string(),
            is_edited: false,
        },
        bot_keyboard: None,
        is_pinned: false,
    }
}

fn make_browser_card(
    local_id: u64,
    card_id: &str,
    session_id: &str,
    chat_id: u64,
    status: AssistCardStatus,
    reason: &str,
) -> MessageItemModel {
    MessageItemModel {
        id: local_id,
        sender_id: 0,
        sender_name: "浏览器接管".to_string(),
        avatar_initials: "🌐".to_string(),
        avatar_color: 0x1E293B,
        direction: MessageDirection::Incoming,
        timestamp: "08:35".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::LocalBotAssistCard(BotAssistCardModel::new(
            AssistCardPayload::BrowserLivePreview {
                card_id: card_id.to_string(),
                task_id: session_id.to_string(),
                session_id: session_id.to_string(),
                chat_id: Some(chat_id as i64),
                origin: "https://mp.weixin.qq.com".to_string(),
                target_url: "https://mp.weixin.qq.com/cgi-bin/loginpage".to_string(),
                page_title: "微信公众平台".to_string(),
                status_label: "等待中 · 须采取行动".to_string(),
                reason: Some(reason.to_string()),
                png_bytes: vec![137, 80, 78, 71],
                status,
                status_note: None,
                created_at_ms: 1_730_000_000_000,
            },
        )),
        bot_keyboard: None,
        is_pinned: false,
    }
}

fn sample_chat(chat_id: u64, title: &str, last_message: &str) -> ChatSummary {
    ChatSummary {
        chat_id,
        title: title.to_string(),
        chat_type: 4,
        last_message: Some(last_message.to_string()),
        unread_count: 0,
        is_group: Some(false),
        is_bot: Some(true),
        avatar_color: Some(0x7C3AED),
        updated_at: Some(1_730_000_000_000),
    }
}

fn sample_hist_msg(id: u64, sender_id: u64, text: &str, is_outgoing: bool) -> HistoricalMessage {
    HistoricalMessage {
        message_id: id,
        sender_id,
        text: text.to_string(),
        content: None,
        date: Some(1_730_000_000_000 + (id as i64) * 1000),
        reply_to: None,
        is_outgoing: Some(is_outgoing),
        reply_to_info: None,
        reactions: Vec::new(),
        ttl_seconds: None,
        expires_at_ms: None,
        send_as_peer_id: None,
        reactions_authoritative: false,
        ..Default::default()
    }
}

fn spawn_mock_server(
    rt: &tokio::runtime::Handle,
    handler: impl Fn(&str) -> (u16, String, u64) + Send + Sync + 'static,
) -> String {
    let handler = Arc::new(handler);
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    std_listener.set_nonblocking(true).expect("set_nonblocking");
    let addr = std_listener.local_addr().expect("local_addr");
    let rt_handle = rt.clone();
    rt_handle.spawn(async move {
        let listener = TcpListener::from_std(std_listener).expect("tokio TcpListener");
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body, delay_ms) = h(path);
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    _ => "OK",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

fn seed_bot_profile(dir: &std::path::Path, server_url: &str, user_id: u64, token: &str) {
    let store = LocalStore::open_with_dir(dir).expect("seed local store");
    store.bind_account_scope(server_url, user_id);
    store.replace_cached_dialog_summaries(&[
        sample_chat(101, "微信公众号", "继续"),
        sample_chat(202, "其他助手", "你好"),
    ]);
    let rich_101: HermesRichChatDto = serde_json::from_value(serde_json::json!({
        "chat_id": 101,
        "title": "微信公众号",
        "is_bot": true,
        "peer_user_id": 9,
        "peer_display_name": "微信公众号"
    }))
    .unwrap();
    let rich_202: HermesRichChatDto = serde_json::from_value(serde_json::json!({
        "chat_id": 202,
        "title": "其他助手",
        "is_bot": true,
        "peer_user_id": 10,
        "peer_display_name": "其他助手"
    }))
    .unwrap();
    store.replace_cached_rich_chats(&[rich_101, rich_202]);
    store.replace_cached_chat_history(
        101,
        &[
            sample_hist_msg(10, 9, "好的，请扫码登录", false),
            sample_hist_msg(11, user_id, "继续", true),
        ],
        &[],
    );
    store.replace_cached_chat_history(
        202,
        &[sample_hist_msg(1, 10, "你好", false)],
        &[],
    );
    store.set_last_active_chat_id(Some(101));
    store.set_cached_user_display_name(Some("Founder".to_string()));

    ClientConfig::save_session_in_dir(
        dir,
        &StoredSession {
            server_url: server_url.to_string(),
            user_id,
            username: "founder".to_string(),
            token: token.to_string(),
            session_id: "sid_test".to_string(),
            created_at_ms: 1_730_000_000_000,
        },
    )
    .expect("seed session.json");
}

// ============================================================================
// 1. Chronological anchor ordering, deleted-anchor gaps, nonce remapping & dedup
// ============================================================================

#[test]
fn reconcile_chronological_anchor_order_deleted_anchor_gap_and_unanchored_trailing() {
    let remote = vec![
        make_remote_text(10, "msg 10"),
        make_remote_text(20, "msg 20"),
        make_remote_text(30, "msg 30"),
    ];
    let local_1 = make_local_error(BOT_ASSIST_LOCAL_MSG_ID_BASE + 1, "⚠️ **AI 服务请求失败** #1");
    let local_2 = make_browser_card(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 2,
        "browser_live_sess_a",
        "sess_a",
        101,
        AssistCardStatus::Completed,
        "请扫码登录",
    );
    let local_3 = make_local_error(BOT_ASSIST_LOCAL_MSG_ID_BASE + 3, "⚠️ **AI 服务请求失败** #3");
    let local_4 = make_local_error(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 4,
        "⚠️ **AI 服务请求失败** (created before history loaded)",
    );

    let mut anchors: HashMap<u64, (u64, i64)> = HashMap::new();
    anchors.insert(local_1.id, (10, 1000));
    anchors.insert(local_2.id, (15, 2000)); // remote 15 was deleted between 10 and 20
    anchors.insert(local_3.id, (20, 3000));
    anchors.insert(local_4.id, (0, 4000)); // anchor=0 must stay trailing, NOT buried before msg 10!

    let reconciled = reconcile_remote_and_local_messages(
        remote,
        Vec::new(),
        vec![local_4.clone(), local_3.clone(), local_2.clone(), local_1.clone()],
        &anchors,
    );
    let ids: Vec<u64> = reconciled.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![10, local_1.id, local_2.id, 20, local_3.id, 30, local_4.id],
        "anchored local cards must stay in chronological order, deleted-anchor cards stay in gap, and anchor=0 stays trailing"
    );

    // Semantic deduplication prefers fresher in-memory copy over stale SQLite copy for same card_id.
    let in_mem = vec![make_browser_card(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 2,
        "browser_live_sess_a",
        "sess_a",
        101,
        AssistCardStatus::Completed,
        "完成态",
    )];
    let stale_disk = vec![make_browser_card(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 99,
        "browser_live_sess_a",
        "sess_a",
        101,
        AssistCardStatus::AwaitingUser,
        "旧等待态",
    )];
    let deduped = collect_unique_local_only_messages([in_mem.as_slice(), stale_disk.as_slice()]);
    assert_eq!(deduped.len(), 1);
    match &deduped[0].content {
        MessageContent::LocalBotAssistCard(card) => {
            assert_eq!(card.status(), AssistCardStatus::Completed);
        }
        other => panic!("expected LocalBotAssistCard, got {other:?}"),
    }
}

// ============================================================================
// 2. Multi-takeover BrowserLivePreview allocation & hydrated stale card protection
// ============================================================================

#[test]
fn browser_live_preview_multi_takeover_and_hydrated_stale_card_protection() {
    let mut stage = ConversationStage::new();
    stage.set_chat(101, "微信公众号", "bot", "微", 0x7C3AED);

    let sid = "local_chat_101_bot_9";
    let first_id = stage.next_browser_live_card_id_for_session(101, sid);
    assert_eq!(first_id, format!("browser_live_{sid}"));

    let first_card = make_browser_card(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 1,
        &first_id,
        sid,
        101,
        AssistCardStatus::AwaitingUser,
        "第一次扫码登录",
    );
    stage.insert_local_main_chat_message(101, first_card);

    // While AwaitingUser in the same live process, active card is reused.
    assert_eq!(
        stage.next_browser_live_card_id_for_session(101, sid),
        first_id
    );

    // Once completed, next takeover MUST allocate `#2` instead of overwriting the completed card!
    assert!(stage.update_bot_assist_card_status(
        Some(101),
        &first_id,
        AssistCardStatus::Completed,
        None,
        None,
        None,
        None,
    ));
    let second_id = stage.next_browser_live_card_id_for_session(101, sid);
    assert_eq!(second_id, format!("browser_live_{sid}#2"));

    let second_card = make_browser_card(
        BOT_ASSIST_LOCAL_MSG_ID_BASE + 2,
        &second_id,
        sid,
        101,
        AssistCardStatus::AwaitingUser,
        "第二次扫码登录",
    );
    stage.insert_local_main_chat_message(101, second_card.clone());

    // Simulate restart hydration: mark `#2` as hydrated from prior process while still AwaitingUser.
    // A brand-new browser turn in the new process must allocate `#3`, preserving `#2` intact!
    stage.mark_hydrated_browser_cards(&[second_card]);
    assert_eq!(stage.find_active_browser_live_card_id(101, sid), None);
    let third_id = stage.next_browser_live_card_id_for_session(101, sid);
    assert_eq!(third_id, format!("browser_live_{sid}#3"));
}

// ============================================================================
// 3. Side-thread isolation while main-chat history reloads
// ============================================================================

#[test]
fn side_thread_reload_does_not_drop_main_chat_locals_or_clobber_side_thread() {
    let mut stage = ConversationStage::new();
    stage.set_chat(77, "Assistant", "bot", "AS", 0x2AABEE);

    let msg_10 = make_remote_text(10, "Main msg 10");
    let err_card = make_local_error(BOT_ASSIST_LOCAL_MSG_ID_BASE + 1, "⚠️ **AI 服务请求失败**");
    stage.add_message(msg_10);
    stage.record_local_message_anchor_if_absent(77, err_card.id, 10, 1000);
    stage.insert_local_main_chat_message(77, err_card.clone());

    // Enter a side thread on chat 77 (`stage.messages` now displays side-thread messages).
    stage.active_thread_id = Some("thread_999".to_string());
    stage.messages = vec![make_remote_text(9991, "Side thread message")];

    // Main-chat authoritative history arrives with [10, 11].
    apply_authoritative_chat_history_with_locals(
        &mut stage,
        77,
        vec![
            make_remote_text(10, "Main msg 10"),
            make_remote_text(11, "Main msg 11"),
        ],
        &HashSet::new(),
        &[],
    );

    // Side thread display is untouched.
    assert_eq!(stage.messages.len(), 1);
    assert_eq!(stage.messages[0].id, 9991);

    // Main chat history preserved the local error card right after msg 10!
    let main_hist = stage.chat_histories.get(&77).expect("main chat history");
    let ids: Vec<u64> = main_hist.iter().map(|m| m.id).collect();
    assert_eq!(ids, vec![10, err_card.id, 11]);
}

// ============================================================================
// 4. Sidebar preview priority for execution_state = "failed"
// ============================================================================

#[test]
fn sidebar_failed_state_shows_error_preview_not_thinking() {
    let item = DialogItemModel {
        id: 101,
        peer_name: "微信公众号".to_string(),
        avatar_initials: "微".to_string(),
        avatar_color: 0x7C3AED,
        last_message: "⚠️ AI 服务请求失败：连接超时".to_string(),
        timestamp: "08:34".to_string(),
        unread_count: 0,
        is_pinned: false,
        is_muted: false,
        is_online: true,
        delivery_status: DialogDeliveryStatus::Read,
        typing_indicator: None,
        folder: "All".to_string(),
    };
    let meta = SidebarDialogMeta {
        is_bot: true,
        grok_avatar: Some(BotGrokAvatarVisual {
            agent_id: "bot-101".to_string(),
            shape: "circle".to_string(),
            color: "purple".to_string(),
            execution_state: "failed".to_string(),
        }),
        ..Default::default()
    };

    let preview = resolve_dialog_preview_priority(&item, &meta, "zh-CN");
    assert_eq!(
        preview,
        DialogPreviewPriority::Message("⚠️ AI 服务请求失败：连接超时".to_string()),
        "failed state must display the error/last message preview instead of '正在思考…'"
    );
    assert_eq!(
        resolve_dialog_felt_badge_state(&item, &meta, &preview),
        Some(FeltStatusBadgeState::ErrorRaspberry)
    );

    // True working state still displays live thinking activity.
    let mut thinking_meta = meta.clone();
    thinking_meta.grok_avatar.as_mut().unwrap().execution_state = "thinking".to_string();
    assert_eq!(
        resolve_dialog_preview_priority(&item, &thinking_meta, "zh-CN"),
        DialogPreviewPriority::LiveActivity("正在思考…".to_string())
    );
}

// ============================================================================
// 5 & 6. Full Headless GPUI AppShell E2E tests (subprocess-isolated)
// ============================================================================

fn run_headless_target(target_key: &str) -> ! {
    let key = target_key.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        Application::headless().run(move |cx: &mut App| {
            let key_inner = key.clone();
            cx.spawn(async move |app: &mut gpui::AsyncApp| {
                let ok: Result<(), String> = match key_inner.as_str() {
                    "bg_history_fetch_preserves_cards" => {
                        body_bg_history_fetch_preserves_cards(app).await
                    }
                    "full_restart_persistence_e2e" => {
                        body_full_restart_persistence_e2e(app).await
                    }
                    "browser_takeover_complete_wakes_bot_e2e" => {
                        body_browser_takeover_complete_wakes_bot_e2e(app).await
                    }
                    other => Err(format!("unknown target: {other}")),
                };
                match ok {
                    Ok(()) => std::process::exit(0),
                    Err(msg) => {
                        eprintln!("local cards persistence test '{key_inner}' failed: {msg}");
                        std::process::exit(101);
                    }
                }
            })
            .detach();
        });
    }));
    match outer {
        Ok(()) => std::process::exit(0),
        Err(_) => std::process::exit(103),
    }
}

fn spawn_headless_test(test_name: &str, target_key: &str) {
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        let tgt = std::env::var(TARGET_ENV).unwrap_or_else(|_| target_key.to_string());
        run_headless_target(&tgt);
    }
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let exe = std::env::current_exe().expect("current_exe");
    let out = std::process::Command::new(exe)
        .env(CHILD_ENV, "1")
        .env(TARGET_ENV, target_key)
        .env("GPUI_TELEGRAM_CONFIG_DIR", tmp.path())
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .output()
        .expect("spawn headless child");
    assert!(
        out.status.success(),
        "headless test '{target_key}' failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn body_bg_history_fetch_preserves_cards(app: &mut gpui::AsyncApp) -> Result<(), String> {
    let dir = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;

    let serve_msg_12 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let serve_msg_12_srv = Arc::clone(&serve_msg_12);
    let server_url = spawn_mock_server(rt.handle(), move |path| {
        if path.starts_with("/api/v1/auth/me") {
            let body = serde_json::json!({
                "user_id": 42,
                "username": "founder",
                "first_name": "Founder",
                "session_id": "sid_test"
            })
            .to_string();
            (200, body, 10)
        } else if path == "/api/v1/chats" {
            let body = serde_json::json!([
                { "chat_id": 101, "title": "微信公众号", "chat_type": 4, "is_bot": true, "last_message": "继续", "unread_count": 0 },
                { "chat_id": 202, "title": "其他助手", "chat_type": 4, "is_bot": true, "last_message": "你好", "unread_count": 0 }
            ])
            .to_string();
            (200, body, 10)
        } else if path.starts_with("/api/v1/chats/101/messages") {
            if !serve_msg_12_srv.load(std::sync::atomic::Ordering::SeqCst) {
                let body = serde_json::json!([
                    { "message_id": 10, "sender_id": 9, "text": "好的，请扫码登录", "date": 1730000010000i64, "is_outgoing": false },
                    { "message_id": 11, "sender_id": 42, "text": "继续", "date": 1730000011000i64, "is_outgoing": true }
                ])
                .to_string();
                (200, body, 10)
            } else {
                let body = serde_json::json!([
                    { "message_id": 10, "sender_id": 9, "text": "好的，请扫码登录", "date": 1730000010000i64, "is_outgoing": false },
                    { "message_id": 11, "sender_id": 42, "text": "继续", "date": 1730000011000i64, "is_outgoing": true },
                    { "message_id": 12, "sender_id": 9, "text": "服务端新消息", "date": 1730000012000i64, "is_outgoing": false }
                ])
                .to_string();
                // Delay 120ms so we can switch away to chat 202 while fetch is in flight!
                (200, body, 120)
            }
        } else if path.starts_with("/api/v1/chats/202/messages") {
            let body = serde_json::json!([
                { "message_id": 1, "sender_id": 10, "text": "你好", "date": 1730000001000i64, "is_outgoing": false }
            ])
            .to_string();
            (200, body, 10)
        } else {
            (200, "[]".to_string(), 0)
        }
    });

    seed_bot_profile(dir.path(), &server_url, 42, "tok_valid");

    let mut cfg = ClientConfig::default();
    cfg.server_url = server_url.clone();
    let client =
        Arc::new(TelegramClient::open_with_dir(cfg, dir.path()).map_err(|e| e.to_string())?);

    let shell: Entity<AppShell> = app
        .update(|cx| cx.new(|cx| AppShell::new_with_client(client.clone(), cx)))
        .map_err(|e| e.to_string())?;

    // Wait briefly for initial startup auth/chat refresh to settle.
    app.background_executor()
        .timer(Duration::from_millis(250))
        .await;

    // Emit an AI error card AND a browser takeover card in chat 101 (while remote tail is msg 11),
    // then enable msg 12 on the mock server, start history fetch, and immediately switch away to
    // chat 202 so the history response lands while chat 101 is INACTIVE.
    shell
        .update(app, |sh, cx| {
            sh.apply_local_fabushi_turn_error_to_shell(
                101,
                9,
                "微信公众号",
                "Provider upstream HTTP 502: bad gateway",
                cx,
            );
            sh.apply_browser_automation_event(
                BrowserAutomationEvent::TakeoverRequested {
                    session_id: "local_chat_101_bot_9".to_string(),
                    reason: "请在微信公众平台扫码登录".to_string(),
                    paused_at_step: 1,
                    takeover_reason: None,
                },
                cx,
            );
            serve_msg_12.store(true, std::sync::atomic::Ordering::SeqCst);
            sh.load_historical_messages(101, cx);
            // Switch away to chat 202 while 101's history request is in flight!
            let sb = sh.sidebar.clone();
            let st = sh.stage.clone();
            let insp = sh.inspector.clone();
            sb.update(cx, |sb, sb_cx| {
                st.update(sb_cx, |st, st_cx| {
                    insp.update(st_cx, |insp, _| {
                        select_authoritative_dialog(sb, st, insp, 202);
                    });
                });
            });
        })
        .map_err(|e| e.to_string())?;

    // Wait for the delayed 101 background history fetch to complete.
    let mut verified = false;
    for _ in 0..80 {
        app.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        let check = shell
            .read_with(app, |sh, cx| {
                let st = sh.stage.read(cx);
                let Some(hist) = st.chat_histories.get(&101) else {
                    return (false, 0, false, false);
                };
                let has_msg_12 = hist.iter().any(|m| m.id == 12);
                let has_error = hist.iter().any(|m| {
                    m.is_local_only()
                        && matches!(&m.content, MessageContent::Text { text, .. } if text.contains("HTTP 502: bad gateway"))
                });
                let has_browser = hist.iter().any(|m| {
                    matches!(
                        &m.content,
                        MessageContent::LocalBotAssistCard(c)
                            if matches!(c.payload, AssistCardPayload::BrowserLivePreview { .. })
                    )
                });
                (has_msg_12, hist.len(), has_error, has_browser)
            })
            .map_err(|e| e.to_string())?;
        if check.0 {
            if !check.2 || !check.3 {
                return Err(format!(
                    "Background history fetch WIPED local cards in chat 101! len={}, has_error={}, has_browser={}",
                    check.1, check.2, check.3
                ));
            }
            verified = true;
            break;
        }
    }
    if !verified {
        return Err("Timed out waiting for background history fetch on chat 101".into());
    }

    // Switch back to chat 101 and confirm both cards are visible in stage.messages in exact
    // chronological order right after msg 11 ("继续") and before msg 12!
    shell
        .update(app, |sh, cx| {
            let sb = sh.sidebar.clone();
            let st = sh.stage.clone();
            let insp = sh.inspector.clone();
            sb.update(cx, |sb, sb_cx| {
                st.update(sb_cx, |st, st_cx| {
                    insp.update(st_cx, |insp, _| {
                        select_authoritative_dialog(sb, st, insp, 101);
                    });
                });
            });
        })
        .map_err(|e| e.to_string())?;

    shell
        .read_with(app, |sh, cx| {
            let st = sh.stage.read(cx);
            if st.messages.len() != 5 {
                return Err(format!("Expected 5 messages in chat 101, got {}", st.messages.len()));
            }
            let is_err = |m: &MessageItemModel| {
                m.is_local_only()
                    && matches!(&m.content, MessageContent::Text { text, .. } if text.contains("HTTP 502: bad gateway"))
            };
            let is_browser = |m: &MessageItemModel| {
                matches!(
                    &m.content,
                    MessageContent::LocalBotAssistCard(c)
                        if matches!(c.payload, AssistCardPayload::BrowserLivePreview { .. })
                )
            };
            if st.messages[0].id != 10
                || st.messages[1].id != 11
                || !is_err(&st.messages[2])
                || !is_browser(&st.messages[3])
                || st.messages[4].id != 12
            {
                return Err(format!(
                    "Expected exact chronological order [10, 11, error, browser, 12], got ids={:?}",
                    st.messages.iter().map(|m| m.id).collect::<Vec<_>>()
                ));
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?
}

async fn body_full_restart_persistence_e2e(app: &mut gpui::AsyncApp) -> Result<(), String> {
    let dir = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;

    let server_url = spawn_mock_server(rt.handle(), |path| {
        if path.starts_with("/api/v1/auth/me") {
            let body = serde_json::json!({
                "user_id": 42,
                "username": "founder",
                "first_name": "Founder",
                "session_id": "sid_test"
            })
            .to_string();
            (200, body, 15)
        } else if path == "/api/v1/chats" {
            let body = serde_json::json!([
                { "chat_id": 101, "title": "微信公众号", "chat_type": 4, "is_bot": true, "last_message": "继续", "unread_count": 0 },
                { "chat_id": 202, "title": "其他助手", "chat_type": 4, "is_bot": true, "last_message": "你好", "unread_count": 0 }
            ])
            .to_string();
            (200, body, 15)
        } else if path.starts_with("/api/v1/chats/101/messages") {
            let body = serde_json::json!([
                { "message_id": 10, "sender_id": 9, "text": "好的，请扫码登录", "date": 1730000010000i64, "is_outgoing": false },
                { "message_id": 11, "sender_id": 42, "text": "继续", "date": 1730000011000i64, "is_outgoing": true },
                { "message_id": 12, "sender_id": 9, "text": "重启后新消息", "date": 1730000012000i64, "is_outgoing": false }
            ])
            .to_string();
            (200, body, 40)
        } else {
            (200, "[]".to_string(), 0)
        }
    });

    seed_bot_profile(dir.path(), &server_url, 42, "tok_valid");

    // === SESSION 1: produce error card + completed browser card + pending browser card ===
    let session1_max_local_id: u64 = {
        let mut cfg = ClientConfig::default();
        cfg.server_url = server_url.clone();
        let client1 =
            Arc::new(TelegramClient::open_with_dir(cfg, dir.path()).map_err(|e| e.to_string())?);
        let shell1: Entity<AppShell> = app
            .update(|cx| cx.new(|cx| AppShell::new_with_client(client1.clone(), cx)))
            .map_err(|e| e.to_string())?;

        shell1
            .update(app, |sh, cx| {
                // 1. AI error card
                sh.apply_local_fabushi_turn_error_to_shell(
                    101,
                    9,
                    "微信公众号",
                    "All providers exhausted: HTTP 500 internal error",
                    cx,
                );
                // 2. First browser takeover -> completed
                sh.apply_browser_automation_event(
                    BrowserAutomationEvent::TakeoverRequested {
                        session_id: "local_chat_101_bot_9".to_string(),
                        reason: "第 1 次扫码登录".to_string(),
                        paused_at_step: 1,
                        takeover_reason: None,
                    },
                    cx,
                );
                sh.handle_bot_assist_card_action(
                    BotAssistCardAction::CompleteBrowserTakeover {
                        card_id: "browser_live_local_chat_101_bot_9".to_string(),
                        session_id: "local_chat_101_bot_9".to_string(),
                    },
                    cx,
                );
                // Routine FrameUpdated without needs_takeover must NOT revert completed card!
                sh.apply_browser_automation_event(
                    BrowserAutomationEvent::FrameUpdated {
                        session_id: "local_chat_101_bot_9".to_string(),
                        url: "https://mp.weixin.qq.com/home".to_string(),
                        title: "首页".to_string(),
                        png_bytes: vec![137, 80, 78, 71],
                        status_label: "运行中".to_string(),
                        needs_takeover: false,
                        takeover_reason: None,
                    },
                    cx,
                );
                // 3. Second browser takeover -> left AwaitingUser before app closes!
                sh.apply_browser_automation_event(
                    BrowserAutomationEvent::TakeoverRequested {
                        session_id: "local_chat_101_bot_9".to_string(),
                        reason: "第 2 次安全验证".to_string(),
                        paused_at_step: 2,
                        takeover_reason: None,
                    },
                    cx,
                );
            })
            .map_err(|e| e.to_string())?;

        shell1
            .read_with(app, |sh, cx| {
                let st = sh.stage.read(cx);
                let locals: Vec<&MessageItemModel> =
                    st.messages.iter().filter(|m| m.is_local_only()).collect();
                if locals.len() != 3 {
                    return Err(format!(
                        "Session 1 expected 3 local cards (1 error + 2 browser), got {}",
                        locals.len()
                    ));
                }
                let card1 = st
                    .find_bot_assist_card("browser_live_local_chat_101_bot_9")
                    .ok_or_else(|| "card #1 missing in session 1".to_string())?;
                if card1.status() != AssistCardStatus::Completed {
                    return Err(format!(
                        "card #1 should stay Completed after routine FrameUpdated, got {:?}",
                        card1.status()
                    ));
                }
                let card2 = st
                    .find_bot_assist_card("browser_live_local_chat_101_bot_9#2")
                    .ok_or_else(|| "card #2 (#2 suffix) missing in session 1".to_string())?;
                if card2.status() != AssistCardStatus::AwaitingUser {
                    return Err(format!(
                        "card #2 should be AwaitingUser, got {:?}",
                        card2.status()
                    ));
                }
                Ok(locals.iter().map(|m| m.id).max().unwrap_or(0))
            })
            .map_err(|e| e.to_string())??
    };

    // === SESSION 2: Brand new client & AppShell opening the same SQLite directory ===
    let mut cfg2 = ClientConfig::default();
    cfg2.server_url = server_url.clone();
    let client2 =
        Arc::new(TelegramClient::open_with_dir(cfg2, dir.path()).map_err(|e| e.to_string())?);

    let shell2: Entity<AppShell> = app
        .update(|cx| {
            let s = cx.new(|cx| AppShell::new_with_client(client2.clone(), cx));
            let sh = s.read(cx);
            let st = sh.stage.read(cx);

            // Frame 0: All 3 local cards MUST be hydrated synchronously!
            let locals: Vec<&MessageItemModel> =
                st.messages.iter().filter(|m| m.is_local_only()).collect();
            if locals.len() != 3 {
                return Err(format!(
                    "Session 2 Frame 0 expected 3 hydrated local cards, got {}",
                    locals.len()
                ));
            }
            if sh.bot_browser.next_local_msg_id <= session1_max_local_id {
                return Err(format!(
                    "next_local_msg_id ({}) must advance strictly above hydrated max ({})",
                    sh.bot_browser.next_local_msg_id, session1_max_local_id
                ));
            }
            Ok(s)
        })
        .map_err(|e| e.to_string())??;

    // Wait for Session 2 server history reload (which returns msg 10, 11, 12 and NO local cards!)
    let mut server_synced = false;
    for _ in 0..80 {
        app.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        let done = shell2
            .read_with(app, |sh, cx| {
                sh.stage.read(cx).messages.iter().any(|m| m.id == 12)
            })
            .map_err(|e| e.to_string())?;
        if done {
            server_synced = true;
            break;
        }
    }
    if !server_synced {
        return Err("Session 2 timed out waiting for server history reload".into());
    }

    // Verify all 3 local cards STILL survived server reload AND a new takeover allocates `#3`!
    shell2
        .update(app, |sh, cx| {
            {
                let st = sh.stage.read(cx);
                let locals: Vec<&MessageItemModel> =
                    st.messages.iter().filter(|m| m.is_local_only()).collect();
                if locals.len() != 3 {
                    return Err(format!(
                        "Session 2 lost local cards after server reload! expected 3, got {}",
                        locals.len()
                    ));
                }
            }
            // Emit a brand-new browser takeover in Session 2 using the same deterministic session_id:
            // Must allocate `#3` without overwriting hydrated AwaitingUser `#2`!
            sh.apply_browser_automation_event(
                BrowserAutomationEvent::TakeoverRequested {
                    session_id: "local_chat_101_bot_9".to_string(),
                    reason: "重启后的第 3 次接管".to_string(),
                    paused_at_step: 1,
                    takeover_reason: None,
                },
                cx,
            );
            // Emit a brand-new error card in Session 2: must NOT collide with any hydrated ID!
            sh.apply_local_fabushi_turn_error_to_shell(
                101,
                9,
                "微信公众号",
                "Restart follow-up HTTP 503",
                cx,
            );

            let st = sh.stage.read(cx);
            let locals: Vec<&MessageItemModel> =
                st.messages.iter().filter(|m| m.is_local_only()).collect();
            if locals.len() != 5 {
                return Err(format!(
                    "Session 2 expected 5 unique local cards after new takeover + error, got {}",
                    locals.len()
                ));
            }
            if st
                .find_bot_assist_card("browser_live_local_chat_101_bot_9#3")
                .is_none()
            {
                return Err("Session 2 takeover should allocate #3 to protect hydrated #2".into());
            }
            let unique_ids: HashSet<u64> = locals.iter().map(|m| m.id).collect();
            if unique_ids.len() != 5 {
                return Err("Local message IDs collided across restart!".into());
            }
            Ok(())
        })
        .map_err(|e| e.to_string())??;

    // Explicit clear removes persisted local cards so Session 3 has 0 local cards for chat 101.
    client2.local_store.clear_local_chat_messages(101);
    let reopened = LocalStore::open_with_dir(dir.path()).map_err(|e| e.to_string())?;
    if !reopened.get_local_chat_messages(101).is_empty() {
        return Err("Cleared local chat messages should remain empty on reopen".into());
    }
    Ok(())
}

#[test]
fn appshell_e2e_background_history_fetch_preserves_error_and_browser_cards() {
    spawn_headless_test(
        "appshell_e2e_background_history_fetch_preserves_error_and_browser_cards",
        "bg_history_fetch_preserves_cards",
    );
}

#[test]
fn appshell_e2e_error_and_browser_cards_survive_full_restart_and_subsequent_history_reload() {
    spawn_headless_test(
        "appshell_e2e_error_and_browser_cards_survive_full_restart_and_subsequent_history_reload",
        "full_restart_persistence_e2e",
    );
}

async fn body_browser_takeover_complete_wakes_bot_e2e(
    app: &mut gpui::AsyncApp,
) -> Result<(), String> {
    use bot_browser::engine::CefEngineBackend;
    use bot_browser::{BrowserControlMode, BrowserSessionBackend};
    use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
    use gpui_telegram_agent::hermes::providers::ProviderConfig;
    use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    let dir = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;

    // 1. Mock Telegram server for chat 101 ("公司报税") + chat 202 ("其他助手").
    let server_url = spawn_mock_server(rt.handle(), |path| {
        if path.starts_with("/api/v1/auth/me") {
            let body = serde_json::json!({
                "user_id": 42,
                "username": "founder",
                "first_name": "Founder",
                "session_id": "sid_takeover_e2e"
            })
            .to_string();
            (200, body, 5)
        } else if path == "/api/v1/chats" {
            let body = serde_json::json!([
                { "chat_id": 101, "title": "公司报税", "chat_type": 4, "is_bot": true, "last_message": "继续", "unread_count": 0 },
                { "chat_id": 202, "title": "其他助手", "chat_type": 4, "is_bot": true, "last_message": "你好", "unread_count": 0 }
            ])
            .to_string();
            (200, body, 5)
        } else if path.starts_with("/api/v1/chats/101/messages") {
            let body = serde_json::json!([
                { "message_id": 10, "sender_id": 9, "text": "我继续办理广西谛曦 11 月所属期的个税扣缴。", "date": 1730000010000i64, "is_outgoing": false }
            ])
            .to_string();
            (200, body, 5)
        } else if path.starts_with("/api/v1/chats/202/messages") {
            let body = serde_json::json!([
                { "message_id": 1, "sender_id": 10, "text": "你好", "date": 1730000001000i64, "is_outgoing": false }
            ])
            .to_string();
            (200, body, 5)
        } else {
            (200, "{}".to_string(), 0)
        }
    });

    // 2. Mock OpenAI server recording every request body and call count.
    let openai_calls = Arc::new(AtomicUsize::new(0));
    let openai_bodies = Arc::new(StdMutex::new(Vec::<String>::new()));
    let openai_calls_srv = Arc::clone(&openai_calls);
    let openai_bodies_srv = Arc::clone(&openai_bodies);
    let openai_addr = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&openai_calls_srv);
                let bodies = Arc::clone(&openai_bodies_srv);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(8192);
                    let mut tmp = [0u8; 4096];
                    let mut content_len = 0usize;
                    let mut header_end = None;
                    loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let headers = String::from_utf8_lossy(&buf[..pos]);
                                for line in headers.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse::<usize>().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(hend) = header_end {
                            if buf.len() >= hend + content_len {
                                break;
                            }
                        }
                    }
                    let req_body = header_end
                        .map(|h| String::from_utf8_lossy(&buf[h..]).to_string())
                        .unwrap_or_default();
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    bodies.lock().unwrap().push(req_body);
                    let reply_text = format!(
                        "已检查自然人电子税务局页面并继续办理完成（第 {n} 次自动接续）。"
                    );
                    let resp_json = serde_json::json!({
                        "id": format!("chatcmpl-takeover-{n}"),
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": reply_text
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 32, "completion_tokens": 20, "total_tokens": 52 }
                    });
                    let bytes = serde_json::to_vec(&resp_json).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&bytes).await;
                });
            }
        });
        addr
    });

    seed_bot_profile(dir.path(), &server_url, 42, "tok_takeover_e2e");

    let mut cfg = ClientConfig::default();
    cfg.server_url = server_url.clone();
    let client =
        Arc::new(TelegramClient::open_with_dir(cfg, dir.path()).map_err(|e| e.to_string())?);
    let _rt_guard = client.runtime().enter();

    let host = Arc::new(
        FabushiBotHost::new_unified_ephemeral("mock-gpt").map_err(|e| e.to_string())?,
    );
    let engine = host.core_engine();
    let user_router = engine.providers_for_user("42");
    for router in [engine.providers(), &user_router] {
        router.register_provider(ProviderConfig::openai_compatible(
            "mock_openai",
            "Mock OpenAI",
            format!("http://{openai_addr}/v1"),
            "mock-gpt",
            "sk-mock",
        ));
        let _ = router.set_active("mock_openai", Some("mock-gpt"));
    }

    let shell: Entity<AppShell> = app
        .update(|cx| cx.new(|cx| AppShell::new_with_client(client.clone(), cx)))
        .map_err(|e| e.to_string())?;

    app.background_executor()
        .timer(Duration::from_millis(250))
        .await;

    let sid = "local_chat_101_bot_9".to_string();
    let sess = shell
        .update(app, |sh, cx| {
            sh.is_authenticated = true;
            sh.session_sync.user_id = Some(42);
            sh.attach_local_fabushi_host(Arc::clone(&host));
            sh.miniapps.fabushi_bots = vec![FabushiBotSummaryDto {
                agent_id: "tax_bot".into(),
                bot_user_id: 9,
                owner_user_id: 42,
                username: "tax_bot".into(),
                display_name: "公司报税".into(),
                description: "报税助手".into(),
                title: "公司报税".into(),
                avatar_shape: String::new(),
                avatar_color: String::new(),
                preferred_model: "mock-gpt".into(),
                thinking_level: String::new(),
                approval_mode: String::new(),
                toolset_preset: "safe".into(),
                notify_on_agent_updates: true,
                hidden_from_sidebar: false,
                memory_entries_count: 0,
                skills_count: 0,
                execution_state: "idle".into(),
                companion_chat_id: Some(101),
                coding_agent: None,
            }];
            sh.session_sync.chat_peer_user_ids.insert(101, 9);
            sh.sidebar.update(cx, |sb, _| sb.select_dialog(101));
            sh.sync_selected_chat_inspector_and_stage(101, cx);

            let cef_host = sh.ensure_cef_host();
            let tid = cef_host.open_tab("https://etax.chinatax.gov.cn/web/home", false, true);
            let backend: Arc<dyn BrowserSessionBackend> =
                Arc::new(CefEngineBackend::new(Arc::clone(&cef_host), tid));
            sh.bot_browser
                .browser_registry
                .register_active_backend(sid.clone(), backend)
        })
        .map_err(|e| e.to_string())?;

    // =========================================================================
    // Scenario A: Bot requested takeover (no active waiter: e.g. wait_for_finish=false,
    // delayed click, or post-restart hydrated card). Clicking chat card "我已完成" MUST
    // resolve the card AND automatically wake the bot with browser takeover context!
    // =========================================================================
    sess.control_gate().request_takeover("请扫码登录自然人电子税务局");
    shell
        .update(app, |sh, cx| {
            sh.apply_browser_automation_event(
                BrowserAutomationEvent::FrameUpdated {
                    session_id: sid.clone(),
                    url: "https://etax.chinatax.gov.cn/web/home".to_string(),
                    title: "自然人电子税务局".to_string(),
                    png_bytes: vec![137, 80, 78, 71],
                    status_label: "等待中 · 须采取行动".to_string(),
                    needs_takeover: true,
                    takeover_reason: Some("请扫码登录自然人电子税务局".to_string()),
                },
                cx,
            );
            sh.handle_bot_assist_card_action(
                BotAssistCardAction::CompleteBrowserTakeover {
                    card_id: format!("browser_live_{sid}"),
                    session_id: sid.clone(),
                },
                cx,
            );
        })
        .map_err(|e| e.to_string())?;

    shell
        .read_with(app, |sh, cx| {
            let st = sh.stage.read(cx);
            if st.has_pending_browser_takeover() {
                return Err("Scenario A: takeover card should be resolved immediately".into());
            }
            if sess.control_mode() != BrowserControlMode::Idle {
                return Err(format!(
                    "Scenario A: idle takeover resume must set control_mode=Idle, got {:?}",
                    sess.control_mode()
                ));
            }
            Ok(())
        })
        .map_err(|e| e.to_string())??;

    let mut scenario_a_done = false;
    for _ in 0..160 {
        app.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        let done = shell
            .read_with(app, |sh, cx| {
                let has_reply = sh.stage.read(cx).messages.iter().any(|m| {
                    matches!(
                        &m.content,
                        MessageContent::Text { text, .. } if text.contains("第 1 次自动接续")
                    )
                });
                let idle = !sh.bot_browser.active_local_turns.lock().contains_key(&101);
                openai_calls.load(Ordering::SeqCst) >= 1 && has_reply && idle
            })
            .map_err(|e| e.to_string())?;
        if done {
            scenario_a_done = true;
            break;
        }
    }
    if !scenario_a_done {
        return Err(format!(
            "Scenario A timed out waiting for bot wake-up (openai_calls={})",
            openai_calls.load(Ordering::SeqCst)
        ));
    }
    {
        let bodies = openai_bodies.lock().unwrap();
        let first_req = bodies.first().cloned().unwrap_or_default();
        if !first_req.contains("BROWSER_TAKEOVER_COMPLETED")
            || !first_req.contains("local_chat_101_bot_9")
            || !first_req.contains("etax.chinatax.gov.cn")
        {
            return Err(format!(
                "Scenario A continuation prompt missing expected browser context: {first_req}"
            ));
        }
    }

    // =========================================================================
    // Scenario B: Full-view Browser dock "完成" button (`user_resume_ai_from_dock` ->
    // `BrowserWorkspaceEvent::TakeoverResumed`) on an idle takeover MUST ALSO
    // mark card #2 Completed and wake the bot automatically!
    // =========================================================================
    sess.control_gate().request_takeover("请完成二次实名验证");
    shell
        .update(app, |sh, cx| {
            sh.apply_browser_automation_event(
                BrowserAutomationEvent::TakeoverRequested {
                    session_id: sid.clone(),
                    reason: "请完成二次实名验证".to_string(),
                    paused_at_step: 2,
                    takeover_reason: None,
                },
                cx,
            );
            let bw = sh.ensure_browser_workspace_background(cx);
            bw.update(cx, |w, wcx| {
                let _ = w.activate_tab(&sid, wcx);
                w.active_session_id = sid.clone();
                w.control_mode = sess.control_mode();
                w.user_resume_ai_from_dock(wcx);
            });
        })
        .map_err(|e| e.to_string())?;

    let mut scenario_b_done = false;
    for _ in 0..160 {
        app.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        let done = shell
            .read_with(app, |sh, cx| {
                let card2_done = sh
                    .stage
                    .read(cx)
                    .find_bot_assist_card("browser_live_local_chat_101_bot_9#2")
                    .is_some_and(|c| c.status() == AssistCardStatus::Completed);
                let has_reply2 = sh.stage.read(cx).messages.iter().any(|m| {
                    matches!(
                        &m.content,
                        MessageContent::Text { text, .. } if text.contains("第 2 次自动接续")
                    )
                });
                let idle = !sh.bot_browser.active_local_turns.lock().contains_key(&101);
                card2_done && has_reply2 && idle && openai_calls.load(Ordering::SeqCst) >= 2
            })
            .map_err(|e| e.to_string())?;
        if done {
            scenario_b_done = true;
            break;
        }
    }
    if !scenario_b_done {
        return Err(format!(
            "Scenario B timed out waiting for dock Done wake-up (openai_calls={})",
            openai_calls.load(Ordering::SeqCst)
        ));
    }

    // =========================================================================
    // Scenario C: Active suspended `wait_for_finish = true` waiter + user switched
    // to another chat and back (resetting stage activity to idle). Clicking "我已完成"
    // MUST wake the live waiter in-place, restore visible thinking/busy state, and
    // NEVER spawn a duplicate OpenAI turn!
    // =========================================================================
    sess.control_gate().request_takeover("请扫码确认申报提交");
    let sess_for_waiter = Arc::clone(&sess);
    let waiter_handle =
        rt.spawn(async move { sess_for_waiter.control_gate().wait_if_paused_or_cancelled(3).await });
    for _ in 0..80 {
        if sess.has_active_takeover_waiter() {
            break;
        }
        app.background_executor()
            .timer(Duration::from_millis(10))
            .await;
    }
    if !sess.has_active_takeover_waiter() {
        return Err("Scenario C: active waiter did not register in time".into());
    }

    shell
        .update(app, |sh, cx| {
            sh.apply_browser_automation_event(
                BrowserAutomationEvent::TakeoverRequested {
                    session_id: sid.clone(),
                    reason: "请扫码确认申报提交".to_string(),
                    paused_at_step: 3,
                    takeover_reason: None,
                },
                cx,
            );
            // Simulate switching to chat 202 and back to chat 101 so UI activity resets to idle.
            sh.sidebar.update(cx, |sb, _| sb.select_dialog(202));
            sh.sync_selected_chat_inspector_and_stage(202, cx);
            sh.sidebar.update(cx, |sb, _| sb.select_dialog(101));
            sh.sync_selected_chat_inspector_and_stage(101, cx);
            sh.stage.update(cx, |st, _| st.set_bot_activity("idle", None));
            sh.composer.update(cx, |c, _| c.set_agent_busy(false));

            // Click "我已完成" on card #3.
            sh.handle_bot_assist_card_action(
                BotAssistCardAction::CompleteBrowserTakeover {
                    card_id: "browser_live_local_chat_101_bot_9#3".to_string(),
                    session_id: sid.clone(),
                },
                cx,
            );
        })
        .map_err(|e| e.to_string())?;

    let waiter_res = rt
        .block_on(async { tokio::time::timeout(Duration::from_secs(2), waiter_handle).await })
        .map_err(|_| "Scenario C: active waiter did not wake on CompleteBrowserTakeover".to_string())?
        .map_err(|e| format!("Scenario C: waiter panicked: {e}"))?;
    waiter_res.map_err(|e| format!("Scenario C: waiter returned error: {e}"))?;

    // Give GPUI loop 300ms to prove NO duplicate turn was spawned.
    app.background_executor()
        .timer(Duration::from_millis(300))
        .await;

    shell
        .read_with(app, |sh, cx| {
            if openai_calls.load(Ordering::SeqCst) != 2 {
                return Err(format!(
                    "Scenario C must NOT spawn a duplicate turn when waking an active waiter (openai_calls={})",
                    openai_calls.load(Ordering::SeqCst)
                ));
            }
            let st = sh.stage.read(cx);
            if st.bot_activity_state != "thinking" {
                return Err(format!(
                    "Scenario C must restore stage.bot_activity_state='thinking', got '{}'",
                    st.bot_activity_state
                ));
            }
            if !sh.composer.read(cx).is_agent_busy {
                return Err("Scenario C must restore composer.is_agent_busy=true".into());
            }
            Ok(())
        })
        .map_err(|e| e.to_string())??;

    Ok(())
}

#[test]
fn appshell_e2e_browser_takeover_complete_wakes_idle_bot_and_preserves_active_waiter() {
    spawn_headless_test(
        "appshell_e2e_browser_takeover_complete_wakes_idle_bot_and_preserves_active_waiter",
        "browser_takeover_complete_wakes_bot_e2e",
    );
}

