#![forbid(unsafe_code)]
//! Headless GPUI `AppShell` regression tests for P1 #2, #3, #4, #5, #6, #7, #8 and P2 #3.

use std::collections::BTreeMap;
use std::sync::Arc;

use fabushi_harness::apps::{
    AppAuthorSpec, AppDistributionKind, AppPlatform, AppTrustTier, FABUSHI_APP_SCHEMA_V1,
    FabushiAppManifestV1, HostedWebAppSpec, HostedWebBridgeMode, HostedWebOwnershipMode,
};
use gpui::{App, AppContext as _};
use gpui_telegram_client::{AccountScopeKey, ClientConfig, TelegramClient};
use gpui_telegram_desktop::views::app_shell::apply_authoritative_chat_list;
use gpui_telegram_desktop::views::app_shell::tab_session_store::{
    PersistedActiveWorkspacePanel, PersistedBrowserSession, PersistedBrowserTab,
    PersistedCustomTab, PersistedCustomTabKind, PersistedFloatingTabContent,
    PersistedFloatingWindow, PersistedMiniAppTab, PersistedMiniAppTabKind, PersistedMomentsFeedTab,
    PersistedMomentsGamesFilter, PersistedMomentsState, PersistedMomentsWorksFilter,
    PersistedRightSidePanel, WorkspaceTabSessionV1, load_workspace_tab_session,
    save_workspace_tab_session,
};
use gpui_telegram_desktop::views::community::moments_state::{
    MomentsFeedTab, MomentsGamesFilter, MomentsWorksFilter,
};
use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
use gpui_telegram_desktop::views::shell::AppShell;

use crate::headless_e2e::{make_auth, make_chat, run_in_headless_child};

fn make_sarvakosa_hosted_manifest() -> FabushiAppManifestV1 {
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: "web.thirdparty.com.sarvakosa".to_string(),
        slug: "sarvakosa".to_string(),
        name: "Sarvakosa".to_string(),
        version: "1.0.0".to_string(),
        description: "Scriptures hosted web app".to_string(),
        author: AppAuthorSpec {
            name: "Sarvakosa".to_string(),
            url: Some("https://sarvakosa.com".to_string()),
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("🪷".to_string()),
        category: "education".to_string(),
        trust_tier: AppTrustTier::Community,
        platforms: vec![AppPlatform::Desktop, AppPlatform::Web],
        distribution_kind: AppDistributionKind::HostedUrl,
        hosted_web: Some(HostedWebAppSpec {
            launch_url: "https://sarvakosa.com/".to_string(),
            canonical_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec![
                "https://sarvakosa.com".to_string(),
                "https://www.sarvakosa.com".to_string(),
            ],
            ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
            attribution_text:
                "Third-party website hosted at sarvakosa.com — not affiliated with Fabushi"
                    .to_string(),
            bridge_injection: HostedWebBridgeMode::None,
            icon_url: Some("https://sarvakosa.com/favicon.ico".to_string()),
            theme_color: Some("#1E293B".to_string()),
            embeddability: Default::default(),
            ..Default::default()
        }),
        ..FabushiAppManifestV1::default()
    }
}

pub fn run_p1_regressions_test(test_name: &str) {
    run_in_headless_child(
        test_name,
        "workspace_tab_persistence_p1_regressions",
        run_headless_p1_regressions_body,
    );
}

