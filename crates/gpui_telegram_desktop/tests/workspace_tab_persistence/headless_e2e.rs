#![forbid(unsafe_code)]
//! Shared headless GPUI child-runner (with `$HOME/.fabushi` isolation via `GPUI_OFFLINE_TEST=1`)
//! and restart / lazy-hydration / sequence-prebump / occlusion E2E test body.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use gpui::{App, AppContext as _, Application};
use gpui_telegram_client::{
    AccountScopeKey, AuthResponse, ChatSummary, ClientConfig, TelegramClient,
};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::WorkspaceCustomTabKind;
use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::FloatingTabContent;
use gpui_telegram_desktop::views::app_shell::shell_state::{
    GlobalFloatingDockMode, GlobalFloatingMediaKind,
};
use gpui_telegram_desktop::views::app_shell::tab_session_store::{
    PersistedActiveWorkspacePanel, PersistedCustomTab, PersistedCustomTabKind,
    PersistedFloatingTabContent, PersistedFloatingWindow, PersistedMiniAppTab,
    PersistedMiniAppTabKind, PersistedMomentsFeedTab, PersistedMomentsState,
    PersistedMomentsSubView, PersistedMomentsWorksFilter, PersistedRightSidePanel,
    WORKSPACE_TAB_SESSION_FILE, WorkspaceTabSessionV1, load_workspace_tab_session,
    parse_numeric_tab_seq, save_workspace_tab_session,
};
use gpui_telegram_desktop::views::community::moments_state::{
    MomentsFeedTab, MomentsSubView, MomentsWorksFilter,
};
use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
use gpui_telegram_desktop::views::shell::{ActiveWorkspacePanel, AppShell};

const HEADLESS_ENV: &str = "GPUI_WORKSPACE_TAB_PERSISTENCE_HEADLESS_TARGET";

pub(crate) fn make_auth(user_id: u64, username: &str, token: &str) -> AuthResponse {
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

pub(crate) fn make_chat(chat_id: u64, title: &str) -> ChatSummary {
    serde_json::from_value(serde_json::json!({
        "chat_id": chat_id,
        "title": title,
        "chat_type": 0,
        "last_message": format!("Last msg in {title}"),
        "unread_count": 0
    }))
    .expect("chat summary")
}

pub(crate) fn run_in_headless_child(
    test_name: &str,
    target_tag: &str,
    body: impl FnOnce(&mut App) + Send + 'static,
) {
    if std::env::var(HEADLESS_ENV).as_deref() == Ok(target_tag) {
        let mut body_opt = Some(body);
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let run_fn = body_opt.take().expect("headless body");
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_fn(cx);
                }));
                match res {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[workspace_tab_persistence_tests panic] {msg}");
                        std::process::exit(101);
                    }
                }
            });
    }

    // P1 #7: isolate HOME/FABUSHI_HOME and set GPUI_OFFLINE_TEST=1 so headless tests never
    // touch $HOME/.fabushi/apps.
    let isolated_home = tempfile::tempdir().expect("isolated home tempdir");
    let exe = std::env::current_exe().expect("current test exe");
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(HEADLESS_ENV, target_tag)
        .env("GPUI_OFFLINE_TEST", "1")
        .env("GPUI_TELEGRAM_CONFIG_DIR", isolated_home.path())
        .env("FABUSHI_HOME", isolated_home.path().join(".fabushi"))
        .env("FABUSHI_CONFIG_DIR", isolated_home.path().join(".fabushi"))
        .env("HOME", isolated_home.path())
        .env("USERPROFILE", isolated_home.path())
        .env("XDG_CONFIG_HOME", isolated_home.path().join(".config"))
        .output()
        .expect("spawn headless subprocess");
    assert!(
        out.status.success(),
        "headless test `{test_name}` failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !isolated_home.path().join(".fabushi/apps").exists(),
        "GPUI_OFFLINE_TEST=1 must route fapp_host inside app_root instead of HOME/.fabushi/apps"
    );
}

pub fn run_restart_lazy_hydration_and_occlusion_test(test_name: &str) {
    run_in_headless_child(
        test_name,
        "workspace_tab_persistence",
        run_headless_appshell_tab_persistence_body,
    );
}

