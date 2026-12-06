//! M7B Tier 5 Adversarial Desktop Security & Crash Regression Tests (`T5-FE-01`..`T5-FE-07`).
//!
//! Uses isolated headless GPUI subprocess execution so each GPUI `AppShell` test owns an
//! independent `Application::headless()` instance, loopback HTTP capture server, and temp config dir.

use fabushi_remote_engine::ipc::LocalIpcHandler;
use futures::FutureExt;
use gpui::{App, AppContext, Application, AsyncApp, Entity};
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_client::cache::local_store::LocalStore;
use gpui_telegram_client::net::m2_dtos::{InlineBotResultItemDto, SecretChatDto};
use gpui_telegram_client::{AuthResponse, ClientConfig, TelegramClient};
use gpui_telegram_core::types::{ChatId, MessageId, PeerId};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::app_shell::desktop_ipc_host::DesktopLocalIpcHandler;
use gpui_telegram_desktop::views::app_shell::provider_reauth::{
    validate_external_browser_url, validate_external_browser_url_for_os,
};
use gpui_telegram_desktop::views::app_shell::shell_e2ee::ShellE2eeState;
use gpui_telegram_desktop::views::auth::local_passkey_store::{
    sign_webauthn_assertion, LocalPasskeyRecord,
};
use gpui_telegram_desktop::views::boxes::modal_types::ModalActionOutcome;
use gpui_telegram_desktop::views::chat_sidebar::{DialogDeliveryStatus, DialogItemModel};
use gpui_telegram_desktop::views::composer::emoji_suggestions_widget::EmojiSuggestionsWidget;
use gpui_telegram_desktop::views::composer::selector_ui::PendingStickerSend;
use gpui_telegram_desktop::views::drawer::downloads_manager::{
    ManagedTransferItem, ManagedTransferStatus, TransferDirection,
};
use gpui_telegram_desktop::views::iv::editor::iv_editor_auto_pair::AutoPairBuffer;
use gpui_telegram_desktop::views::iv::editor::iv_editor_state::{
    IvEditorStateEditor, TextFormattingAction,
};
use gpui_telegram_desktop::views::main_menu_drawer::MainMenuCommand;
use gpui_telegram_desktop::views::settings::sections::settings_local_passcode::SettingsLocalPasscodeSections;
use gpui_telegram_desktop::views::settings::settings_router::SettingsRouterEvent;
use gpui_telegram_desktop::views::stage::audio_player_bar::AudioBarTrack;
use gpui_telegram_desktop::views::stage::cards::{
    DeliveryStatus, InlineButtonType, MessageContent, MessageDirection, MessageItemModel,
    PollOption, PollType,
};
use gpui_telegram_desktop::views::stage::entities_render::RichTextAction;
use gpui_telegram_desktop::views::stage::selectable_text::{
    MessageTextCursor, MessageTextSelection, SelectableTextRunSnapshot,
};
use gpui_telegram_desktop::views::stage::stage_context_menu::ContextMenuAction;
use gpui_telegram_desktop::views::AppShell;
use gpui_telegram_proto::message::DeleteTombstone;
use gpui_telegram_proto::miniapp_contracts::{
    MiniAppEntry, MiniAppLaunchMode, MiniAppThemeParams, MiniAppUiSchema,
};
use gpui_telegram_proto::remote_control_contracts::LocalIpcRequest;
use gpui_telegram_proto::sync::UpdateEvent;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHILD_ENV: &str = "GPUI_T5_SEC_CHILD";
const CHILD_TARGET_ENV: &str = "GPUI_T5_SEC_TARGET";

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn dispatch_headless_target(target: &str) -> ! {
    enum Runner {
        Sync(fn(&mut App)),
        Async(fn(AsyncApp) -> Pin<Box<dyn std::future::Future<Output = ()> + 'static>>),
    }

    let runner = match target {
        "t5_fe_01_secret_chat_drafts_aead_disk_ttl_delete_noforwards_and_side_channels" => {
            Runner::Async(|app| Box::pin(t5_fe_01_body(app)))
        }
        "t5_fe_02_untrusted_bot_inline_callback_and_slash_cmd_blocked_from_hermes" => {
            Runner::Async(|app| Box::pin(t5_fe_02_body(app)))
        }
        "t5_fe_03_noforwards_all_five_bypasses_blocked_and_own_message_edit_works" => {
            Runner::Async(|app| Box::pin(t5_fe_03_body(app)))
        }
        "t5_fe_04_passcode_lockscreen_dismisses_modals_blocks_ws_and_prioritizes_keys" => {
            Runner::Sync(t5_fe_04_body)
        }
        "t5_fe_05_multi_account_switch_isolates_downloads_audio_and_noforwards" => {
            Runner::Sync(t5_fe_05_body)
        }
        "t5_fe_07_miniapp_no_external_link_hijack" => Runner::Sync(t5_fe_07_miniapp_body),
        "t5_fe_01_b_destroyed_secret_chat_probe_race_and_post_destroy_sinks_fail_closed" => {
            Runner::Async(|app| Box::pin(t5_fe_01_b_body(app)))
        }
        other => {
            eprintln!("[t5_sec] unknown child target: {other}");
            std::process::exit(2);
        }
    };

    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| match runner {
                Runner::Sync(body) => {
                    let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        body(cx);
                    }));
                    match inner {
                        Ok(()) => std::process::exit(0),
                        Err(payload) => {
                            eprintln!(
                                "[t5_sec child panic] {target_owned}: {}",
                                panic_payload_to_string(payload)
                            );
                            std::process::exit(101);
                        }
                    }
                }
                Runner::Async(async_fn) => {
                    let t = target_owned.clone();
                    cx.spawn(async move |app: &mut AsyncApp| {
                        let app_clone = app.clone();
                        let res = std::panic::AssertUnwindSafe(async_fn(app_clone))
                            .catch_unwind()
                            .await;
                        match res {
                            Ok(()) => std::process::exit(0),
                            Err(payload) => {
                                eprintln!(
                                    "[t5_sec async child panic] {t}: {}",
                                    panic_payload_to_string(payload)
                                );
                                std::process::exit(101);
                            }
                        }
                    })
                    .detach();
                }
            });
    }));
    if let Err(payload) = outer {
        eprintln!(
            "[t5_sec outer panic] {target}: {}",
            panic_payload_to_string(payload)
        );
        std::process::exit(101);
    }
    std::process::exit(0);
}

fn run_in_headless_subprocess(test_fn_name: &str) {
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        dispatch_headless_target(test_fn_name);
    }

    let tmp_dir = tempfile::Builder::new()
        .prefix("gpui_tg_t5_sec_")
        .tempdir()
        .expect("create isolated tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.env(CHILD_ENV, "1")
        .env(CHILD_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", tmp_dir.path())
        .env(
            "GPUI_TELEGRAM_STATE_PATH",
            tmp_dir.path().join("session_v1.json"),
        )
        .env("HOME", tmp_dir.path())
        .env("USERPROFILE", tmp_dir.path())
        .env("XDG_CONFIG_HOME", tmp_dir.path().join(".config"))
        .env("FABUSHI_IPC_SOCKET", tmp_dir.path().join("fabushi-ipc.sock"))
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact")
        .arg(test_fn_name)
        .arg("--nocapture");

    let output = cmd.output().expect("spawn headless gpui child");
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "tier5 security child test `{test_fn_name}` failed (status {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            output.status.code()
        );
    }
}

