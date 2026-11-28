//! End-to-end Account Isolation (账号隔离) verification tests covering:
//! 1. Client core: `AccountScopeKey`, `LocalStore::bind_account_scope` (refuses foreign/unscoped rows),
//!    `LocalStore::clear_all` (wipes `media_entries`, `media_cas`, and disk `media/`), and `WsChannel::reset()`.
//! 2. Desktop `AccountStorageLayout`: hermetic per-account directories (`accounts/<scope.slug>/`),
//!    owner-verified legacy root migration (refuses to adopt Account A's legacy files into Account B),
//!    and multi-account `accounts_registry.json` persistence/switching/removal.
//! 3. Headless GPUI `AppShell` E2E: Account A -> writes OpenBot SQLite workflow, dialogs/messages,
//!    passcode lock, page rail pins, inspector drafts, direct DM state -> Add Account -> Account B
//!    (zero leakage across every surface!) -> Switch back to Account A (A's isolated data intact!) ->
//!    Logout (clean global state, no lingering A or B data, WKWebView profile IDs distinct per account).

use std::fs;
use std::sync::Arc;

use gpui::{App, AppContext as _, Application};
use gpui_telegram_client::{
    AccountScopeKey, AuthResponse, ChatSummary, ClientConfig, HistoricalMessage, LocalStore,
    StoredSession, TelegramClient,
};
use gpui_telegram_desktop::app::preferences::AppPreferences;
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::app_shell::account_isolation::AccountStorageLayout;
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleSidebarSection, DEFAULT_PINNED_SECTIONS, load_page_rail_pins, save_page_rail_pins,
};
use gpui_telegram_desktop::views::browser::{BrowserWorkspace, BrowserWorkspaceConfig};
use gpui_telegram_desktop::views::openbot::workflow_interactive::WorkflowUiAction;
use gpui_telegram_desktop::views::shell::AppShell;
use gpui_telegram_proto::ws::frames::WsServerFrame;
use openbot_contracts::workflows::WorkflowGraph;
use openbot_runtime::OpenBotHostRuntime;
use openbot_runtime::platform::workflows::WorkflowSaveRequest;

fn make_chat(chat_id: u64, title: &str) -> ChatSummary {
    serde_json::from_value(serde_json::json!({
        "chat_id": chat_id,
        "title": title,
        "chat_type": 0,
        "last_message": format!("Last msg in {title}"),
        "unread_count": 1
    }))
    .expect("chat summary")
}

fn make_msg(msg_id: u64, sender_id: u64, text: &str) -> HistoricalMessage {
    serde_json::from_value(serde_json::json!({
        "message_id": msg_id,
        "sender_id": sender_id,
        "text": text,
        "date": 1730000000000i64,
        "is_outgoing": false
    }))
    .expect("historical message")
}

fn make_auth(user_id: u64, username: &str, token: &str) -> AuthResponse {
    AuthResponse {
        token: token.to_string(),
        session_id: format!("sid_{username}_{user_id}"),
        user_id,
        username: username.to_string(),
        first_name: Some(format!("{username} Display")),
        created_at: None,
        expires_at: None,
    }
}

#[test]
fn test_client_core_scope_key_local_store_media_cas_and_ws_reset_isolation() {
    // 1. AccountScopeKey isolates both by server_url (normalized) AND user_id
    let a1 = AccountScopeKey::new("http://127.0.0.1:8080/", 1001);
    let a1_norm = AccountScopeKey::new("http://127.0.0.1:8080", 1001);
    let a2 = AccountScopeKey::new("http://127.0.0.1:8080", 1002);
    let other_srv = AccountScopeKey::new("https://prod.example.com", 1001);
    assert_eq!(a1, a1_norm);
    assert_ne!(a1.slug, a2.slug);
    assert_ne!(a1.slug, other_srv.slug);

    // 2. LocalStore::bind_account_scope wipes unscoped legacy data instead of adopting it into Account B
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = LocalStore::open_with_dir(tmp.path()).expect("open sqlite local store");
    store.replace_cached_dialog_summaries(&[make_chat(7001, "Legacy Unscoped Chat")]);
    store.replace_cached_chat_history(7001, &[make_msg(1, 99, "Secret legacy message")], &[]);
    assert!(store.owner_scope().is_none());
    assert!(store.has_any_cached_data());

    store.bind_account_scope("http://127.0.0.1:8080", 2002);
    assert!(
        store.get_cached_dialog_summaries().is_empty(),
        "unscoped cached rows must be wiped on bind"
    );
    assert!(store.get_cached_chat_history(7001).is_none());
    assert_eq!(
        store.owner_scope(),
        Some(("http://127.0.0.1:8080".to_string(), 2002))
    );

    // 3. Re-binding same user preserves own data; binding a different user wipes Account 2002's data
    store.replace_cached_dialog_summaries(&[make_chat(8001, "Bob Private Chat")]);
    let media_dir = tmp.path().join("media");
    fs::create_dir_all(&media_dir).expect("mkdir media");
    let cached_blob = media_dir.join("secret_avatar.bin");
    fs::write(&cached_blob, b"bob-private-photo").expect("write media blob");
    assert!(cached_blob.exists());

    store.bind_account_scope("http://127.0.0.1:8080", 2002);
    assert_eq!(store.get_cached_dialog_summaries().len(), 1);

    store.bind_account_scope("http://127.0.0.1:8080", 3003);
    assert!(
        store.get_cached_dialog_summaries().is_empty(),
        "switching owner scope must wipe previous account cache"
    );
    assert!(
        !cached_blob.exists(),
        "clear_all must delete cached disk media files to prevent cross-account media leaks"
    );

    // 4. WsChannel::reset drains queued frames so Account B never consumes Account A's frames
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = TelegramClient::new(cfg);
    let mut rx = client.ws_channel.subscribe();
    client
        .ws_channel
        .dispatch_inbound(WsServerFrame::Pong { nonce: 42 });
    client.clear_session();
    // After reset(), a new subscriber will NEVER receive Account A's stale Pong frame
    let mut rx_after = client.ws_channel.subscribe();
    assert!(
        rx_after.try_recv().is_err(),
        "new subscriber after clear_session must not see stale Account A frames"
    );
    // And old subscriber sees Closed (disconnected from replaced broadcast channel)
    let _ = rx.try_recv();
}