fn run_headless_appshell_tab_persistence_body(cx: &mut App) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().to_path_buf();
    let sample_file = tmp.path().join("notes.md");
    fs::write(&sample_file, "# Fabushi Sample File\nLine 2\n").expect("write sample file");
    let server = "http://127.0.0.1:9";
    let mut cfg = ClientConfig::default();
    cfg.server_url = server.to_string();
    cfg.max_reconnect_attempts = 0;

    let client1 = Arc::new(TelegramClient::new(cfg.clone()));
    let _rt_guard = client1.runtime().enter();

    // 1. Guest Mode session: create custom Page, open Browser tab, set active Floating Dock -> persist
    let shell1 = cx.new(|cx| AppShell::new_with_app_dir(app_root.clone(), client1.clone(), cx));
    let global_dir = shell1.read(cx).storage_layout().global_dir();
    shell1.update(cx, |s, cx| {
        assert!(!s.is_authenticated);
        assert_eq!(s.preferences_dir, global_dir);

        s.open_side_panel_custom_tab(WorkspaceCustomTabKind::Page, cx);
        if let Some(tab) = s.bot_fusion.side_panel.active_custom_tab_mut() {
            tab.title = "全球法布施笔记".to_string();
            tab.body = "重启与更新后依然保留".to_string();
        }
        s.bot_fusion.side_panel.state.width_px = 540.0;
        s.bot_fusion.side_panel.user_resized_width = true;

        let bw = s.ensure_browser_workspace_background(cx);
        bw.update(cx, |w, wcx| {
            let _ = w.open_new_tab(Some("https://example.com/fabushi"), None, false, None, wcx);
        });

        s.overlays.floating_dock.mode = GlobalFloatingDockMode::ExpandedBar;
        s.overlays.floating_dock.kind = Some(GlobalFloatingMediaKind::Music);
        s.overlays.floating_dock.active_item_id = Some("track-zen-1".to_string());
        s.overlays.floating_dock.title = "Morning Bell".to_string();
        s.overlays.floating_dock.is_playing_or_active = true;

        s.flush_workspace_tab_session_now(cx);
    });
    assert!(global_dir.join(WORKSPACE_TAB_SESSION_FILE).exists());

    // 2. Simulated restart in Guest Mode: tabs + browser + paused Floating Dock restore cleanly
    let client2 = Arc::new(TelegramClient::new(cfg.clone()));
    let shell2 = cx.new(|cx| AppShell::new_with_app_dir(app_root.clone(), client2.clone(), cx));
    {
        let s = shell2.read(cx);
        assert!(!s.is_authenticated);
        assert!(s.bot_fusion.side_panel.state.open);
        assert_eq!(s.bot_fusion.side_panel.state.width_px, 540.0);
        assert!(s.bot_fusion.side_panel.user_resized_width);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 1);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "全球法布施笔记");
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].body, "重启与更新后依然保留");
        let bw = s.browser_workspace.as_ref().expect("browser workspace restored");
        assert!(bw.read(cx).session.tabs.iter().any(|t| t.url == "https://example.com/fabushi"));
        assert_eq!(s.overlays.floating_dock.mode, GlobalFloatingDockMode::EdgeButton);
        assert!(!s.overlays.floating_dock.is_playing_or_active);
    }

    // 3. Account A: deferred parked chats, sequence pre-bump (P1 #1), uninstalled plugin fallback,
    //    invalid terminal cwd fallback, file preview lines, Moments, and What's New occlusion
    let scope_a = AccountScopeKey::new(server, 1001);
    let dir_a = shell2.read(cx).storage_layout().prepare_account_dir(&scope_a);
    let persisted_a = WorkspaceTabSessionV1 {
        active_panel: Some(PersistedActiveWorkspacePanel::Chats),
        active_chat_id: Some(5001),
        active_topic_by_chat: BTreeMap::from([(5001, 42)]),
        moments: Some(PersistedMomentsState {
            sub_view: PersistedMomentsSubView::ProfileAlbum {
                actor_id: "did:fabushi:zen".into(),
            },
            feed_tab: PersistedMomentsFeedTab::Music,
            music_filter: PersistedMomentsWorksFilter::Mine,
            ..Default::default()
        }),
        side_panels_by_chat: BTreeMap::from([
            (
                5001,
                PersistedRightSidePanel {
                    open: true,
                    width_px: 580.0,
                    user_resized_width: true,
                    open_tabs: vec![SidePanelPaneKind::Feed, SidePanelPaneKind::Files],
                    miniapp_tabs: vec![PersistedMiniAppTab {
                        instance_id: "miniapp-tab-7".into(),
                        kind: PersistedMiniAppTabKind::OfflineFapp {
                            app_id: "com.fabushi.uninstalled_ghost".into(),
                        },
                        app_title: "Removed Plugin".into(),
                        source_chat_id: Some(5001),
                    }],
                    active_miniapp_tab_id: Some("miniapp-tab-7".into()),
                    custom_tabs: vec![
                        PersistedCustomTab {
                            id: "custom-10".into(),
                            title: "Chat 5001 Plan".into(),
                            kind: PersistedCustomTabKind::Page { body: "Keep after restart".into() },
                        },
                        PersistedCustomTab {
                            id: "custom-11".into(),
                            title: "Fallback Shell".into(),
                            kind: PersistedCustomTabKind::Terminal {
                                cwd: Some("/nonexistent/fabushi/removed-dir".into()),
                            },
                        },
                    ],
                    files_open_paths: vec![sample_file.to_string_lossy().to_string()],
                    files_active_path: Some(sample_file.to_string_lossy().to_string()),
                    ..Default::default()
                },
            ),
            (
                5002,
                PersistedRightSidePanel {
                    open: true,
                    width_px: 510.0,
                    custom_tabs: vec![PersistedCustomTab {
                        id: "custom-20".into(),
                        title: "Parked Deck 5002".into(),
                        kind: PersistedCustomTabKind::Presentation {
                            slides: vec![("Intro".into(), "A".into()), ("Details".into(), "B".into())],
                            active_slide_idx: 1,
                        },
                    }],
                    active_custom_tab_id: Some("custom-20".into()),
                    ..Default::default()
                },
            ),
        ]),
        floating_windows: vec![
            PersistedFloatingWindow {
                id: "float-win-51".into(),
                bound_chat_id: 5001,
                content: PersistedFloatingTabContent::SidePane(SidePanelPaneKind::Tasks),
                pos_x: 32.0,
                pos_y: 48.0,
                width: 360.0,
                height: 380.0,
                z_order: 2,
                collapsed: false,
            },
            PersistedFloatingWindow {
                id: "float-win-52".into(),
                bound_chat_id: 5002,
                content: PersistedFloatingTabContent::CustomTab(PersistedCustomTab {
                    id: "custom-21".into(),
                    title: "Parked Float 5002".into(),
                    kind: PersistedCustomTabKind::Page { body: "Survives unvisited".into() },
                }),
                pos_x: 44.0,
                pos_y: 52.0,
                width: 400.0,
                height: 410.0,
                z_order: 3,
                collapsed: false,
            },
        ],
        ..Default::default()
    };
    save_workspace_tab_session(&dir_a, &persisted_a).expect("seed account A session");

    {
        let store_a = gpui_telegram_client::LocalStore::open_with_dir(&dir_a).expect("store A");
        store_a.bind_account_scope(server, 1001);
        store_a.replace_cached_dialog_summaries(&[
            make_chat(5001, "Alpha Bot"),
            make_chat(5002, "Beta Bot"),
        ]);
        store_a.set_last_active_chat_id(Some(5001));
    }

    let auth_a = make_auth(1001, "alice", "tok_alice_1001");
    shell2.update(cx, |s, cx| {
        s.overlays.whats_new.open = true;
        s.apply_authenticated_session(auth_a, cx);

        assert!(s.has_browser_visual_occlusion_overlay(cx));
        assert_eq!(s.bot_fusion.active_side_panel_chat_id, Some(5001));
        assert_eq!(s.session_sync.active_topic_by_chat.get(&5001), Some(&42));
        assert!(s.bot_fusion.side_panel.miniapp_tabs.is_empty());
        assert_eq!(s.bot_fusion.side_panel.active_custom_tab_id.as_deref(), Some("custom-10"));
        assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 2);
        assert!(Path::new(&s.bot_fusion.side_panel.custom_tabs[1].terminal_cwd).is_dir());
        assert_eq!(s.bot_fusion.side_panel.state.files.tabs.len(), 1);
        assert_eq!(s.bot_fusion.side_panel.state.files.tabs[0].name, "notes.md");
        assert!(
            !s.bot_fusion.side_panel.state.files.tabs[0].preview_lines.is_empty(),
            "restored markdown file tab must populate bounded preview_lines"
        );

        let cw = s.community_workspace.as_ref().expect("community workspace for Feed pane");
        assert_eq!(
            cw.read(cx).state.moments.sub_view,
            MomentsSubView::ProfileAlbum { actor_id: "did:fabushi:zen".into() }
        );
        assert_eq!(cw.read(cx).state.moments.feed_tab, MomentsFeedTab::Music);
        assert_eq!(cw.read(cx).state.moments.music_filter, MomentsWorksFilter::Mine);

        assert_eq!(s.floating_tabs.windows_for_chat(5001).len(), 1);
        assert!(s.floating_tabs.windows_for_chat(5002).is_empty());
        assert_eq!(s.deferred_workspace_chat_ids(), vec![5002]);
        assert_eq!(s.sidebar.read(cx).side_panel_tab_counts_by_chat.get(&5002), Some(&1));
        assert_eq!(s.sidebar.read(cx).floating_window_counts_by_chat.get(&5002), Some(&1));

        // P1 #1: Global sequences pre-bumped above deferred Chat 5002's IDs before creating
        // new tabs/windows in Chat 5001, preventing collisions and silent drops on save.
        assert!(s.bot_fusion.global_custom_tab_seq >= 21);
        assert!(s.bot_fusion.global_miniapp_tab_seq >= 7);
        assert!(s.floating_tabs.next_seq >= 52);
        assert!(s.floating_tabs.next_z >= 3);

        s.open_side_panel_custom_tab(WorkspaceCustomTabKind::Page, cx);
        let new_custom_id = s
            .bot_fusion
            .side_panel
            .active_custom_tab_id
            .clone()
            .expect("new custom tab id");
        assert!(
            parse_numeric_tab_seq(&new_custom_id).unwrap_or(0) > 21,
            "new custom tab id `{new_custom_id}` must not collide with deferred chat 5002 custom-20/21"
        );
        let new_float_id = s.floating_tabs.add_window(
            5001,
            FloatingTabContent::SidePane(SidePanelPaneKind::Files),
            None,
        );
        assert!(
            parse_numeric_tab_seq(&new_float_id).unwrap_or(0) > 52,
            "new float id `{new_float_id}` must not collide with deferred chat 5002 float-win-52"
        );
        s.flush_workspace_tab_session_now(cx);

        let on_disk = load_workspace_tab_session(&dir_a).expect("re-saved account A");
        assert!(on_disk.side_panels_by_chat.contains_key(&5002));
        assert!(on_disk.floating_windows.iter().any(|w| w.bound_chat_id == 5001 && w.id == new_float_id));
        assert!(on_disk.floating_windows.iter().any(|w| w.bound_chat_id == 5002 && w.id == "float-win-52"));

        // Switch to chat 5002 -> lazily hydrates without clobbering Chat 5001's new float!
        s.switch_right_side_panel_to_chat(5002, cx);
        assert!(s.deferred_workspace_chat_ids().is_empty());
        assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 1);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "Parked Deck 5002");
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].active_slide_idx, 1);
        assert_eq!(s.floating_tabs.windows_for_chat(5001).len(), 2);
        let floats_5002 = s.floating_tabs.windows_for_chat(5002);
        assert_eq!(floats_5002.len(), 1);
        assert!(matches!(
            &floats_5002[0].content,
            FloatingTabContent::CustomTab(t) if t.title == "Parked Float 5002"
        ));
    });

    // Account B isolation + Logout back to Guest Mode
    let auth_b = make_auth(2002, "bob", "tok_bob_2002");
    shell2.update(cx, |s, cx| {
        s.apply_authenticated_session(auth_b, cx);
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Chats);
        assert!(s.bot_fusion.side_panel.custom_tabs.is_empty());
        assert!(s.bot_fusion.side_panel.miniapp_tabs.is_empty());
        assert!(s.floating_tabs.windows.is_empty());
        assert!(s.deferred_workspace_chat_ids().is_empty());

        s.logout(cx);
        assert!(!s.is_authenticated);
        assert_eq!(s.preferences_dir, global_dir);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 1);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "全球法布施笔记");
    });

    let a_after = load_workspace_tab_session(&dir_a).expect("Account A file intact");
    assert!(a_after.side_panels_by_chat.contains_key(&5001));
    assert!(a_after.side_panels_by_chat.contains_key(&5002));
}