fn run_headless_p1_regressions_body(cx: &mut App) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().to_path_buf();
    let server = "http://127.0.0.1:9";
    let mut cfg = ClientConfig::default();
    cfg.server_url = server.to_string();
    cfg.max_reconnect_attempts = 0;

    let client = Arc::new(TelegramClient::new(cfg));
    let _rt_guard = client.runtime().enter();
    let shell = cx.new(|cx| AppShell::new_with_app_dir(app_root.clone(), client.clone(), cx));

    // === P1 #6a: Guest -> Login clears community_workspace (zero Moments bleed) ===
    shell.update(cx, |s, cx| {
        let cw = s.open_community_workspace(cx);
        cw.update(cx, |w, _| {
            w.state.moments.feed_tab = MomentsFeedTab::Music;
            w.state.moments.music_filter = MomentsWorksFilter::Mine;
        });
        s.apply_authenticated_session(make_auth(3003, "carol", "tok_carol_3003"), cx);
        assert!(
            s.community_workspace.is_none(),
            "Guest->Login must clear guest community_workspace so Moments state never bleeds"
        );
        let cw_clean = s.open_community_workspace(cx);
        assert_eq!(cw_clean.read(cx).state.moments.feed_tab, MomentsFeedTab::All);
        assert_eq!(cw_clean.read(cx).state.moments.music_filter, MomentsWorksFilter::All);
    });

    // === P1 #6b: deferred_moments applies on manual open_community_workspace & Feed pane ===
    let dir_d = shell.read(cx).storage_layout().prepare_account_dir(&AccountScopeKey::new(server, 4004));
    save_workspace_tab_session(
        &dir_d,
        &WorkspaceTabSessionV1 {
            active_panel: Some(PersistedActiveWorkspacePanel::Chats),
            moments: Some(PersistedMomentsState {
                feed_tab: PersistedMomentsFeedTab::Books,
                books_filter: PersistedMomentsWorksFilter::Mine,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .expect("seed account D");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(make_auth(4004, "dave", "tok_dave_4004"), cx);
        assert!(s.community_workspace.is_none());
        let cw = s.open_community_workspace(cx);
        assert_eq!(cw.read(cx).state.moments.feed_tab, MomentsFeedTab::Books);
        assert_eq!(cw.read(cx).state.moments.books_filter, MomentsWorksFilter::Mine);
    });

    let dir_e = shell.read(cx).storage_layout().prepare_account_dir(&AccountScopeKey::new(server, 5005));
    save_workspace_tab_session(
        &dir_e,
        &WorkspaceTabSessionV1 {
            active_panel: Some(PersistedActiveWorkspacePanel::Chats),
            moments: Some(PersistedMomentsState {
                feed_tab: PersistedMomentsFeedTab::Games,
                games_filter: PersistedMomentsGamesFilter::Installed,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .expect("seed account E");
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(make_auth(5005, "erin", "tok_erin_5005"), cx);
        assert!(s.community_workspace.is_none());
        s.open_unified_side_panel_pane(SidePanelPaneKind::Feed, cx);
        let cw = s.community_workspace.as_ref().expect("Feed initializes community workspace");
        assert_eq!(cw.read(cx).state.moments.feed_tab, MomentsFeedTab::Games);
        assert_eq!(cw.read(cx).state.moments.games_filter, MomentsGamesFilter::Installed);
    });

    // === P1 #3, #5, #2: Cold-cache active_chat_id + deferred browser ownership + bg mutation ===
    let dir_f = shell.read(cx).storage_layout().prepare_account_dir(&AccountScopeKey::new(server, 6006));
    save_workspace_tab_session(
        &dir_f,
        &WorkspaceTabSessionV1 {
            active_panel: Some(PersistedActiveWorkspacePanel::Chats),
            active_chat_id: Some(6101),
            browser_session: Some(PersistedBrowserSession {
                tabs: vec![
                    PersistedBrowserTab {
                        id: "browser-tab-1".into(),
                        title: "Unowned".into(),
                        url: "https://unowned.example".into(),
                        ..Default::default()
                    },
                    PersistedBrowserTab {
                        id: "browser-tab-2".into(),
                        title: "Deferred Docked".into(),
                        url: "https://deferred-docked.example".into(),
                        ..Default::default()
                    },
                    PersistedBrowserTab {
                        id: "browser-tab-3".into(),
                        title: "Deferred Float".into(),
                        url: "https://deferred-float.example".into(),
                        ..Default::default()
                    },
                ],
                active_tab_id: Some("browser-tab-1".into()),
                next_tab_seq: 4,
                ..Default::default()
            }),
            side_panels_by_chat: BTreeMap::from([
                (
                    6101,
                    PersistedRightSidePanel {
                        open: true,
                        custom_tabs: vec![PersistedCustomTab {
                            id: "custom-61".into(),
                            title: "Cold 6101".into(),
                            kind: PersistedCustomTabKind::Page { body: "cold".into() },
                        }],
                        active_custom_tab_id: Some("custom-61".into()),
                        ..Default::default()
                    },
                ),
                (
                    6102,
                    PersistedRightSidePanel {
                        open: true,
                        open_tabs: vec![SidePanelPaneKind::Browser],
                        browser_tab_ids: vec!["browser-tab-2".into()],
                        active_browser_tab_id: Some("browser-tab-2".into()),
                        custom_tabs: vec![PersistedCustomTab {
                            id: "custom-62".into(),
                            title: "Deferred 6102".into(),
                            kind: PersistedCustomTabKind::Page { body: "keep me".into() },
                        }],
                        active_custom_tab_id: Some("custom-62".into()),
                        ..Default::default()
                    },
                ),
            ]),
            floating_windows: vec![PersistedFloatingWindow {
                id: "float-win-62".into(),
                bound_chat_id: 6102,
                content: PersistedFloatingTabContent::BrowserTab {
                    tab_id: "browser-tab-3".into(),
                    title: "Deferred Float".into(),
                    url: "https://deferred-float.example".into(),
                },
                z_order: 2,
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .expect("seed account F");

    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(make_auth(6006, "frank", "tok_frank_6006"), cx);
        assert_eq!(s.pending_restore_active_chat_id(), Some(6101));
        assert_eq!(s.sidebar.read(cx).active_chat_id, None);
        // Force a real disk write before dialogs arrive and confirm active_chat_id is NOT wiped.
        s.session_sync.active_topic_by_chat.insert(6101, 9);
        s.flush_workspace_tab_session_now(cx);
        let pre_load = load_workspace_tab_session(&dir_f).expect("saved before dialogs");
        assert_eq!(pre_load.active_chat_id, Some(6101));
        assert_eq!(pre_load.active_topic_by_chat.get(&6101), Some(&9));

        let dialogs = vec![make_chat(6101, "Cold Alpha"), make_chat(6102, "Deferred Beta")];
        s.sidebar.update(cx, |sb, sb_cx| {
            s.stage.update(sb_cx, |st, st_cx| {
                s.inspector.update(st_cx, |insp, _| {
                    let _ = apply_authoritative_chat_list(sb, st, insp, &dialogs);
                });
            });
        });
        assert!(s.try_apply_pending_restore_active_chat(cx));
        assert_eq!(s.pending_restore_active_chat_id(), None);
        assert_eq!(s.sidebar.read(cx).active_chat_id, Some(6101));
        assert_eq!(s.stage.read(cx).active_chat_id, Some(6101));
        assert_eq!(s.bot_fusion.active_side_panel_chat_id, Some(6101));
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "Cold 6101");
        assert_eq!(s.deferred_workspace_chat_ids(), vec![6102]);

        // P1 #5: Deferred chat 6102's docked & floating browser tabs are recognized as owned!
        assert!(s.is_browser_tab_owned_anywhere("browser-tab-2"));
        assert!(s.is_browser_tab_owned_anywhere("browser-tab-3"));
        assert!(!s.is_browser_tab_owned_anywhere("browser-tab-1"));

        // P1 #2: Background register_browser_tab_for_chat hydrates 6102 into parked state
        // without wiping "Deferred 6102", without orphaning float-win-62, and with exact counts.
        s.register_browser_tab_for_chat(Some(6102), "browser-tab-1".into(), true, true, cx);
        assert!(s.deferred_workspace_chat_ids().is_empty());
        let parked_6102 = s.bot_fusion.side_panel_by_chat.get(&6102).expect("parked 6102");
        assert_eq!(parked_6102.custom_tabs.len(), 1);
        assert_eq!(parked_6102.custom_tabs[0].title, "Deferred 6102");
        assert_eq!(parked_6102.browser_tab_ids, vec!["browser-tab-2", "browser-tab-1"]);
        assert_eq!(s.floating_tabs.windows_for_chat(6102).len(), 1);
        assert_eq!(s.sidebar.read(cx).side_panel_tab_counts_by_chat.get(&6102), Some(&3));
        assert_eq!(s.sidebar.read(cx).floating_window_counts_by_chat.get(&6102), Some(&1));

        s.switch_right_side_panel_to_chat(6102, cx);
        assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "Deferred 6102");
        assert_eq!(s.floating_tabs.windows_for_chat(6102).len(), 1);
    });

    // === P1 #4 & P2 #3: Docked Browser sync + empty Browser prune + Browser occlusion ===
    let dir_g = shell.read(cx).storage_layout().prepare_account_dir(&AccountScopeKey::new(server, 7007));
    save_workspace_tab_session(
        &dir_g,
        &WorkspaceTabSessionV1 {
            active_panel: Some(PersistedActiveWorkspacePanel::Chats),
            active_chat_id: Some(7101),
            browser_session: Some(PersistedBrowserSession {
                tabs: vec![
                    PersistedBrowserTab {
                        id: "browser-tab-1".into(),
                        title: "Alpha".into(),
                        url: "https://alpha.example/one".into(),
                        ..Default::default()
                    },
                    PersistedBrowserTab {
                        id: "browser-tab-2".into(),
                        title: "Beta".into(),
                        url: "https://beta.example/two".into(),
                        ..Default::default()
                    },
                ],
                active_tab_id: Some("browser-tab-1".into()),
                next_tab_seq: 3,
                ..Default::default()
            }),
            side_panels_by_chat: BTreeMap::from([
                (
                    7101,
                    PersistedRightSidePanel {
                        open: true,
                        open_tabs: vec![SidePanelPaneKind::Browser],
                        active_top_tab: Some(SidePanelPaneKind::Browser),
                        browser_tab_ids: vec!["browser-tab-2".into()],
                        active_browser_tab_id: Some("browser-tab-2".into()),
                        ..Default::default()
                    },
                ),
                (
                    7102,
                    PersistedRightSidePanel {
                        open: true,
                        open_tabs: vec![SidePanelPaneKind::Browser, SidePanelPaneKind::Files],
                        active_top_tab: Some(SidePanelPaneKind::Browser),
                        browser_tab_ids: vec!["dangling-tab-99".into()],
                        active_browser_tab_id: Some("dangling-tab-99".into()),
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        },
    )
    .expect("seed account G");
    {
        let store_g = gpui_telegram_client::LocalStore::open_with_dir(&dir_g).expect("store G");
        store_g.bind_account_scope(server, 7007);
        store_g.replace_cached_dialog_summaries(&[
            make_chat(7101, "Browser Active"),
            make_chat(7102, "Browser Empty"),
        ]);
        store_g.set_last_active_chat_id(Some(7101));
    }
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(make_auth(7007, "grace", "tok_grace_7007"), cx);
        let bw = s
            .browser_workspace
            .as_ref()
            .expect("browser workspace")
            .clone();
        assert_eq!(bw.read(cx).session.active_tab_id.as_deref(), Some("browser-tab-2"));
        assert_eq!(bw.read(cx).current_url, "https://beta.example/two");
        assert_eq!(s.bot_fusion.side_panel.state.browser.tabs.len(), 1);
        assert_eq!(s.bot_fusion.side_panel.state.browser.tabs[0].url, "https://beta.example/two");

        s.switch_right_side_panel_to_chat(7102, cx);
        assert!(!s.bot_fusion.side_panel.open_tabs.contains(&SidePanelPaneKind::Browser));
        assert_eq!(s.bot_fusion.side_panel.active_top_tab, Some(SidePanelPaneKind::Files));
        assert!(!bw.read(cx).is_side_panel_preview_active());

        // P2 #3: opening Browser workspace under What's New keeps it externally occluded.
        s.overlays.whats_new.open = true;
        let bw_occ = s.open_browser_workspace(cx);
        assert!(bw_occ.read(cx).is_externally_occluded());
        s.overlays.whats_new.open = false;
    });

    // === P1 #8: OnlineBotMiniApp with empty short_name + HostedUrl live URL fidelity ===
    let dir_h = shell.read(cx).storage_layout().prepare_account_dir(&AccountScopeKey::new(server, 8008));
    {
        let store_h = gpui_telegram_client::LocalStore::open_with_dir(&dir_h).expect("store H");
        store_h.bind_account_scope(server, 8008);
        store_h.replace_cached_dialog_summaries(&[make_chat(8101, "MiniApp Bot")]);
        store_h.set_last_active_chat_id(Some(8101));
    }
    shell.update(cx, |s, cx| {
        s.apply_authenticated_session(make_auth(8008, "heidi", "tok_heidi_8008"), cx);
        let host = s.ensure_fapp_host();
        host.install_hosted_url_app(&make_sarvakosa_hosted_manifest())
            .expect("install hosted app into account H");
        save_workspace_tab_session(
            &dir_h,
            &WorkspaceTabSessionV1 {
                active_panel: Some(PersistedActiveWorkspacePanel::Chats),
                active_chat_id: Some(8101),
                side_panels_by_chat: BTreeMap::from([(
                    8101,
                    PersistedRightSidePanel {
                        open: true,
                        miniapp_tabs: vec![
                            PersistedMiniAppTab {
                                instance_id: "miniapp-tab-1".into(),
                                kind: PersistedMiniAppTabKind::OnlineBotMiniApp {
                                    bot_username: "zenbot".into(),
                                    short_name: String::new(),
                                    app_id: None,
                                    custom_url: Some("https://mini.fabushi.example/main".into()),
                                    launch_mode: None,
                                    start_param: None,
                                },
                                app_title: "Zen Main".into(),
                                source_chat_id: Some(8101),
                            },
                            PersistedMiniAppTab {
                                instance_id: "miniapp-tab-2".into(),
                                kind: PersistedMiniAppTabKind::HostedUrl {
                                    app_id: "web.thirdparty.com.sarvakosa".into(),
                                    url: "https://sarvakosa.com/sutra/heart?chapter=2".into(),
                                    short_name: "sarvakosa".into(),
                                },
                                app_title: "Sarvakosa".into(),
                                source_chat_id: Some(8101),
                            },
                            PersistedMiniAppTab {
                                instance_id: "miniapp-tab-3".into(),
                                kind: PersistedMiniAppTabKind::HostedUrl {
                                    app_id: "web.thirdparty.com.sarvakosa".into(),
                                    url: "https://evil.attacker.example/phish".into(),
                                    short_name: "sarvakosa".into(),
                                },
                                app_title: "Sarvakosa Tampered".into(),
                                source_chat_id: Some(8101),
                            },
                        ],
                        active_miniapp_tab_id: Some("miniapp-tab-2".into()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .expect("seed account H");

        assert!(s.restore_workspace_tab_session_from_dir(&dir_h, cx));
        let tabs = &s.bot_fusion.side_panel.miniapp_tabs;
        assert_eq!(tabs.len(), 3, "online empty-short + two hosted tabs must all restore");
        assert_eq!(tabs[0].bot_username, "zenbot");
        assert!(tabs[0].short_name.is_empty());
        assert_eq!(tabs[0].url, "https://mini.fabushi.example/main");
        assert_eq!(tabs[1].url, "https://sarvakosa.com/sutra/heart?chapter=2");
        assert_eq!(tabs[1].webview.read(cx).url, "https://sarvakosa.com/sutra/heart?chapter=2");
        assert_eq!(tabs[2].url, "https://sarvakosa.com/");
    });
}