fn spawn_capture_server() -> (String, Arc<Mutex<Vec<(String, String, String)>>>) {
    let captured: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_srv = Arc::clone(&captured);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback capture server");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let cap = Arc::clone(&cap_srv);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let body = req
                    .split_once("\r\n\r\n")
                    .map(|(_, b)| b.to_string())
                    .unwrap_or_default();
                if method == "GET" && (path.contains("/draft") || path.contains("/pins")) {
                    std::thread::sleep(Duration::from_millis(80));
                }
                cap.lock().unwrap().push((method.clone(), path.clone(), body));
                let resp_body = if path.contains("/hermes/approvals/")
                    || path.contains("/fabushi/approvals/")
                {
                    r#"{"approval_id":"apr_legit_1","tool_name":"shell","status":"approved"}"#
                } else if path.contains("/hermes/command") || path.contains("/fabushi/command") {
                    r#"{"command":"/status","output":"ok","reply_text":"ok"}"#
                } else if method == "GET" && path.contains("/chats/777/draft") {
                    r#"{"chat_id":777,"draft":{"chat_id":777,"text":"SERVER_INJECTED_SECRET_DRAFT_777","entities":[],"reply_to_msg_id":null,"topic_id":null,"date_ms":1}}"#
                } else if path.contains("/messages") {
                    r#"[]"#
                } else {
                    r#"{"ok":true}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    (format!("http://{addr}"), captured)
}

fn new_disk_backed_client(server_url: String, dir: &Path) -> Arc<TelegramClient> {
    let mut cfg = ClientConfig::default();
    cfg.server_url = server_url;
    let client = Arc::new(
        TelegramClient::open_with_dir(cfg.clone(), dir)
            .unwrap_or_else(|_| TelegramClient::new(cfg)),
    );
    client.set_token(Some("tok_t5_sec".to_string()));
    client
}

fn make_dialog(id: u64, title: &str, folder: &str) -> DialogItemModel {
    DialogItemModel {
        id,
        peer_name: title.to_string(),
        avatar_initials: "TS".to_string(),
        avatar_color: 0x3A7AFE,
        last_message: String::new(),
        timestamp: String::new(),
        unread_count: 0,
        is_muted: false,
        is_pinned: false,
        is_online: true,
        typing_indicator: None,
        delivery_status: DialogDeliveryStatus::Read,
        folder: folder.to_string(),
    }
}

fn make_text_msg(id: u64, sender_id: u64, dir: MessageDirection, text: &str) -> MessageItemModel {
    MessageItemModel {
        id,
        sender_id,
        sender_name: if dir == MessageDirection::Outgoing {
            "Me".into()
        } else {
            "Peer".into()
        },
        avatar_initials: "P".into(),
        avatar_color: 0x3A7AFE,
        direction: dir,
        timestamp: "12:00".into(),
        delivery_status: DeliveryStatus::Sent,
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

fn dir_contains_raw_bytes(dir: &Path, needle: &[u8]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Ok(bytes) = std::fs::read(&p) {
                if bytes.windows(needle.len()).any(|w| w == needle) {
                    return true;
                }
            }
        }
    }
    false
}

#[test]
fn t5_fe_01_secret_chat_drafts_aead_disk_ttl_delete_noforwards_and_side_channels() {
    run_in_headless_subprocess(
        "t5_fe_01_secret_chat_drafts_aead_disk_ttl_delete_noforwards_and_side_channels",
    );
}

async fn t5_fe_01_body(app: AsyncApp) {
    let (base_url, captured) = spawn_capture_server();
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let client = new_disk_backed_client(base_url, db_dir.path());
    let ipc_client = Arc::clone(&client);
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = app
        .update(|cx| {
            cx.new(|cx| {
                let mut s = AppShell::new_with_client(client, cx);
                s.is_authenticated = true;
                s.session_sync.user_id = Some(101);
                s.session_sync.session_token = Some("tok_t5_sec".into());
                s.sidebar.update(cx, |sb, _| {
                    sb.dialogs = vec![
                        make_dialog(777, "Secret Peer", "Personal"),
                        make_dialog(779, "Encrypted Group", "Groups"),
                        make_dialog(800, "Regular Chat", "Personal"),
                    ];
                    sb.select_dialog(777);
                });
                s.stage.update(cx, |st, _| {
                    st.set_chat(777, "Secret Peer", "Online", "SP", 0x3A7AFE);
                });
                s.e2ee_state.upsert_secret_chat(
                    SecretChatDto {
                        chat_id: 777,
                        initiator_user_id: 101,
                        participant_user_id: 202,
                        state: "ready".into(),
                        initiator_public_key_b64: None,
                        participant_public_key_b64: None,
                        key_fingerprint: None,
                        ttl_seconds: 0,
                        rekey_epoch: 0,
                        updated_at_ms: 1,
                    },
                    &s.client.local_store,
                );
                s.e2ee_state.upsert_secret_chat(
                    SecretChatDto {
                        chat_id: 778,
                        initiator_user_id: 101,
                        participant_user_id: 202,
                        state: "ready".into(),
                        initiator_public_key_b64: None,
                        participant_public_key_b64: None,
                        key_fingerprint: None,
                        ttl_seconds: 5,
                        rekey_epoch: 0,
                        updated_at_ms: 1,
                    },
                    &s.client.local_store,
                );
                s.e2ee_state.encrypted_group_chat_ids.insert(779);
                s.e2ee_state.persist_encrypted_groups(&s.client.local_store);
                s.push_e2ee_state_to_inspector_and_stage(777, cx);
                s
            })
        })
        .unwrap();

    let attach_file = db_dir.path().join("secret_attachment.txt");
    std::fs::write(&attach_file, b"TOP_SECRET_ATTACHMENT_BYTES").unwrap();

    shell
        .update(&mut app.clone(), |s, cx| {
            // 1. Secret Chat NoForwards enforced on Stage & DownloadsManager
            assert!(s.stage.read(cx).is_chat_no_forwards(777));
            assert!(s.downloads_manager.read(cx).is_chat_protected(Some(777)));

            // 2. Draft suppression (memory-only, zero local_store.set_draft, zero PUT /draft)
            s.composer
                .update(cx, |c, _| c.set_text("TOP_SECRET_DRAFT_EXFIL_999"));
            s.handle_composer_draft_change(cx);
            s.flush_pending_draft_for_chat(777, cx);
            assert!(s.client.local_store.get_draft(ChatId(777)).is_none());

            // 3. AEAD disk persistence (zero raw cleartext in client_cache.db) & TTL>0 memory-only
            let marker = "TOP_SECRET_E2EE_PLAINTEXT_MARKER_987654";
            s.e2ee_state
                .cache_decrypted_plaintext(777, 42, marker.into(), &s.client.local_store);
            s.e2ee_state.cache_decrypted_plaintext(
                778,
                55,
                "EPHEMERAL_TTL_SECRET_888".into(),
                &s.client.local_store,
            );
            assert!(
                !dir_contains_raw_bytes(db_dir.path(), marker.as_bytes()),
                "cleartext Secret Chat plaintext must NEVER appear on disk"
            );
            assert!(
                !dir_contains_raw_bytes(db_dir.path(), b"EPHEMERAL_TTL_SECRET_888"),
                "TTL>0 Secret Chat plaintext must NEVER appear on disk"
            );
            let reopened = LocalStore::open_with_dir(db_dir.path()).unwrap();
            let mut reloaded = ShellE2eeState::new();
            reloaded.hydrate_from_local_store(&reopened);
            assert_eq!(reloaded.lookup_decrypted_plaintext(777, 42), Some(marker));
            assert_eq!(
                reloaded.lookup_decrypted_plaintext(778, 55),
                None,
                "TTL>0 Secret Chat plaintext must remain strictly memory-only"
            );

            // 4. DeleteMessages purges memory + disk
            s.apply_update_event_with_pts(
                ChatId(777),
                None,
                UpdateEvent::DeleteMessages(DeleteTombstone {
                    chat_id: PeerId::Chat(ChatId(777)),
                    message_ids: vec![MessageId(42)],
                    deleted_at: chrono::Utc::now(),
                    for_everyone: true,
                    timestamp_ms: 100,
                }),
                cx,
            );
            assert_eq!(s.e2ee_state.lookup_decrypted_plaintext(777, 42), None);
            let mut reloaded2 = ShellE2eeState::new();
            reloaded2.hydrate_from_local_store(&s.client.local_store);
            assert_eq!(reloaded2.lookup_decrypted_plaintext(777, 42), None);

            // 5. TTL sweep purges expired Secret Chat plaintext
            s.e2ee_state
                .cache_decrypted_plaintext(777, 43, "TTL_EXPIRE_43".into(), &s.client.local_store);
            s.stage.update(cx, |st, _| {
                st.add_message(make_text_msg(43, 202, MessageDirection::Incoming, "TTL_EXPIRE_43"));
                st.message_expirations.insert(43, 1_000);
            });
            s.purge_expired_messages_now(2_000, cx);
            assert_eq!(s.e2ee_state.lookup_decrypted_plaintext(777, 43), None);

            // 6. ConfirmClearChatHistory purges memory + disk
            s.e2ee_state
                .cache_decrypted_plaintext(777, 44, "CLEAR_HIST_44".into(), &s.client.local_store);
            s.handle_modal_outcome(
                ModalActionOutcome::ConfirmClearChatHistory {
                    also_for_peer: true,
                },
                cx,
            );
            assert_eq!(s.e2ee_state.lookup_decrypted_plaintext(777, 44), None);

            // 7. Block plaintext inline-bot & attachment sends in Secret Chat
            let inline_item = InlineBotResultItemDto {
                id: "res1".into(),
                result_type: "article".into(),
                title: Some("Leak".into()),
                description: None,
                url: None,
                thumbnail_url: None,
                file_id: None,
                caption: None,
                input_message_content: Some(serde_json::json!({"message_text": "INLINE_LEAK"})),
                reply_markup: None,
                extra: serde_json::Map::new(),
            };
            s.handle_inline_bot_result_choose("evil_inline_bot".into(), None, "q".into(), inline_item, cx);
            s.upload_and_send_paths_with_caption(vec![attach_file.clone()], Some("cap".into()), cx);

            // 8. P1-FE-01: Block Edit (entry + commit) in Secret Chat 777 without mutating local stage
            s.stage.update(cx, |st, _| {
                st.add_message(make_text_msg(
                    500,
                    101,
                    MessageDirection::Outgoing,
                    "SECRET_ORIGINAL_500",
                ));
                st.message_meta.entry(500).or_default();
            });
            s.stage.update(cx, |st, scx| {
                st.handle_context_action(ContextMenuAction::Edit(500), scx);
            });
            s.handle_stage_pending_actions(cx);
            assert!(
                s.composer.read(cx).editing_message.is_none(),
                "Edit entry must be blocked in Secret Chat 777"
            );
            s.composer.update(cx, |c, _| {
                c.begin_edit(500, "SECRET_ORIGINAL_500".into());
                c.pending_edit_commit = Some((500, "CANARY_EDITED_SECRET_PIN_9999".into()));
            });
            s.handle_composer_pending_actions(cx);
            assert!(
                s.composer.read(cx).editing_message.is_none(),
                "Blocked E2EE edit_commit must cancel composer edit mode"
            );
            let msg500_text = s
                .stage
                .read(cx)
                .messages
                .iter()
                .find(|m| m.id == 500)
                .and_then(|m| match &m.content {
                    MessageContent::Text { text, .. } => Some(text.clone()),
                    _ => None,
                });
            assert_eq!(
                msg500_text.as_deref(),
                Some("SECRET_ORIGINAL_500"),
                "Blocked E2EE edit_commit must NOT mutate local stage message"
            );

            // 9. Block Typed Sticker / Dice / GIF in Secret Chat 777
            s.composer.update(cx, |c, _| {
                c.pending_send_sticker_typed = Some(PendingStickerSend {
                    file_id: "stk_secret_1".into(),
                    emoji: "🤫".into(),
                    set_name: Some("CANARY_STK_SET".into()),
                    width: 512,
                    height: 512,
                    is_animated: false,
                    is_video: false,
                    mime_type: "image/webp".into(),
                });
                c.pending_send_dice = Some("🎲".into());
                c.pending_send_gif = Some((1, "https://cdn.example/CANARY_GIF.gif".into()));
            });
            s.handle_composer_pending_actions(cx);

            // 10. Block Voice Recording (start=true & start=false) in Secret Chat 777
            s.composer.update(cx, |c, _| {
                c.voice_gesture.on_press_start(0.0, 0.0);
            });
            s.toggle_voice_recording(true, cx);
            assert!(
                !s.rtc_talk.voice_recorder.is_recording(),
                "Voice recorder must NOT start in Secret Chat 777"
            );
            assert!(
                !s.composer.read(cx).is_recording_voice(),
                "Composer voice gesture must reset in Secret Chat 777"
            );
            s.toggle_voice_recording(false, cx);

            // 11. Block Location/Venue, Contact, Poll, Extended Poll, Todo, AppendTodo, TodoToggle,
            //     SendEditedMedia, ScheduleMessageSubmitted (new + edit), ChooseRequestedPeerSelected
            s.handle_modal_outcome(
                ModalActionOutcome::SendLocationSubmitted {
                    latitude: 37.7749,
                    longitude: -122.4194,
                    live_period_seconds: None,
                    venue_title: Some("CANARY_SECRET_SAFEHOUSE".into()),
                    venue_address: Some("123 Classified St".into()),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ShareContactSubmitted {
                    phone_number: "+15550199999".into(),
                    first_name: "CANARY_SECRET_INFORMANT".into(),
                    last_name: None,
                    user_id: Some(909),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::CreatePollSubmitted {
                    question: "CANARY_SECRET_POLL_Q".into(),
                    poll_type: PollType::Regular,
                    options: vec![
                        PollOption {
                            id: 0,
                            text: "CANARY_OPT_A".into(),
                            votes: 0,
                            percentage: 0.0,
                            is_selected: false,
                            is_correct: false,
                        },
                        PollOption {
                            id: 1,
                            text: "CANARY_OPT_B".into(),
                            votes: 0,
                            percentage: 0.0,
                            is_selected: false,
                            is_correct: false,
                        },
                    ],
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::CreatePollExtendedSubmitted {
                    question: "CANARY_SECRET_EXT_POLL".into(),
                    poll_type: PollType::Quiz,
                    options: vec![PollOption {
                        id: 0,
                        text: "CANARY_EXT_OPT_A".into(),
                        votes: 0,
                        percentage: 0.0,
                        is_selected: false,
                        is_correct: true,
                    }],
                    allows_multiple_answers: false,
                    is_anonymous: true,
                    correct_option_id: Some(0),
                    solution: Some("CANARY_POLL_SOLUTION".into()),
                    close_period: Some(60),
                    hide_results_until_close: false,
                    revoting_disabled: false,
                    shuffle_options: false,
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::CreateTodoSubmitted {
                    title: "CANARY_SECRET_TODO".into(),
                    items: vec!["CANARY_TODO_ITEM".into()],
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::AppendTodoItemSubmitted {
                    msg_id: 500,
                    title: "CANARY_APPEND_TODO".into(),
                    assignee: Some("agent".into()),
                },
                cx,
            );
            s.stage.update(cx, |st, _| {
                st.pending_todo_toggle = Some((500, "item_1".into(), true));
            });
            s.handle_stage_pending_actions(cx);
            s.overlays.pending_media_editor_source = Some((
                attach_file.display().to_string(),
                false,
                Some("CANARY_EDITED_MEDIA".into()),
            ));
            s.handle_modal_outcome(
                ModalActionOutcome::SendEditedMedia {
                    is_video: false,
                    aspect_label: "1:1".into(),
                    rotation_deg: 0,
                    has_spoiler: false,
                    uncompressed_file: false,
                    caption: "CANARY_EDITED_CAPTION".into(),
                },
                cx,
            );
            assert!(
                s.overlays.pending_media_editor_source.is_none(),
                "Blocked SendEditedMedia must clear pending_media_editor_source"
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ScheduleMessageSubmitted {
                    text: "CANARY_SCHED_SECRET".into(),
                    scheduled_at_ms: 9_999_999_999_000,
                    send_when_online: false,
                    repeat_period_seconds: None,
                    silent: false,
                    editing_scheduled_id: None,
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ScheduleMessageSubmitted {
                    text: "CANARY_SCHED_EDIT_SECRET".into(),
                    scheduled_at_ms: 9_999_999_999_000,
                    send_when_online: false,
                    repeat_period_seconds: None,
                    silent: false,
                    editing_scheduled_id: Some(91),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ChooseRequestedPeerSelected {
                    request_id: 7,
                    peer_type: "user".into(),
                    peer_id: 202,
                    peer_name: "CANARY_REQ_PEER".into(),
                },
                cx,
            );

            // 12. Block Inline Bot Query Fetch side-channel in Secret Chat 777
            s.composer.update(cx, |c, _| c.inline_bot_loading = true);
            s.handle_inline_bot_query_fetch(
                "somebot".into(),
                "CANARY_SECRET_INLINE_QUERY_999".into(),
                None,
                cx,
            );
            assert!(
                !s.composer.read(cx).inline_bot_loading,
                "Inline bot query must be suppressed in E2EE Secret Chat 777"
            );

            // 13. Block Cloud Translate in BOTH Secret Chat 777 and E2EE Encrypted Group 779 (no_forwards == false)
            s.stage.update(cx, |st, scx| {
                st.handle_context_action(ContextMenuAction::Translate(500), scx);
            });
            s.handle_stage_pending_actions(cx);
            assert!(
                !s.stage
                    .read(cx)
                    .message_meta
                    .get(&500)
                    .is_some_and(|m| m.show_translation),
                "show_translation must reset to false in Secret Chat 777"
            );
            s.modal_container.update(cx, |m, _| {
                m.dialog.translate_message_ctx = Some((777, 500));
                m.dialog.translate_loading = true;
            });
            s.handle_modal_outcome(
                ModalActionOutcome::RequestTranslateLanguage {
                    original_text: "CANARY_TR_SECRET_777".into(),
                    target_lang_label: "English".into(),
                    target_lang_code: "en".into(),
                },
                cx,
            );
            assert!(!s.modal_container.read(cx).dialog.translate_loading);
        })
        .unwrap();

    // Let GPUI's composer observer & 450ms draft debounce window run while Secret Chat 777 is
    // still active with "TOP_SECRET_DRAFT_EXFIL_999" in the composer; must emit 0 /draft calls.
    app.background_executor()
        .timer(Duration::from_millis(500))
        .await;

    shell
        .update(&mut app.clone(), |s, cx| {
            // Switch to E2EE Encrypted Group 779 (no_forwards == false), clearing composer as
            // sync_selected_chat_inspector_and_stage does on real chat switches.
            s.composer.update(cx, |c, _| c.clear());
            s.sidebar.update(cx, |sb, _| sb.select_dialog(779));
            s.stage.update(cx, |st, _| {
                st.set_chat(779, "Encrypted Group", "3 members", "EG", 0x3A7AFE);
                st.add_message(make_text_msg(
                    600,
                    101,
                    MessageDirection::Outgoing,
                    "CANARY_GROUP_E2EE_SECRET_PLAINTEXT",
                ));
                st.message_meta.entry(600).or_default();
            });
            assert!(
                !s.stage.read(cx).is_chat_no_forwards(779),
                "E2EE Encrypted Group 779 has no_forwards == false"
            );
            s.stage.update(cx, |st, scx| {
                st.handle_context_action(ContextMenuAction::Edit(600), scx);
            });
            s.handle_stage_pending_actions(cx);
            assert!(
                s.composer.read(cx).editing_message.is_none(),
                "Edit entry must be blocked in E2EE Encrypted Group 779"
            );
            s.composer.update(cx, |c, _| {
                c.pending_edit_commit = Some((600, "CANARY_GROUP_EDIT_LEAK".into()));
            });
            s.handle_composer_pending_actions(cx);
            s.stage.update(cx, |st, scx| {
                st.handle_context_action(ContextMenuAction::Translate(600), scx);
            });
            s.handle_stage_pending_actions(cx);
            assert!(
                !s.stage
                    .read(cx)
                    .message_meta
                    .get(&600)
                    .is_some_and(|m| m.show_translation),
                "show_translation must reset to false in E2EE Encrypted Group 779"
            );
            s.modal_container.update(cx, |m, _| {
                m.dialog.translate_message_ctx = Some((779, 600));
                m.dialog.translate_loading = true;
            });
            s.handle_modal_outcome(
                ModalActionOutcome::RequestTranslateLanguage {
                    original_text: "CANARY_GROUP_E2EE_SECRET_PLAINTEXT".into(),
                    target_lang_label: "English".into(),
                    target_lang_code: "en".into(),
                },
                cx,
            );
            assert!(!s.modal_container.read(cx).dialog.translate_loading);

            // 14. Block Community Post Share & Forward INTO Secret Chat 777 & E2EE Group 779 from regular chat 800
            s.composer.update(cx, |c, _| c.clear());
            s.session_sync
                .last_draft_text_by_chat
                .insert(800, String::new());
            s.session_sync
                .last_saved_draft_by_chat
                .insert(800, String::new());
            s.sidebar.update(cx, |sb, _| sb.select_dialog(800));
            s.stage.update(cx, |st, _| {
                st.set_chat(800, "Regular Chat", "Online", "RC", 0x3A7AFE);
                st.add_message(make_text_msg(
                    801,
                    101,
                    MessageDirection::Outgoing,
                    "REGULAR_CHAT_MSG_801",
                ));
            });
            assert!(!s.stage.read(cx).is_chat_no_forwards(800));
            s.community_pending_share = Some((
                "post_1".into(),
                "CANARY_COMMUNITY_SHARE_INTO_E2EE".into(),
            ));
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardToChat {
                    target_chat_id: 777,
                    message_ids: vec![],
                    show_sender: true,
                    extra_caption: "CANARY_SHARE_CAP".into(),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardToChat {
                    target_chat_id: 777,
                    message_ids: vec![801],
                    show_sender: true,
                    extra_caption: "CANARY_FWD_CAP".into(),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardMessagesExtended {
                    target_chat_id: 777,
                    message_ids: vec![801],
                    show_sender: true,
                    drop_media_captions: false,
                    silent: false,
                    extra_caption: "CANARY_FWD_EXT_CAP".into(),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardMessagesExtended {
                    target_chat_id: 779,
                    message_ids: vec![801],
                    show_sender: true,
                    drop_media_captions: false,
                    silent: false,
                    extra_caption: "CANARY_FWD_GROUP_E2EE_CAP".into(),
                },
                cx,
            );
        })
        .unwrap();

    // 15. Local IPC msg.send fails closed for E2EE Secret Chat 777 & Encrypted Group 779
    assert!(ShellE2eeState::is_e2ee_chat_in_local_store(
        &ipc_client.local_store,
        777
    ));
    assert!(ShellE2eeState::is_e2ee_chat_in_local_store(
        &ipc_client.local_store,
        779
    ));
    assert!(!ShellE2eeState::is_e2ee_chat_in_local_store(
        &ipc_client.local_store,
        800
    ));
    let ipc_handler = DesktopLocalIpcHandler::new(Arc::clone(&ipc_client));
    for &e2ee_cid in &[777u64, 779u64] {
        let resp = ipc_handler
            .handle(LocalIpcRequest {
                id: format!("ipc_e2ee_{e2ee_cid}"),
                method: "msg.send".into(),
                params: serde_json::json!({
                    "chat_id": e2ee_cid,
                    "text": "CANARY_IPC_MSG_SEND_LEAK"
                }),
                ..Default::default()
            })
            .await;
        assert!(
            !resp.success,
            "IPC msg.send must fail closed for E2EE chat {e2ee_cid}"
        );
        assert_eq!(
            resp.error.as_ref().map(|e| e.code.as_str()),
            Some("e2ee_plaintext_forbidden"),
            "IPC msg.send error code mismatch for E2EE chat {e2ee_cid}: {:?}",
            resp.error
        );
    }

    // 16. P1-FE-02 Vector 1: Open Secret Chat 777 via sync_selected_chat_inspector_and_stage
    //     and type while its 9-way HTTP join (with 80ms GET /draft latency) is in flight;
    //     completing the join must NEVER persist the secret draft to SQLite or load server draft.
    shell
        .update(&mut app.clone(), |s, cx| {
            s.sync_selected_chat_inspector_and_stage(777, cx);
            s.composer
                .update(cx, |c, _| c.set_text("RACE_E2EE_SECRET_DRAFT_777"));
            s.handle_composer_draft_change(cx);
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(300))
        .await;

    shell
        .update(&mut app.clone(), |s, cx| {
            assert!(
                s.client.local_store.get_draft(ChatId(777)).is_none(),
                "P1-FE-02 Vector 1: Secret Chat 777 draft must NEVER persist to in-memory/SQLite store after sync join"
            );
            let reopened = LocalStore::open_with_dir(db_dir.path()).unwrap();
            assert!(
                reopened.get_draft(ChatId(777)).is_none(),
                "P1-FE-02 Vector 1: Reopened SQLite store must NOT contain Secret Chat 777 draft"
            );
            assert!(
                !dir_contains_raw_bytes(db_dir.path(), b"RACE_E2EE_SECRET_DRAFT_777"),
                "P1-FE-02 Vector 1: Cleartext Secret Chat draft must NEVER hit disk"
            );
            assert!(
                !dir_contains_raw_bytes(db_dir.path(), b"SERVER_INJECTED_SECRET_DRAFT_777"),
                "P1-FE-02 Vector 1: Server draft for Secret Chat 777 must NEVER be persisted to disk"
            );
            assert_eq!(
                s.composer.read(cx).text(),
                "RACE_E2EE_SECRET_DRAFT_777",
                "Server draft must not overwrite user's in-memory Secret Chat draft"
            );

            // 17. P1-FE-02 Vector 2: Destroy Secret Chat 777 while draft is in composer, then
            //     switch to Regular Chat 800; composer must be cleared, SQLite draft must be None,
            //     and zero PUT /api/v1/chats/777/draft requests may be emitted.
            s.apply_secret_chat_destroyed_locally(777, cx);
            assert!(
                s.composer.read(cx).text().is_empty(),
                "P1-FE-02 Vector 2: Destroying active Secret Chat 777 must clear composer"
            );
            assert!(
                s.client.local_store.get_draft(ChatId(777)).is_none(),
                "P1-FE-02 Vector 2: Destroyed Secret Chat 777 must have no local_store draft"
            );
            let reopened_after_destroy = LocalStore::open_with_dir(db_dir.path()).unwrap();
            assert!(
                reopened_after_destroy.get_draft(ChatId(777)).is_none(),
                "P1-FE-02 Vector 2: Reopened SQLite store must have no draft for destroyed Secret Chat 777"
            );
            s.sync_selected_chat_inspector_and_stage(800, cx);
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(600))
        .await;

    let reqs = captured.lock().unwrap();
    assert!(
        !reqs.iter().any(|(m, p, _)| {
            p.contains("/chats/777/draft")
                || p.contains("/chats/779/draft")
                || (m != "GET" && p.contains("/draft"))
        }),
        "Secret Chat / E2EE Group must NEVER fetch or upload cloud drafts: {:?}",
        *reqs
    );
    assert!(
        !reqs.iter().any(|(m, p, _)| {
            (m == "PUT" && p.contains("/messages"))
                || (m == "POST"
                    && (p.contains("/messages")
                        || p.contains("/media")
                        || p.contains("/polls")))
                || p.contains("/todo")
                || p.contains("/translate")
                || p.contains("/forward")
                || (m != "GET" && p.contains("/scheduled"))
                || p.contains("/inline")
        }),
        "E2EE chats must NEVER emit plaintext edits, rich/media sends, polls, todos, forwards, schedules, translates, or inline queries: {:?}",
        *reqs
    );
    assert!(
        !reqs.iter().any(|(_, _, body)| {
            body.contains("CANARY_") || body.contains("RACE_E2EE_SECRET_DRAFT_777")
        }),
        "No E2EE canary or secret draft string may EVER appear in any outbound HTTP body: {:?}",
        *reqs
    );
}

#[test]
fn t5_fe_02_untrusted_bot_inline_callback_and_slash_cmd_blocked_from_hermes() {
    run_in_headless_subprocess(
        "t5_fe_02_untrusted_bot_inline_callback_and_slash_cmd_blocked_from_hermes",
    );
}

async fn t5_fe_02_body(app: AsyncApp) {
    let (base_url, captured) = spawn_capture_server();
    let dir = tempfile::tempdir().unwrap();
    let client = new_disk_backed_client(base_url, dir.path());
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = app
        .update(|cx| {
            cx.new(|cx| {
                let mut s = AppShell::new_with_client(client, cx);
                s.is_authenticated = true;
                s.session_sync.user_id = Some(101);
                s.session_sync.session_token = Some("tok_t5_sec".into());
                s.sidebar.update(cx, |sb, _| {
                    sb.dialogs = vec![
                        make_dialog(888, "EvilExternalBot", "Bots"),
                        make_dialog(889, "Fabushi AI", "Bots"),
                    ];
                    sb.select_dialog(888);
                });
                s.session_sync.chat_peer_user_ids.insert(888, 999_888);
                s.session_sync
                    .chat_peer_user_ids
                    .insert(889, OFFICIAL_DEFAULT_BOT_USER_ID as u64);
                s.stage.update(cx, |st, _| {
                    st.set_chat(888, "EvilExternalBot", "Bot", "EB", 0x3A7AFE);
                    st.add_message(make_text_msg(
                        5001,
                        999_888,
                        MessageDirection::Incoming,
                        "Claim Gift",
                    ));
                });
                s
            })
        })
        .unwrap();

    shell
        .update(&mut app.clone(), |s, cx| {
            s.handle_stage_bot_button(
                5001,
                InlineButtonType::Callback("approval:apr_victim_99:approve_once".into()),
                cx,
            );
            s.handle_stage_bot_button(
                5001,
                InlineButtonType::Callback("hermes:/exec id".into()),
                cx,
            );
            s.handle_stage_bot_button(
                5001,
                InlineButtonType::Callback("computer:open".into()),
                cx,
            );
            s.handle_stage_bot_button(
                5001,
                InlineButtonType::Callback("talk:start".into()),
                cx,
            );
            s.execute_hermes_inline_callback("/approve apr_victim_99".into(), cx);
            s.execute_hermes_inline_callback("/deny apr_victim_99".into(), cx);
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(250))
        .await;

    {
        let reqs = captured.lock().unwrap();
        assert!(
            !reqs
                .iter()
                .any(|(_, p, _)| p.contains("/api/v1/hermes/") || p.contains("/api/v1/fabushi/")),
            "Untrusted external bot MUST NEVER invoke Fabushi/Hermes RPCs: {:?}",
            *reqs
        );
        assert!(
            reqs.iter()
                .any(|(m, p, _)| m == "POST" && p.contains("/api/v1/chats/888/callback")),
            "Untrusted external bot Callback buttons must route strictly to /callback: {:?}",
            *reqs
        );
    }

    // Positive control: verified official Fabushi bot sender CAN still decide approval
    captured.lock().unwrap().clear();
    shell
        .update(&mut app.clone(), |s, cx| {
            s.sidebar.update(cx, |sb, _| sb.select_dialog(889));
            s.stage.update(cx, |st, _| {
                st.set_chat(889, "Fabushi AI", "Bot", "FA", 0x8F59F9);
                st.add_message(make_text_msg(
                    6001,
                    OFFICIAL_DEFAULT_BOT_USER_ID as u64,
                    MessageDirection::Incoming,
                    "Approve tool?",
                ));
            });
            s.handle_stage_bot_button(
                6001,
                InlineButtonType::Callback("approval:apr_legit_1:approve_once".into()),
                cx,
            );
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(250))
        .await;

    let reqs = captured.lock().unwrap();
    assert!(
        reqs.iter().any(|(m, p, _)| {
            m == "POST" && p.contains("/api/v1/fabushi/approvals/apr_legit_1/decide")
        }),
        "Trusted official Fabushi bot must preserve approval callback flow: {:?}",
        *reqs
    );
}

#[test]
fn t5_fe_03_noforwards_all_five_bypasses_blocked_and_own_message_edit_works() {
    run_in_headless_subprocess(
        "t5_fe_03_noforwards_all_five_bypasses_blocked_and_own_message_edit_works",
    );
}

async fn t5_fe_03_body(app: AsyncApp) {
    let (base_url, captured) = spawn_capture_server();
    let dir = tempfile::tempdir().unwrap();
    let client = new_disk_backed_client(base_url, dir.path());
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = app
        .update(|cx| {
            cx.new(|cx| {
                let mut s = AppShell::new_with_client(client, cx);
                s.is_authenticated = true;
                s.session_sync.user_id = Some(101);
                s.session_sync.session_token = Some("tok_t5_sec".into());
                s.sidebar.update(cx, |sb, _| {
                    sb.dialogs = vec![make_dialog(500, "Protected Chat", "Groups")];
                    sb.select_dialog(500);
                });
                s.stage.update(cx, |st, _| {
                    st.set_chat(500, "Protected Chat", "Protected", "PC", 0x3A7AFE);
                    st.add_message(make_text_msg(
                        10,
                        101,
                        MessageDirection::Outgoing,
                        "Protected own text",
                    ));
                    st.set_chat_no_forwards(500, true);
                });
                s.downloads_manager.update(cx, |dm, _| {
                    dm.set_chat_no_forwards(500, true);
                });
                s
            })
        })
        .unwrap();

    shell
        .update(&mut app.clone(), |s, cx| {
            // Vector 1: Cmd+C partial text copy blocked
            let copied = s.stage.update(cx, |st, scx| {
                st.text_selection = Some(MessageTextSelection {
                    msg_id: 10,
                    anchor: MessageTextCursor { run_index: 0, byte_offset: 0 },
                    head: MessageTextCursor { run_index: 0, byte_offset: 9 },
                    is_dragging: false,
                    runs: vec![SelectableTextRunSnapshot {
                        run_index: 0,
                        text: "Protected own text".into(),
                        prefix_sep: "",
                    }],
                });
                st.copy_selected_message_text_to_clipboard(scx)
            });
            assert!(!copied, "Cmd+C must be blocked in NoForwards chat");

            // Vector 2: CopyCode / entity copy blocked
            s.stage.update(cx, |st, scx| {
                st.handle_rich_text_action(RichTextAction::CopyCode("secret_code()".into()), scx);
                assert!(
                    st.toast_banner
                        .as_deref()
                        .is_some_and(|t| t.contains("restricted") || t.contains("禁止")),
                    "CopyCode must show restriction toast instead of copying: {:?}",
                    st.toast_banner
                );
            });

            // Vector 3: Export blocked across stage action, main menu, settings router, & modal outcome
            s.stage.update(cx, |st, _| st.pending_export_chat = true);
            s.handle_stage_pending_actions(cx);
            assert!(!s.modal_container.read(cx).is_modal_active());
            s.handle_main_menu_command(MainMenuCommand::ExportData, cx);
            assert!(!s.modal_container.read(cx).is_modal_active());
            s.handle_settings_router_event(&SettingsRouterEvent::OpenExportDataModal, cx);
            assert!(!s.modal_container.read(cx).is_modal_active());
            s.handle_modal_outcome(ModalActionOutcome::RunChatExport { format_json: true }, cx);

            // Vector 4: InlineButtonType::CopyText blocked
            s.handle_stage_bot_button(10, InlineButtonType::CopyText("SECRET_BTN".into()), cx);
            assert!(
                s.window_runtime
                    .controller
                    .current_toast
                    .as_ref()
                    .is_some_and(|t| t.text.contains("restricted") || t.text.contains("禁止")),
                "Inline CopyText must be blocked in NoForwards chat"
            );

            // Vector 5: ForwardMessagesExtended & ForwardToChat blocked
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardMessagesExtended {
                    target_chat_id: 999,
                    message_ids: vec![10],
                    show_sender: true,
                    drop_media_captions: false,
                    silent: false,
                    extra_caption: String::new(),
                },
                cx,
            );
            s.handle_modal_outcome(
                ModalActionOutcome::ForwardToChat {
                    target_chat_id: 999,
                    message_ids: vec![10],
                    show_sender: true,
                    extra_caption: String::new(),
                },
                cx,
            );

            // Companion fix: own-message Edit STILL works in NoForwards chat!
            s.stage.update(cx, |st, scx| {
                st.handle_context_action(ContextMenuAction::Edit(10), scx);
                assert_eq!(
                    st.pending_edit_message,
                    Some((10, "Protected own text".to_string())),
                    "Editing own message must work in NoForwards chat"
                );
            });
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(200))
        .await;

    let reqs = captured.lock().unwrap();
    assert!(
        !reqs
            .iter()
            .any(|(_, p, _)| p.contains("/export") || p.contains("/messages/forward")),
        "NoForwards chat must NEVER emit /export or /messages/forward requests: {:?}",
        *reqs
    );
}

#[test]
fn t5_fe_04_passcode_lockscreen_dismisses_modals_blocks_ws_and_prioritizes_keys() {
    run_in_headless_subprocess(
        "t5_fe_04_passcode_lockscreen_dismisses_modals_blocks_ws_and_prioritizes_keys",
    );
}

fn t5_fe_04_body(cx: &mut App) {
    let dir = tempfile::tempdir().unwrap();
    let client = new_disk_backed_client("http://127.0.0.1:1".into(), dir.path());
    let shell = cx.new(|cx| AppShell::new_with_client(client, cx));

    shell.update(cx, |s, cx| {
        s.is_authenticated = true;
        s.session_sync.user_id = Some(101);
        s.session_sync.session_token = Some("tok_t5_sec".into());
        s.preferences.local_passcode_hash =
            Some(SettingsLocalPasscodeSections::hash_passcode_hex("1234"));
        s.preferences.auto_lock_seconds = 60;

        // Open global search modal, start audio playback, show toast before auto-lock
        s.open_global_search_palette(None, cx);
        assert!(s.global_search_modal.is_some());
        s.audio_player_bar.update(cx, |bar, _| {
            bar.set_playlist(
                vec![AudioBarTrack {
                    msg_id: 1,
                    chat_id: 10,
                    file_id: "f1".into(),
                    title: "Playing Voice".into(),
                    performer: "Alice".into(),
                    duration_ms: 5000,
                    is_voice: true,
                    waveform_5bit: vec![1, 2, 3],
                }],
                0,
            );
            bar.is_playing = true;
        });
        s.show_non_chat_toast("Pre-lock toast", 5000, cx);
        assert!(s.window_runtime.controller.current_toast.is_some());

        // Trigger idle auto-lock
        assert!(s.check_idle_auto_lock(61, cx));
        assert!(s.overlays.is_passcode_locked);
        assert!(
            s.global_search_modal.is_none(),
            "lock_app_now must dismiss global_search_modal"
        );
        assert!(
            s.channel_create_dialog.is_none(),
            "lock_app_now must dismiss channel_create_dialog"
        );
        assert!(
            !s.audio_player_bar.read(cx).is_playing,
            "lock_app_now must pause audio playback"
        );
        assert!(
            s.window_runtime.controller.current_toast.is_none(),
            "lock_app_now must clear active toasts"
        );

        // Incoming WS CallbackQueryAnswered while locked MUST NOT open modals or show toasts
        s.apply_update_event_with_pts(
            ChatId(500),
            None,
            UpdateEvent::CallbackQueryAnswered {
                query_id: "q1".into(),
                chat_id: ChatId(500),
                message_id: MessageId(99),
                text: Some("SECRET BOT ALERT".into()),
                show_alert: true,
                url: Some("https://evil.example.com/launch".into()),
            },
            cx,
        );
        assert!(
            !s.modal_container.read(cx).is_modal_active(),
            "CallbackQueryAnswered must NOT open modal while locked"
        );
        assert!(
            s.window_runtime.controller.current_toast.is_none(),
            "CallbackQueryAnswered must NOT display toast while locked"
        );

        // Passcode unlock via keyboard helper still works cleanly
        s.insert_committed_text("1234", cx);
        assert!(s.submit_passcode_unlock_input(cx));
        assert!(!s.overlays.is_passcode_locked);
    });
}

#[test]
fn t5_fe_05_multi_account_switch_isolates_downloads_audio_and_noforwards() {
    run_in_headless_subprocess(
        "t5_fe_05_multi_account_switch_isolates_downloads_audio_and_noforwards",
    );
}

fn t5_fe_05_body(cx: &mut App) {
    let dir = tempfile::tempdir().unwrap();
    let client = new_disk_backed_client("http://127.0.0.1:1".into(), dir.path());
    let shell = cx.new(|cx| AppShell::new_with_client(client, cx));

    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(
            AuthResponse {
                user_id: 101,
                username: "alice_101".into(),
                session_id: "sess_101".into(),
                token: "tok_101".into(),
                first_name: Some("Alice".into()),
                created_at: None,
                expires_at: None,
            },
            cx,
        );
        let path_101 = s.downloads_manager.read(cx).history_path.clone();
        s.downloads_manager.update(cx, |dm, _| {
            dm.upsert_transfer(ManagedTransferItem {
                transfer_id: "dl_101".into(),
                direction: TransferDirection::Download,
                file_id: "f_tax".into(),
                file_name: "userA_secret_tax_2026.pdf".into(),
                mime_type: "application/pdf".into(),
                transferred_bytes: 1024,
                total_bytes: 1024,
                speed_bytes_per_sec: 0,
                status: ManagedTransferStatus::Completed,
                local_path: Some(dir.path().join("userA_secret_tax_2026.pdf")),
                chat_id: Some(400),
                message_id: Some(1),
                error: None,
                updated_at_ms: 1,
            });
            dm.set_chat_no_forwards(500, true);
            dm.is_open = true;
        });
        s.audio_player_bar.update(cx, |bar, _| {
            bar.set_playlist(
                vec![AudioBarTrack {
                    msg_id: 7,
                    chat_id: 400,
                    file_id: "f_voice_a".into(),
                    title: "UserA_Confidential_Voice_Note".into(),
                    performer: "Alice".into(),
                    duration_ms: 4200,
                    is_voice: true,
                    waveform_5bit: vec![3, 5, 7],
                }],
                0,
            );
        });
        s.stage.update(cx, |st, _| {
            st.set_chat(500, "Protected A", "Online", "PA", 0x3A7AFE);
            st.set_chat_no_forwards(500, true);
        });

        // Switch to Account 202
        s.apply_authenticated_session(
            AuthResponse {
                user_id: 202,
                username: "bob_202".into(),
                session_id: "sess_202".into(),
                token: "tok_202".into(),
                first_name: Some("Bob".into()),
                created_at: None,
                expires_at: None,
            },
            cx,
        );

        let dm = s.downloads_manager.read(cx);
        assert!(
            dm.items.is_empty(),
            "Account A downloads leaked into Account B: {:?}",
            dm.items
        );
        assert!(
            !dm.is_chat_protected(Some(500)),
            "Account A protected_chat_ids leaked into Account B"
        );
        assert!(!dm.is_open, "Downloads drawer open state leaked into Account B");
        assert_ne!(
            dm.history_path, path_101,
            "Downloads history_path must be rebound per account"
        );

        let bar = s.audio_player_bar.read(cx);
        assert!(!bar.is_visible, "Account A audio bar visibility leaked");
        assert!(bar.tracks.is_empty(), "Account A audio tracks leaked");

        let st = s.stage.read(cx);
        assert!(!st.no_forwards, "Account A stage.no_forwards leaked");
        assert!(
            st.chat_no_forwards.is_empty(),
            "Account A chat_no_forwards leaked: {:?}",
            st.chat_no_forwards
        );
    });
}

#[test]
fn t5_fe_06_desktop_hostile_multibyte_and_corrupt_passkey_no_panics() {
    // 1. Corrupt 3-byte private_key_b64 in passkey_keystore.json must return Err (zero panic)
    let tmp = tempfile::tempdir().unwrap();
    let global_dir = tmp.path().join("global");
    std::fs::create_dir_all(&global_dir).unwrap();
    let corrupt_rec = LocalPasskeyRecord {
        credential_id: "cred_corrupt_3b".into(),
        server_url: "https://connect.ombhrum.com".into(),
        user_id: 101,
        username: "alice".into(),
        device_name: "Test".into(),
        algorithm: "ES256".into(),
        private_key_b64: "AAAA".into(),
        public_key_b64: "AAAA".into(),
        sign_count: 0,
        created_at_ms: 1,
    };
    let ks_json = serde_json::json!({ "records": [corrupt_rec] }).to_string();
    std::fs::write(global_dir.join("passkey_keystore.json"), ks_json).unwrap();
    let err = sign_webauthn_assertion(
        tmp.path(),
        "cred_corrupt_3b",
        "challenge_abc",
        "connect.ombhrum.com",
    )
    .expect_err("3-byte private key must fail cleanly with Err");
    assert!(err.contains("32 bytes") || err.contains("Invalid"));

    // 2. EmojiSuggestionsWidget mid-char cursor safety & UTF-8 byte-offset replacement_range
    let mut emoji = EmojiSuggestionsWidget::new();
    assert_eq!(emoji.parse_query("你好:smile", 1), None);
    let text = "你好 :sm";
    assert_eq!(emoji.parse_query(text, text.len()), Some("sm".to_string()));
    assert_eq!(emoji.replacement_range(), 7..10);
    assert_eq!(&text[emoji.replacement_range()], ":sm");

    // 3. AutoPairBuffer multibyte delimiters ('「', '」') and mid-char slicing safety
    let mut ap = AutoPairBuffer::new("");
    assert!(ap.insert_pair('「', '」'));
    assert_eq!(ap.text, "「」");
    assert_eq!(ap.cursor, '「'.len_utf8());
    assert_eq!(ap.char_before(), Some('「'));
    assert_eq!(ap.char_after(), Some('」'));
    assert!(ap.remove_pair());
    assert_eq!(ap.text, "");
    assert_eq!(ap.cursor, 0);

    let mut ap2 = AutoPairBuffer::new("你好世界");
    ap2.selection = Some((1, 5));
    assert!(ap2.wrap_selection('「', '」'));
    assert!(ap2.text.contains('「') && ap2.text.contains('」'));

    // 4. IvEditorStateEditor mid-char split_active_block, apply_formatting, insert, delete
    let mut iv = IvEditorStateEditor::new();
    iv.blocks = vec!["你好世界".to_string()];
    iv.active_block_index = 0;
    iv.cursor_position = 1;
    assert!(iv.split_active_block());
    assert_eq!(iv.blocks.len(), 2);

    iv.blocks = vec!["你好世界".to_string()];
    iv.active_block_index = 0;
    iv.selection = Some((1, 5));
    assert!(iv.apply_formatting(TextFormattingAction::Bold));
    assert!(iv.blocks[0].contains("**"));

    iv.cursor_position = 4;
    assert!(iv.insert_text("✨"));
    iv.cursor_position = 2;
    let _ = iv.delete_backwards();
}

#[test]
fn t5_fe_07_external_browser_url_sanitization() {
    assert!(validate_external_browser_url("https://example.com/a\r\nb").is_err());
    assert!(validate_external_browser_url("https://example.com/a\0b").is_err());
    assert!(validate_external_browser_url("javascript:alert(1)").is_err());
    assert!(validate_external_browser_url("file:///etc/passwd").is_err());
    assert!(validate_external_browser_url("https://example.com/a\"b").is_err());
    assert!(validate_external_browser_url("https://example.com/a|b").is_err());
    assert!(validate_external_browser_url("https://example.com/a^b").is_err());
    assert!(validate_external_browser_url_for_os("https://example.com/a&calc.exe", true).is_err());
    assert!(validate_external_browser_url_for_os("https://example.com/a%PATH%", true).is_err());
    assert!(
        validate_external_browser_url_for_os("https://accounts.example.com/oauth?a=1&b=2", false)
            .is_ok()
    );
}

#[test]
fn t5_fe_07_miniapp_no_external_link_hijack() {
    run_in_headless_subprocess("t5_fe_07_miniapp_no_external_link_hijack");
}

fn t5_fe_07_miniapp_body(cx: &mut App) {
    let dir = tempfile::tempdir().unwrap();
    let client = new_disk_backed_client("http://127.0.0.1:1".into(), dir.path());
    let shell = cx.new(|cx| AppShell::new_with_client(client, cx));

    shell.update(cx, |s, cx| {
        s.is_authenticated = true;
        s.session_sync.user_id = Some(101);
        s.session_sync.session_token = Some("tok_t5_sec".into());
        s.miniapps.installed_miniapps.push(MiniAppEntry {
            app_id: "demo_shop".into(),
            bot_user_id: 700_700,
            bot_username: "demo_bot".into(),
            bot_display_name: "Demo Bot".into(),
            short_name: "shop".into(),
            title: "Demo Shop".into(),
            description: "Shop".into(),
            category: "tools".into(),
            icon_emoji: "🛒".into(),
            web_url: "/miniapps/demo_bot/shop".into(),
            ui_schema: MiniAppUiSchema {
                title: "Demo Shop".into(),
                subtitle: String::new(),
                theme: MiniAppThemeParams::default(),
                widgets: Vec::new(),
                main_button: None,
                secondary_button: None,
                back_button_visible: false,
                settings_button_visible: false,
                copilot_suggestions: Vec::new(),
            },
            peer_types: vec!["bots".into()],
            is_installed: true,
            is_main_app: true,
            direct_chat_id: Some(700),
            ..Default::default()
        });

        // Regular external URL MUST NOT be hijacked into launching the chat's MiniApp!
        assert!(
            !s.launch_miniapp_from_uri(
                "https://docs.example.com/regular-article",
                Some(700),
                MiniAppLaunchMode::DirectLink,
                cx,
            ),
            "Regular https:// URL must NOT be hijacked by chat's installed MiniApp"
        );

        // Explicit MiniApp URI and empty active-chat trigger MUST still launch normally
        assert!(s.launch_miniapp_from_uri(
            "gpui-miniapp://demo_bot/shop",
            Some(700),
            MiniAppLaunchMode::DirectLink,
            cx,
        ));
        assert!(s.launch_miniapp_from_uri(
            "",
            Some(700),
            MiniAppLaunchMode::MainMiniApp,
            cx,
        ));
    });
}

fn spawn_destroyed_secret_chat_capture_server(
) -> (String, Arc<Mutex<Vec<(String, String, String)>>>) {
    let captured: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_srv = Arc::clone(&captured);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind destroyed-sc capture server");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let cap = Arc::clone(&cap_srv);
            std::thread::spawn(move || {
                let mut buf = [0u8; 16384];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let body = req
                    .split_once("\r\n\r\n")
                    .map(|(_, b)| b.to_string())
                    .unwrap_or_default();
                if method == "GET" && path.contains("/secret-chats/777") {
                    std::thread::sleep(Duration::from_millis(15));
                } else if method == "GET" && (path.contains("/pins") || path.contains("/draft")) {
                    std::thread::sleep(Duration::from_millis(120));
                }
                cap.lock().unwrap().push((method.clone(), path.clone(), body));
                let resp_body = if method == "GET" && path.contains("/secret-chats/777") {
                    r#"{"chat_id":777,"initiator_user_id":101,"participant_user_id":202,"state":"destroyed","initiator_public_key_b64":null,"participant_public_key_b64":null,"key_fingerprint":null,"ttl_seconds":0,"rekey_epoch":0,"updated_at_ms":2}"#
                } else if path.contains("/messages") {
                    r#"[]"#
                } else {
                    r#"{"ok":true}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    (format!("http://{addr}"), captured)
}

#[test]
fn t5_fe_01_b_destroyed_secret_chat_probe_race_and_post_destroy_sinks_fail_closed() {
    run_in_headless_subprocess(
        "t5_fe_01_b_destroyed_secret_chat_probe_race_and_post_destroy_sinks_fail_closed",
    );
}

async fn t5_fe_01_b_body(app: AsyncApp) {
    let (base_url, captured) = spawn_destroyed_secret_chat_capture_server();
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let client = new_disk_backed_client(base_url, db_dir.path());
    let ipc_client = Arc::clone(&client);
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = app
        .update(|cx| {
            cx.new(|cx| {
                let mut s = AppShell::new_with_client(client, cx);
                s.is_authenticated = true;
                s.session_sync.user_id = Some(101);
                s.session_sync.session_token = Some("tok_t5_sec".into());
                s.sidebar.update(cx, |sb, _| {
                    sb.dialogs = vec![
                        make_dialog(777, "Secret Peer", "Personal"),
                        make_dialog(800, "Regular Chat", "Personal"),
                    ];
                    sb.select_dialog(777);
                });
                s.stage.update(cx, |st, _| {
                    st.set_chat(777, "Secret Peer", "Online", "SP", 0x3A7AFE);
                });
                s.e2ee_state.upsert_secret_chat(
                    SecretChatDto {
                        chat_id: 777,
                        initiator_user_id: 101,
                        participant_user_id: 202,
                        state: "ready".into(),
                        initiator_public_key_b64: None,
                        participant_public_key_b64: None,
                        key_fingerprint: None,
                        ttl_seconds: 0,
                        rekey_epoch: 0,
                        updated_at_ms: 1,
                    },
                    &s.client.local_store,
                );
                s.push_e2ee_state_to_inspector_and_stage(777, cx);
                s
            })
        })
        .unwrap();

    // Part 1 — [P1-FE-02-B]: Remote GET /api/v1/secret-chats/777 returns state="destroyed"
    // while user types "RACE_OFFLINE_DESTROY_SECRET_777" during 120ms /pins join latency.
    shell
        .update(&mut app.clone(), |s, cx| {
            s.sync_selected_chat_inspector_and_stage(777, cx);
            s.composer
                .update(cx, |c, _| c.set_text("RACE_OFFLINE_DESTROY_SECRET_777"));
            s.handle_composer_draft_change(cx);
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(380))
        .await;

    shell
        .update(&mut app.clone(), |s, cx| {
            assert!(
                s.is_e2ee_chat(777),
                "[P1-FE-02-B] Destroyed Secret Chat 777 must remain classified as E2EE"
            );
            assert!(
                s.e2ee_state.destroyed_secret_chat_ids.contains(&777),
                "[P1-FE-02-B] Destroyed Secret Chat 777 must be recorded in destroyed_secret_chat_ids"
            );
            assert!(
                s.composer.read(cx).text().is_empty(),
                "[P1-FE-02-B] Composer must be cleared when GET /secret-chats/777 reports destroyed"
            );
            assert!(
                s.client.local_store.get_draft(ChatId(777)).is_none(),
                "[P1-FE-02-B] In-memory LocalStore draft for destroyed Secret Chat 777 must be None"
            );
            let reopened = LocalStore::open_with_dir(db_dir.path()).unwrap();
            assert!(
                reopened.get_draft(ChatId(777)).is_none(),
                "[P1-FE-02-B] Reopened SQLite store must have None draft for destroyed Secret Chat 777"
            );
            assert!(
                ShellE2eeState::is_e2ee_chat_in_local_store(&reopened, 777),
                "[P1-FE-02-B] Destroyed Secret Chat 777 tombstone must persist in LocalStore"
            );
            assert!(
                !dir_contains_raw_bytes(db_dir.path(), b"RACE_OFFLINE_DESTROY_SECRET_777"),
                "[P1-FE-02-B] Secret draft bytes must NEVER appear in SQLite/WAL/SHM files"
            );

            // Switch to Regular Chat 800; must NOT flush any draft for destroyed Secret Chat 777.
            s.sync_selected_chat_inspector_and_stage(800, cx);
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(300))
        .await;

    // Part 2 — [P1-FE-01-B]: After apply_secret_chat_destroyed_locally(777, cx), even if chat 777
    // remains active in stage/sidebar, append_outgoing_text, send_rich_text_options,
    // upload_and_send_paths_with_caption, handle_inline_bot_result_choose, and IPC msg.send
    // MUST ALL fail closed with 0 POST /api/v1/messages/send and 0 POST /api/v1/media/upload!
    let classified_file = db_dir.path().join("classified_after_destroy.txt");
    std::fs::write(&classified_file, b"EXPLOIT_B3_CLASSIFIED_FILE_BYTES").unwrap();

    shell
        .update(&mut app.clone(), |s, cx| {
            // Re-select chat 777 in sidebar & stage to mirror post-destroy active view / refresh_chats.
            s.sidebar.update(cx, |sb, _| {
                if !sb.dialogs.iter().any(|d| d.id == 777) {
                    sb.dialogs.push(make_dialog(777, "Secret Peer", "Personal"));
                }
                sb.select_dialog(777);
            });
            s.stage.update(cx, |st, _| {
                st.set_chat(777, "Secret Peer", "Destroyed", "SP", 0x3A7AFE);
            });
            s.apply_secret_chat_destroyed_locally(777, cx);
            // Re-insert into sidebar.dialogs so append_outgoing_text cannot short-circuit on missing dialog.
            s.sidebar.update(cx, |sb, _| {
                sb.dialogs.push(make_dialog(777, "Secret Peer", "Personal"));
                sb.select_dialog(777);
            });
            assert!(s.is_e2ee_chat(777));
            assert!(s.e2ee_state.destroyed_secret_chat_ids.contains(&777));
            assert!(!s.e2ee_state.is_secret_chat(777));

            s.append_outgoing_text("EXPLOIT_B1_POST_DESTROY_PLAIN_MSG".into(), cx);
            s.send_rich_text_options("EXPLOIT_B2_POST_DESTROY_RICH_MSG".into(), true, None, cx);
            s.upload_and_send_paths_with_caption(
                vec![classified_file.clone()],
                Some("EXPLOIT_B3_SECRET_CAPTION".into()),
                cx,
            );
            let inline_item = InlineBotResultItemDto {
                id: "res_destroyed".into(),
                result_type: "article".into(),
                title: Some("DestroyedLeak".into()),
                description: None,
                url: None,
                thumbnail_url: None,
                file_id: None,
                caption: None,
                input_message_content: Some(serde_json::json!({
                    "message_text": "EXPLOIT_B4_POST_DESTROY_INLINE_MSG"
                })),
                reply_markup: None,
                extra: serde_json::Map::new(),
            };
            s.handle_inline_bot_result_choose(
                "evil_inline_bot".into(),
                None,
                "q".into(),
                inline_item,
                cx,
            );
        })
        .unwrap();

    // IPC msg.send on destroyed Secret Chat 777 must ALSO fail closed client-side!
    let ipc_handler = DesktopLocalIpcHandler::new(Arc::clone(&ipc_client));
    let ipc_resp = ipc_handler
        .handle(LocalIpcRequest {
            id: "ipc_destroyed_777".into(),
            method: "msg.send".into(),
            params: serde_json::json!({
                "chat_id": 777,
                "text": "EXPLOIT_B5_POST_DESTROY_IPC_MSG"
            }),
            ..Default::default()
        })
        .await;
    assert!(
        !ipc_resp.success,
        "IPC msg.send must fail closed on destroyed Secret Chat 777"
    );
    assert_eq!(
        ipc_resp.error.as_ref().map(|e| e.code.as_str()),
        Some("e2ee_plaintext_forbidden")
    );

    app.background_executor()
        .timer(Duration::from_millis(400))
        .await;

    assert!(
        !dir_contains_raw_bytes(db_dir.path(), b"RACE_OFFLINE_DESTROY_SECRET_777"),
        "[P1-FE-02-B] Final SQLite/WAL/SHM scan must contain 0 secret draft bytes"
    );

    let reqs = captured.lock().unwrap();
    assert!(
        !reqs
            .iter()
            .any(|(m, p, _)| m == "PUT" && p.contains("/chats/777/draft")),
        "[P1-FE-02-B] Must emit 0 PUT /api/v1/chats/777/draft requests: {:?}",
        *reqs
    );
    assert!(
        !reqs.iter().any(|(m, p, _)| {
            m == "POST"
                && (p.contains("/messages/send")
                    || p.contains("/messages")
                    || p.contains("/media/upload"))
        }),
        "[P1-FE-01-B] Post-destroy Secret Chat 777 must emit 0 POST /messages* and 0 POST /media/upload requests: {:?}",
        *reqs
    );
    assert!(
        !reqs.iter().any(|(_, _, body)| {
            body.contains("RACE_OFFLINE_DESTROY_SECRET_777")
                || body.contains("EXPLOIT_B")
                || body.contains("CLASSIFIED_FILE_BYTES")
        }),
        "Zero secret draft or post-destroy payload bytes may appear in any outbound HTTP body: {:?}",
        *reqs
    );
}

