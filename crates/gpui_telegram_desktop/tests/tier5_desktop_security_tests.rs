//! M7B Tier 5 Adversarial Desktop Security & Crash Regression Tests (`T5-FE-01`..`T5-FE-07`).
//!
//! Uses isolated headless GPUI subprocess execution so each GPUI `AppShell` test owns an
//! independent `Application::headless()` instance, loopback HTTP capture server, and temp config dir.

use futures::FutureExt;
use gpui::{App, AppContext, Application, AsyncApp, Entity};
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_client::cache::local_store::LocalStore;
use gpui_telegram_client::net::m2_dtos::{InlineBotResultItemDto, SecretChatDto};
use gpui_telegram_client::{AuthResponse, ClientConfig, TelegramClient};
use gpui_telegram_core::types::{ChatId, MessageId, PeerId};
use gpui_telegram_desktop::theme::TelegramAssetSource;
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
                cap.lock().unwrap().push((method, path.clone(), body));
                let resp_body = if path.contains("/hermes/approvals/") {
                    r#"{"approval_id":"apr_legit_1","tool_name":"shell","status":"approved"}"#
                } else if path.contains("/hermes/command") {
                    r#"{"command":"/status","output":"ok","reply_text":"ok"}"#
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
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = app
        .update(|cx| {
            cx.new(|cx| {
                let mut s = AppShell::new_with_client(client, cx);
                s.is_authenticated = true;
                s.session_sync.user_id = Some(101);
                s.session_sync.session_token = Some("tok_t5_sec".into());
                s.sidebar.update(cx, |sb, _| {
                    sb.dialogs = vec![make_dialog(777, "Secret Peer", "Personal")];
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
        })
        .unwrap();

    app.background_executor()
        .timer(Duration::from_millis(600))
        .await;

    let reqs = captured.lock().unwrap();
    assert!(
        !reqs.iter().any(|(_, p, _)| p.contains("/draft")),
        "Secret Chat must NEVER upload cloud draft: {:?}",
        *reqs
    );
    assert!(
        !reqs
            .iter()
            .any(|(m, p, _)| m == "POST" && (p.contains("/messages") || p.contains("/media"))),
        "Secret Chat must block unencrypted inline-bot & attachment sends: {:?}",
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
            !reqs.iter().any(|(_, p, _)| p.contains("/api/v1/hermes/")),
            "Untrusted external bot MUST NEVER invoke Hermes RPCs: {:?}",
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
        reqs.iter()
            .any(|(m, p, _)| m == "POST" && p.contains("/api/v1/hermes/approvals/apr_legit_1/decide")),
        "Trusted official Hermes bot must preserve approval callback flow: {:?}",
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