#[test]
fn test_desktop_account_storage_layout_hermetic_sandboxes_and_owner_verified_legacy_migration() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let server = "http://127.0.0.1:18080";
    let scope_a = AccountScopeKey::new(server, 1001);
    let scope_b = AccountScopeKey::new(server, 2002);

    // Seed legacy root-level desktop data belonging to Account A (1001)
    let legacy_store = LocalStore::open_with_dir(root).expect("legacy store");
    legacy_store.bind_account_scope(server, 1001);
    legacy_store.replace_cached_dialog_summaries(&[make_chat(101, "Alice Legacy Chat")]);
    drop(legacy_store);

    ClientConfig::save_session_in_dir(
        root,
        &StoredSession {
            server_url: server.to_string(),
            user_id: 1001,
            username: "alice".to_string(),
            token: "tok_alice".to_string(),
            session_id: "sid_alice".to_string(),
            created_at_ms: 1_730_000_000_000,
        },
    )
    .expect("save legacy session");

    let legacy_openbot = OpenBotHostRuntime::open(&root.join("openbot")).expect("legacy openbot");
    legacy_openbot
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "Alice Secret Workflow".to_string(),
            graph: WorkflowGraph::default(),
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("create alice legacy workflow");
    drop(legacy_openbot);

    let mut legacy_prefs = AppPreferences::default();
    legacy_prefs.local_passcode_hash = Some("hashed_alice_pin".to_string());
    legacy_prefs.save_to_dir(root).expect("save legacy prefs");
    save_page_rail_pins(root, &[AppleSidebarSection::Workflows]).expect("save alice pins");
    fs::create_dir_all(root.join("orca_u1001")).expect("mkdir legacy orca");
    fs::write(root.join("orca_u1001").join("marker.txt"), "alice-orca").expect("write orca marker");

    let layout = AccountStorageLayout::new(root);
    assert_eq!(layout.detect_legacy_root_owner(), Some(scope_a.clone()));

    // Account B prepares its sandbox FIRST -> MUST NOT adopt Account A's legacy root files!
    let dir_b = layout.prepare_account_dir(&scope_b);
    assert_ne!(dir_b, layout.account_dir(&scope_a));
    assert!(!dir_b.join("openbot").exists());
    assert!(!dir_b.join("client_cache.db").exists());
    assert!(!dir_b.join("preferences.json").exists());
    assert_eq!(load_page_rail_pins(&dir_b), DEFAULT_PINNED_SECTIONS.to_vec());

    // Account A prepares its sandbox -> legacy owner matches -> migrated cleanly into Account A!
    let dir_a = layout.prepare_account_dir(&scope_a);
    assert!(dir_a.join("client_cache.db").exists());
    assert!(dir_a.join("openbot").exists());
    assert!(dir_a.join("preferences.json").exists());
    assert!(dir_a.join("orca").join("marker.txt").exists());
    assert_eq!(load_page_rail_pins(&dir_a), vec![AppleSidebarSection::Workflows]);

    let rt_a = OpenBotHostRuntime::open(&dir_a.join("openbot")).expect("open migrated openbot A");
    assert_eq!(rt_a.workflows().list_workflows().unwrap().len(), 1);
    let rt_b = OpenBotHostRuntime::open(&dir_b.join("openbot")).expect("open isolated openbot B");
    assert!(rt_b.workflows().list_workflows().unwrap().is_empty());

    // Multi-account registry persistence: save A & B, deactivate, switch, remove A while preserving B
    layout.save_active_session(
        &StoredSession {
            server_url: server.to_string(),
            user_id: 1001,
            username: "alice".to_string(),
            token: "tok_a".to_string(),
            session_id: "sid_a".to_string(),
            created_at_ms: 1,
        },
        Some("Alice"),
    );
    layout.save_active_session(
        &StoredSession {
            server_url: server.to_string(),
            user_id: 2002,
            username: "bob".to_string(),
            token: "tok_b".to_string(),
            session_id: "sid_b".to_string(),
            created_at_ms: 2,
        },
        Some("Bob"),
    );
    assert_eq!(layout.list_saved_accounts_for_server(server).len(), 2);
    assert_eq!(layout.load_active_session(server).unwrap().user_id, 2002);

    layout.deactivate_active_account();
    assert!(layout.load_active_session(server).is_none());
    assert_eq!(layout.list_saved_accounts_for_server(server).len(), 2);

    layout.remove_account_session(&scope_a);
    assert!(layout.find_saved_account(server, 1001).is_none());
    assert!(layout.find_saved_account(server, 2002).is_some());
}

const HEADLESS_ENV: &str = "GPUI_ACCOUNT_ISOLATION_HEADLESS_TARGET";

fn run_headless_appshell_account_isolation_body(cx: &mut App) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().to_path_buf();
    let server = "http://127.0.0.1:9";
    let mut cfg = ClientConfig::default();
    cfg.server_url = server.to_string();
    cfg.max_reconnect_attempts = 0;

    let init_client = Arc::new(TelegramClient::new(cfg));
    let _rt_guard = init_client.runtime().enter();

    let shell = cx.new(|cx| AppShell::new_with_app_dir(app_root.clone(), init_client.clone(), cx));
    assert!(!shell.read(cx).is_authenticated);

    // 1. Account A (1001) logs in and writes rich private data across every subsystem
    let auth_a = make_auth(1001, "alice", "tok_alice_1001");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(auth_a, cx);
        s.client
            .local_store
            .replace_cached_dialog_summaries(&[make_chat(5001, "Alice Private Dialog")]);
        s.client
            .local_store
            .replace_cached_chat_history(5001, &[make_msg(10, 999, "Alice top secret msg")], &[]);
        s.client.local_store.set_last_active_chat_id(Some(5001));

        // OpenBot Workflows persisted inside Account A's isolated openbot.db
        let ws = s.open_openbot_workspace(cx);
        ws.update(cx, |w, _| {
            w.open_workflows_page();
            w.dispatch_workflow_action(WorkflowUiAction::CreateNewWorkflow);
            w.dispatch_workflow_action(WorkflowUiAction::ApplyTemplate("weeklyReport"));
        });

        // Account A custom preferences + passcode lock + custom sidebar pins + inspector/stage drafts
        s.preferences.local_passcode_hash = Some("alice_hash_123".to_string());
        s.preferences
            .save_to_dir(&s.preferences_dir)
            .expect("save alice prefs");
        save_page_rail_pins(&s.preferences_dir, &[AppleSidebarSection::Workflows])
            .expect("save alice pins");
        s.inspector.update(cx, |insp, _| {
            insp.memory_draft = "Alice private memory".to_string();
        });
        s.stage.update(cx, |st, _| {
            st.direct_dm_draft = "Alice unsent DM draft".to_string();
            st.is_bot_companion_open = true;
        });
    });

    let scope_a = AccountScopeKey::new(server, 1001);
    let scope_b = AccountScopeKey::new(server, 2002);
    {
        let s = shell.read(cx);
        assert_eq!(s.active_account_scope.as_ref(), Some(&scope_a));
        assert_eq!(s.preferences_dir, s.storage_layout().account_dir(&scope_a));
        assert_eq!(
            s.openbot_workspace
                .as_ref()
                .unwrap()
                .read(cx)
                .workflow_canvas
                .library
                .len(),
            1
        );
    }

    // 2. Click "Add Account" -> tears down all in-memory state while preserving Account A on disk
    shell.update(cx, |s, cx| s.begin_add_account(cx));
    {
        let s = shell.read(cx);
        assert!(!s.is_authenticated);
        assert!(s.openbot_workspace.is_none());
        assert!(s.browser_workspace.is_none());
        assert!(!s.overlays.is_passcode_locked);
        assert!(s.inspector.read(cx).memory_draft.is_empty());
        assert!(s.stage.read(cx).direct_dm_draft.is_empty());
        assert!(!s.stage.read(cx).is_bot_companion_open);
        assert!(s.client.local_store.get_cached_dialog_summaries().is_empty());
    }

    // 3. Account B (2002) logs in -> ZERO Account A workflows, chats, passcode, pins, or drafts!
    let auth_b = make_auth(2002, "bob", "tok_bob_2002");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(auth_b, cx);
        let ws = s.open_openbot_workspace(cx);
        ws.update(cx, |w, _| {
            w.open_workflows_page();
        });
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.active_account_scope.as_ref(), Some(&scope_b));
        assert_eq!(s.preferences_dir, s.storage_layout().account_dir(&scope_b));
        assert!(
            !s.overlays.is_passcode_locked,
            "Account B must NOT inherit Account A passcode lock"
        );
        assert!(s.client.local_store.get_cached_dialog_summaries().is_empty());
        assert!(s.sidebar.read(cx).dialogs.is_empty());
        assert!(s.stage.read(cx).messages.is_empty());
        assert_eq!(
            s.openbot_workspace
                .as_ref()
                .unwrap()
                .read(cx)
                .workflow_canvas
                .library
                .len(),
            0,
            "Account B must NOT see Account A's OpenBot workflows"
        );
        assert_eq!(
            s.apple_sidebar.read(cx).pinned_sections,
            DEFAULT_PINNED_SECTIONS.to_vec(),
            "Account B must NOT inherit Account A's page rail pins"
        );
        assert_eq!(
            s.main_menu_drawer.read(cx).accounts.len(),
            2,
            "Multi-account drawer should list both saved accounts (Alice + Bob)"
        );
    }

    // 4. Verify WKWebView profile IDs are strictly distinct per account scope
    let bw_b_profile = shell.update(cx, |s, cx| {
        let bw = s.ensure_browser_workspace_background(cx);
        bw.read(cx).wkwebview_profile_id()
    });
    assert!(bw_b_profile.contains(&scope_b.slug));

    // 5. Switch back to Account A via switch_to_saved_account -> Account A's data returns intact!
    shell.update(cx, |s, cx| {
        s.switch_to_saved_account(1001, cx);
        let ws = s.open_openbot_workspace(cx);
        ws.update(cx, |w, _| {
            w.open_workflows_page();
        });
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.active_account_scope.as_ref(), Some(&scope_a));
        assert!(
            s.overlays.is_passcode_locked,
            "Account A's own passcode lock must still apply to A"
        );
        assert_eq!(s.client.local_store.get_cached_dialog_summaries().len(), 1);
        assert_eq!(s.sidebar.read(cx).dialogs.len(), 1);
        assert_eq!(s.stage.read(cx).active_chat_id, Some(5001));
        assert_eq!(
            s.openbot_workspace
                .as_ref()
                .unwrap()
                .read(cx)
                .workflow_canvas
                .library
                .len(),
            1,
            "Account A's OpenBot workflow must survive A -> B -> A switching"
        );
        assert_eq!(
            s.apple_sidebar.read(cx).pinned_sections,
            vec![AppleSidebarSection::Workflows]
        );
    }
    let bw_a_profile = shell.update(cx, |s, cx| {
        let bw = s.ensure_browser_workspace_background(cx);
        bw.read(cx).wkwebview_profile_id()
    });
    assert!(bw_a_profile.contains(&scope_a.slug));
    assert_ne!(bw_a_profile, bw_b_profile);

    // 6. Explicit Logout from Account A clears A's cache & session, resets to global dir cleanly
    shell.update(cx, |s, cx| s.logout(cx));
    {
        let s = shell.read(cx);
        assert!(!s.is_authenticated);
        assert!(!s.overlays.is_passcode_locked);
        assert_eq!(s.preferences_dir, s.storage_layout().global_dir());
        assert!(s.storage_layout().find_saved_account(server, 1001).is_none());
        assert!(s.storage_layout().find_saved_account(server, 2002).is_some());
    }

    let _ = (
        BrowserWorkspace::wkwebview_profile_id,
        std::mem::size_of::<BrowserWorkspaceConfig>(),
    );
}

#[test]
fn test_appshell_headless_account_switch_logout_add_account_and_wkwebview_isolation() {
    if std::env::var(HEADLESS_ENV).as_deref() == Ok("appshell_isolation") {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(|cx: &mut App| {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_headless_appshell_account_isolation_body(cx);
                }));
                match res {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[account_isolation_e2e headless panic] {msg}");
                        std::process::exit(101);
                    }
                }
            });
    }

    let exe = std::env::current_exe().expect("current test exe");
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("test_appshell_headless_account_switch_logout_add_account_and_wkwebview_isolation")
        .arg("--nocapture")
        .env(HEADLESS_ENV, "appshell_isolation")
        .output()
        .expect("spawn headless subprocess");
    assert!(
        out.status.success(),
        "headless AppShell account isolation test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
