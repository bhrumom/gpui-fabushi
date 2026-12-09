#![forbid(unsafe_code)]
//! Integration & headless GPUI tests for Fabushi desktop workspace tab-session persistence:
//! 1. Full `WorkspaceTabSessionV1` disk round-trip across offline `.fapp` plugins, hosted URL apps,
//!    online bot MiniApps, custom tabs (`Page`/`Terminal`/`Presentation`), standard side panes +
//!    vertical splits + files, shared browser session (`nav_history`/`closed_tabs`/`user_task_space`),
//!    chat-bound floating windows, Moments sub-tabs, active panel/chat/topics, and Global Floating Dock.
//! 2. Corrupt JSON, truncated files, missing version, `version == 0`, and future version (`99`)
//!    quarantining without panicking.
//! 3. Security & bounds sanitization (`javascript:`/`file:`/`data:` URL rejection, finite/range
//!    clamping, count caps, UTF-8 char-boundary truncation of multi-byte CJK text, dangling ref
//!    pruning, path-traversal `.fapp` `app_id` rejection).
//! 4. Strict per-account & Guest Mode directory isolation (`global/` vs `accounts/<slug>/`).
//! 5. Canonical fingerprint deduplication stability (timestamp-insensitive, content-sensitive).
//! 6. Headless GPUI `AppShell` E2E covering restart persistence, sequence pre-bump (P1 #1),
//!    background deferred-chat protection (P1 #2), cold-cache `active_chat_id` recovery (P1 #3),
//!    docked Browser pane sync & empty-Browser pruning (P1 #4), deferred browser ownership (P1 #5),
//!    Guest->Login Moments isolation & deferred Moments manual open (P1 #6), `$HOME/.fabushi`
//!    isolation via `GPUI_OFFLINE_TEST=1` (P1 #7), and Online MiniApp/HostedUrl fidelity (P1 #8).

#[path = "workspace_tab_persistence/headless_e2e.rs"]
mod headless_e2e;
#[path = "workspace_tab_persistence/p1_regressions.rs"]
mod p1_regressions;

use std::collections::BTreeMap;
use std::fs;

use gpui_telegram_client::AccountScopeKey;
use gpui_telegram_desktop::views::app_shell::account_isolation::AccountStorageLayout;
use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::{
    FLOATING_WINDOW_MIN_H, FLOATING_WINDOW_MIN_W,
};
use gpui_telegram_desktop::views::app_shell::tab_session_store::{
    MAX_PERSISTED_BROWSER_TABS, MAX_PERSISTED_CHATS, MAX_PERSISTED_CLOSED_BROWSER_TABS,
    MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES, MAX_PERSISTED_CUSTOM_TABS_PER_CHAT,
    MAX_PERSISTED_FLOATING_WINDOWS, MAX_PERSISTED_MINIAPP_TABS_PER_CHAT,
    MAX_PERSISTED_PRESENTATION_SLIDES, PersistedActiveWorkspacePanel, PersistedBrowserSession,
    PersistedBrowserTab, PersistedClosedBrowserTab, PersistedContentHubSection, PersistedCustomTab,
    PersistedCustomTabKind, PersistedFloatingDock, PersistedFloatingGameTarget,
    PersistedFloatingMediaKind, PersistedFloatingTabContent, PersistedFloatingWindow,
    PersistedFullViewBotDockMode, PersistedMiniAppTab, PersistedMiniAppTabKind,
    PersistedMomentsFeedTab, PersistedMomentsGamesFilter, PersistedMomentsProfileTab,
    PersistedMomentsShopFilter, PersistedMomentsState, PersistedMomentsSubView,
    PersistedMomentsWorksFilter, PersistedRightSidePanel, SIDE_PANEL_LOWER_SHARE_MAX,
    SIDE_PANEL_LOWER_SHARE_MIN, SIDE_PANEL_WIDTH_MAX_PX, SIDE_PANEL_WIDTH_MIN_PX,
    WORKSPACE_TAB_SESSION_FILE, WorkspaceTabSessionV1, load_workspace_tab_session,
    save_workspace_tab_session, serialize_workspace_tab_session_canonical,
};
use gpui_telegram_desktop::views::openbot::side_panel::{
    SETTINGS_PANEL_DEFAULT, SidePanelPaneKind,
};

#[test]
fn test_workspace_tab_session_full_disk_roundtrip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let session = WorkspaceTabSessionV1 {
        saved_at_unix_ms: 1_760_000_000_123,
        active_panel: Some(PersistedActiveWorkspacePanel::Community),
        active_chat_id: Some(101),
        active_topic_by_chat: BTreeMap::from([(101, 7), (202, 19)]),
        browser_session: Some(PersistedBrowserSession {
            tabs: vec![
                PersistedBrowserTab {
                    id: "browser-tab-1".into(),
                    title: "Fabushi Docs".into(),
                    url: "https://docs.fabushi.example/guide".into(),
                    nav_history: vec![
                        "https://docs.fabushi.example".into(),
                        "https://docs.fabushi.example/guide".into(),
                    ],
                    nav_index: 1,
                    profile_id: "default".into(),
                    profile_hue: Some(210),
                },
                PersistedBrowserTab {
                    id: "browser-tab-4".into(),
                    title: "Zen Studio".into(),
                    url: "https://studio.fabushi.example".into(),
                    nav_history: vec!["https://studio.fabushi.example".into()],
                    nav_index: 0,
                    profile_id: "work".into(),
                    profile_hue: Some(140),
                },
            ],
            active_tab_id: Some("browser-tab-4".into()),
            next_tab_seq: 5,
            closed_tabs: vec![PersistedClosedBrowserTab {
                title: "Recently Closed".into(),
                url: "https://closed.fabushi.example/post".into(),
                index: 1,
                profile_id: Some("default".into()),
                profile_hue: Some(180),
            }],
            page_tabs_shown: true,
            inspector_open: true,
            inspector_tab: Some("copilot".into()),
            user_task_space_tab_ids: vec!["browser-tab-1".into(), "browser-tab-4".into()],
        }),
        moments: Some(PersistedMomentsState {
            sub_view: PersistedMomentsSubView::ProfileAlbum {
                actor_id: "did:fabushi:zen".into(),
            },
            feed_tab: PersistedMomentsFeedTab::Music,
            profile_tab: PersistedMomentsProfileTab::Media,
            music_filter: PersistedMomentsWorksFilter::Mine,
            books_filter: PersistedMomentsWorksFilter::All,
            games_filter: PersistedMomentsGamesFilter::Installed,
            shop_filter: PersistedMomentsShopFilter::OnSale,
        }),
        unscoped_side_panel: None,
        side_panels_by_chat: BTreeMap::from([
            (
                101,
                PersistedRightSidePanel {
                    open: true,
                    width_px: 560.0,
                    lower_share: 0.38,
                    maximized: false,
                    user_resized_width: true,
                    pre_fullscreen_width_px: Some(520.0),
                    full_view_showing_bot: false,
                    full_view_bot_dock_mode: PersistedFullViewBotDockMode::ComposerBar,
                    open_tabs: vec![
                        SidePanelPaneKind::Feed,
                        SidePanelPaneKind::Browser,
                        SidePanelPaneKind::Files,
                    ],
                    active_top_tab: Some(SidePanelPaneKind::Browser),
                    split_bottom_pane: Some(SidePanelPaneKind::Files),
                    browser_tab_ids: vec!["browser-tab-1".into(), "browser-tab-4".into()],
                    active_browser_tab_id: Some("browser-tab-4".into()),
                    browser_page_tabs_shown: true,
                    miniapp_tabs: vec![
                        PersistedMiniAppTab {
                            instance_id: "miniapp-tab-1".into(),
                            kind: PersistedMiniAppTabKind::OfflineFapp {
                                app_id: "com.fabushi.zen".into(),
                            },
                            app_title: "全球法布施 / 禅房".into(),
                            source_chat_id: Some(101),
                        },
                        PersistedMiniAppTab {
                            instance_id: "miniapp-tab-2".into(),
                            kind: PersistedMiniAppTabKind::HostedUrl {
                                app_id: "com.fabushi.hosted.docs".into(),
                                url: "https://docs.fabushi.example/app".into(),
                                short_name: "docs".into(),
                            },
                            app_title: "Hosted Docs".into(),
                            source_chat_id: Some(101),
                        },
                        PersistedMiniAppTab {
                            instance_id: "miniapp-tab-3".into(),
                            kind: PersistedMiniAppTabKind::OnlineBotMiniApp {
                                bot_username: "zenbot".into(),
                                short_name: "meditate".into(),
                                app_id: Some("mini-meditate".into()),
                                custom_url: Some("https://mini.fabushi.example/meditate".into()),
                                launch_mode: Some("full_size".into()),
                                start_param: Some("room=1".into()),
                            },
                            app_title: "Meditation MiniApp".into(),
                            source_chat_id: Some(101),
                        },
                    ],
                    active_miniapp_tab_id: None,
                    custom_tabs: vec![
                        PersistedCustomTab {
                            id: "custom-1".into(),
                            title: "禅房笔记".into(),
                            kind: PersistedCustomTabKind::Page {
                                body: "# 全球法布施\n持久化测试".into(),
                            },
                        },
                        PersistedCustomTab {
                            id: "custom-2".into(),
                            title: "Shell".into(),
                            kind: PersistedCustomTabKind::Terminal {
                                cwd: Some("/tmp".into()),
                            },
                        },
                        PersistedCustomTab {
                            id: "custom-3".into(),
                            title: "Q4 Deck".into(),
                            kind: PersistedCustomTabKind::Presentation {
                                slides: vec![
                                    ("Cover".into(), "Welcome".into()),
                                    ("Roadmap".into(), "Persistence v1".into()),
                                ],
                                active_slide_idx: 1,
                            },
                        },
                    ],
                    active_custom_tab_id: None,
                    files_open_paths: vec!["/tmp/demo.md".into()],
                    files_active_path: Some("/tmp/demo.md".into()),
                },
            ),
            (
                202,
                PersistedRightSidePanel {
                    open: true,
                    width_px: 480.0,
                    open_tabs: vec![SidePanelPaneKind::Tasks],
                    active_top_tab: Some(SidePanelPaneKind::Tasks),
                    ..Default::default()
                },
            ),
        ]),
        floating_windows: vec![
            PersistedFloatingWindow {
                id: "float-win-1".into(),
                bound_chat_id: 101,
                content: PersistedFloatingTabContent::MiniApp(PersistedMiniAppTab {
                    instance_id: "miniapp-tab-9".into(),
                    kind: PersistedMiniAppTabKind::OfflineFapp {
                        app_id: "com.fabushi.zen".into(),
                    },
                    app_title: "Floating Zen".into(),
                    source_chat_id: Some(101),
                }),
                pos_x: 40.0,
                pos_y: 64.0,
                width: 390.0,
                height: 510.0,
                z_order: 2,
                collapsed: false,
            },
            PersistedFloatingWindow {
                id: "float-win-2".into(),
                bound_chat_id: 101,
                content: PersistedFloatingTabContent::BrowserTab {
                    tab_id: "browser-tab-1".into(),
                    title: "Fabushi Docs".into(),
                    url: "https://docs.fabushi.example/guide".into(),
                },
                pos_x: 120.0,
                pos_y: 90.0,
                width: 440.0,
                height: 460.0,
                z_order: 3,
                collapsed: true,
            },
            PersistedFloatingWindow {
                id: "float-win-3".into(),
                bound_chat_id: 202,
                content: PersistedFloatingTabContent::CustomTab(PersistedCustomTab {
                    id: "custom-9".into(),
                    title: "Scratch".into(),
                    kind: PersistedCustomTabKind::Page {
                        body: "Floating note".into(),
                    },
                }),
                pos_x: 24.0,
                pos_y: 36.0,
                width: 410.0,
                height: 420.0,
                z_order: 1,
                collapsed: false,
            },
            PersistedFloatingWindow {
                id: "float-win-4".into(),
                bound_chat_id: 202,
                content: PersistedFloatingTabContent::SidePane(SidePanelPaneKind::Files),
                pos_x: 64.0,
                pos_y: 80.0,
                width: 380.0,
                height: 400.0,
                z_order: 4,
                collapsed: false,
            },
        ],
        floating_dock: Some(PersistedFloatingDock {
            kind: PersistedFloatingMediaKind::Game,
            active_item_id: Some("game-zen-go".into()),
            active_track_id: None,
            title: "Zen Go".into(),
            subtitle: "Paused session".into(),
            cover_emoji: "♟".into(),
            cover_image_url: Some("https://cdn.fabushi.example/go.png".into()),
            game_target: Some(PersistedFloatingGameTarget::InstalledFapp {
                app_id: "com.fabushi.go".into(),
                version: Some("1.2.0".into()),
            }),
        }),
        ..Default::default()
    };

    save_workspace_tab_session(tmp.path(), &session).expect("save session");
    let loaded = load_workspace_tab_session(tmp.path()).expect("load session");

    assert_eq!(loaded.active_panel, Some(PersistedActiveWorkspacePanel::Community));
    assert_eq!(loaded.active_chat_id, Some(101));
    assert_eq!(loaded.active_topic_by_chat, BTreeMap::from([(101, 7), (202, 19)]));

    let bs = loaded.browser_session.as_ref().expect("browser session");
    assert_eq!(bs.tabs.len(), 2);
    assert_eq!(bs.tabs[0].nav_history.len(), 2);
    assert_eq!(bs.tabs[0].nav_index, 1);
    assert_eq!(bs.active_tab_id.as_deref(), Some("browser-tab-4"));
    assert_eq!(bs.closed_tabs.len(), 1);
    assert_eq!(bs.inspector_tab.as_deref(), Some("copilot"));
    assert_eq!(bs.user_task_space_tab_ids, vec!["browser-tab-1", "browser-tab-4"]);

    let sp101 = &loaded.side_panels_by_chat[&101];
    assert!(sp101.open && sp101.user_resized_width);
    assert_eq!(sp101.width_px, 560.0);
    assert_eq!(sp101.active_top_tab, Some(SidePanelPaneKind::Browser));
    assert_eq!(sp101.split_bottom_pane, Some(SidePanelPaneKind::Files));
    assert_eq!(sp101.miniapp_tabs.len(), 3);
    assert_eq!(sp101.custom_tabs.len(), 3);
    assert_eq!(sp101.files_open_paths, vec!["/tmp/demo.md"]);
    assert_eq!(sp101.files_active_path.as_deref(), Some("/tmp/demo.md"));
    assert_eq!(loaded.floating_windows.len(), 4);

    let moments = loaded.moments.as_ref().expect("moments");
    assert_eq!(
        moments.sub_view,
        PersistedMomentsSubView::ProfileAlbum {
            actor_id: "did:fabushi:zen".into()
        }
    );
    assert_eq!(moments.feed_tab, PersistedMomentsFeedTab::Music);
    assert_eq!(moments.music_filter, PersistedMomentsWorksFilter::Mine);

    let dock = loaded.floating_dock.as_ref().expect("floating dock");
    assert_eq!(dock.kind, PersistedFloatingMediaKind::Game);
    assert_eq!(dock.active_item_id.as_deref(), Some("game-zen-go"));
}

#[test]
fn test_corrupt_truncated_missing_and_future_version_files_quarantined() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join(WORKSPACE_TAB_SESSION_FILE);
    let bad_payloads = [
        "{not-json",
        "",
        r#"{"active_chat_id": 1}"#,
        r#"{"version": 0}"#,
        r#"{"version": 99}"#,
    ];
    for payload in bad_payloads {
        fs::write(&target, payload).expect("write bad payload");
        assert!(
            load_workspace_tab_session(tmp.path()).is_none(),
            "bad payload must cleanly return None: {payload}"
        );
        assert!(
            !target.exists(),
            "quarantined bad payload must be moved away from canonical path"
        );
    }
    let quarantined_count = fs::read_dir(tmp.path())
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .count();
    assert_eq!(quarantined_count, bad_payloads.len());
}

#[test]
fn test_security_and_bounds_sanitization() {
    let oversized_zh = "全球法布施".repeat(MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES / 15 + 32);
    assert!(oversized_zh.len() > MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES);

    let mut browser_tabs: Vec<PersistedBrowserTab> = vec![
        PersistedBrowserTab { id: "bad-js".into(), url: "javascript:alert(1)".into(), ..Default::default() },
        PersistedBrowserTab { id: "bad-file".into(), url: "file:///etc/passwd".into(), ..Default::default() },
        PersistedBrowserTab { id: "bad-data".into(), url: "data:text/html,<h1>x</h1>".into(), ..Default::default() },
    ];
    for i in 1..=(MAX_PERSISTED_BROWSER_TABS + 10) {
        browser_tabs.push(PersistedBrowserTab {
            id: format!("browser-tab-{i}"),
            title: format!("Tab {i}"),
            url: format!("https://safe.example/p/{i}"),
            nav_history: vec!["javascript:void(0)".into(), format!("https://safe.example/p/{i}")],
            nav_index: 1,
            ..Default::default()
        });
    }

    let closed_tabs: Vec<PersistedClosedBrowserTab> = (0..(MAX_PERSISTED_CLOSED_BROWSER_TABS + 8))
        .map(|i| PersistedClosedBrowserTab {
            title: format!("Closed {i}"),
            url: if i == 0 { "file:///etc/shadow".into() } else { format!("https://closed.example/{i}") },
            index: i,
            profile_id: None,
            profile_hue: None,
        })
        .collect();

    let mut side_panels_by_chat = BTreeMap::new();
    for cid in 1..=(MAX_PERSISTED_CHATS as u64 + 10) {
        side_panels_by_chat.insert(
            cid,
            PersistedRightSidePanel {
                open: true,
                width_px: 420.0,
                open_tabs: vec![SidePanelPaneKind::Files],
                active_top_tab: Some(SidePanelPaneKind::Files),
                ..Default::default()
            },
        );
    }
    let active_chat_id = 999u64;
    side_panels_by_chat.insert(
        active_chat_id,
        PersistedRightSidePanel {
            open: true,
            width_px: f32::NAN,
            lower_share: -5.0,
            pre_fullscreen_width_px: Some(99_999.0),
            open_tabs: vec![SidePanelPaneKind::Feed, SidePanelPaneKind::Feed],
            active_top_tab: Some(SidePanelPaneKind::Settings),
            browser_tab_ids: vec!["bad-js".into(), "browser-tab-1".into(), "dangling".into()],
            active_browser_tab_id: Some("dangling".into()),
            miniapp_tabs: (0..(MAX_PERSISTED_MINIAPP_TABS_PER_CHAT + 6))
                .map(|i| PersistedMiniAppTab {
                    instance_id: format!("m-{i}"),
                    kind: if i == 0 {
                        PersistedMiniAppTabKind::OfflineFapp { app_id: "../escape/bad".into() }
                    } else if i == 1 {
                        PersistedMiniAppTabKind::HostedUrl {
                            app_id: "bad-hosted".into(),
                            url: "javascript:alert(2)".into(),
                            short_name: "bad".into(),
                        }
                    } else {
                        PersistedMiniAppTabKind::OfflineFapp { app_id: format!("com.fabushi.app.{i}") }
                    },
                    app_title: format!("App {i}"),
                    source_chat_id: Some(active_chat_id),
                })
                .collect(),
            active_miniapp_tab_id: Some("m-0".into()),
            custom_tabs: (0..(MAX_PERSISTED_CUSTOM_TABS_PER_CHAT + 5))
                .map(|i| PersistedCustomTab {
                    id: format!("c-{i}"),
                    title: format!("Custom {i}"),
                    kind: if i == 0 {
                        PersistedCustomTabKind::Page { body: oversized_zh.clone() }
                    } else {
                        PersistedCustomTabKind::Presentation {
                            slides: (0..(MAX_PERSISTED_PRESENTATION_SLIDES + 10))
                                .map(|s| (format!("S{s}"), "Body".into()))
                                .collect(),
                            active_slide_idx: 999,
                        }
                    },
                })
                .collect(),
            active_custom_tab_id: Some("nonexistent".into()),
            ..Default::default()
        },
    );

    let floating_windows: Vec<PersistedFloatingWindow> = (0..(MAX_PERSISTED_FLOATING_WINDOWS + 6))
        .map(|i| PersistedFloatingWindow {
            id: format!("fw-{i}"),
            bound_chat_id: active_chat_id,
            content: if i == 0 {
                PersistedFloatingTabContent::BrowserTab {
                    tab_id: "bad-js".into(),
                    title: "XSS".into(),
                    url: "javascript:alert(1)".into(),
                }
            } else {
                PersistedFloatingTabContent::SidePane(SidePanelPaneKind::Files)
            },
            pos_x: f32::INFINITY,
            pos_y: -40.0,
            width: 5.0,
            height: 50_000.0,
            z_order: i as u64,
            collapsed: false,
        })
        .collect();

    let mut session = WorkspaceTabSessionV1 {
        active_chat_id: Some(active_chat_id),
        browser_session: Some(PersistedBrowserSession {
            tabs: browser_tabs,
            active_tab_id: Some("bad-js".into()),
            next_tab_seq: 1,
            closed_tabs,
            inspector_tab: Some("invalid-tab".into()),
            user_task_space_tab_ids: vec!["bad-js".into(), "browser-tab-1".into()],
            ..Default::default()
        }),
        side_panels_by_chat,
        floating_windows,
        ..Default::default()
    };

    session.sanitize();

    let bs = session.browser_session.as_ref().expect("browser");
    assert_eq!(bs.tabs.len(), MAX_PERSISTED_BROWSER_TABS);
    assert!(bs.tabs.iter().all(|t| t.url.starts_with("https://")));
    assert_eq!(bs.active_tab_id.as_deref(), Some("browser-tab-1"));
    assert_eq!(bs.closed_tabs.len(), MAX_PERSISTED_CLOSED_BROWSER_TABS);
    assert!(bs.closed_tabs.iter().all(|t| t.url.starts_with("https://")));
    assert_eq!(bs.inspector_tab, None);
    assert_eq!(bs.user_task_space_tab_ids, vec!["browser-tab-1"]);

    assert_eq!(session.side_panels_by_chat.len(), MAX_PERSISTED_CHATS);
    let sp = session.side_panels_by_chat.get(&active_chat_id).expect("active chat retained");
    assert_eq!(sp.width_px, SETTINGS_PANEL_DEFAULT);
    assert!(sp.width_px >= SIDE_PANEL_WIDTH_MIN_PX && sp.width_px <= SIDE_PANEL_WIDTH_MAX_PX);
    assert_eq!(sp.lower_share, SIDE_PANEL_LOWER_SHARE_MIN);
    assert!(sp.lower_share <= SIDE_PANEL_LOWER_SHARE_MAX);
    assert_eq!(sp.pre_fullscreen_width_px, Some(SIDE_PANEL_WIDTH_MAX_PX));
    assert_eq!(sp.open_tabs, vec![SidePanelPaneKind::Feed]);
    assert_eq!(sp.active_top_tab, None);
    assert_eq!(sp.browser_tab_ids, vec!["browser-tab-1"]);
    assert_eq!(sp.active_browser_tab_id.as_deref(), Some("browser-tab-1"));
    assert_eq!(sp.miniapp_tabs.len(), MAX_PERSISTED_MINIAPP_TABS_PER_CHAT);
    assert_eq!(sp.active_miniapp_tab_id, None);
    assert_eq!(sp.custom_tabs.len(), MAX_PERSISTED_CUSTOM_TABS_PER_CHAT);
    assert_eq!(sp.active_custom_tab_id, None);
    match &sp.custom_tabs[0].kind {
        PersistedCustomTabKind::Page { body } => {
            assert!(body.len() <= MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES);
            assert!(body.is_char_boundary(body.len()));
            assert!(body.starts_with("全球法布施"));
        }
        other => panic!("expected truncated Page, got {other:?}"),
    }
    match &sp.custom_tabs[1].kind {
        PersistedCustomTabKind::Presentation { slides, active_slide_idx } => {
            assert_eq!(slides.len(), MAX_PERSISTED_PRESENTATION_SLIDES);
            assert_eq!(*active_slide_idx, MAX_PERSISTED_PRESENTATION_SLIDES - 1);
        }
        other => panic!("expected clamped Presentation, got {other:?}"),
    }

    assert_eq!(session.floating_windows.len(), MAX_PERSISTED_FLOATING_WINDOWS);
    assert!(session.floating_windows.iter().all(|w| w.id != "fw-0"));
    assert!(session.floating_windows[0].width >= FLOATING_WINDOW_MIN_W);
    assert!(session.floating_windows[0].height >= FLOATING_WINDOW_MIN_H);
    assert!(session.floating_windows[0].pos_x.is_finite());
    assert_eq!(session.floating_windows[0].pos_y, 0.0);
}

#[test]
fn test_account_and_guest_directory_isolation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let layout = AccountStorageLayout::new(tmp.path());
    let server = "http://127.0.0.1:18080";
    let guest_dir = layout.ensure_global_dir();
    let dir_a = layout.prepare_account_dir(&AccountScopeKey::new(server, 1001));
    let dir_b = layout.prepare_account_dir(&AccountScopeKey::new(server, 2002));

    let guest_session = WorkspaceTabSessionV1 {
        active_panel: Some(PersistedActiveWorkspacePanel::Chats),
        unscoped_side_panel: Some(PersistedRightSidePanel {
            open: true,
            custom_tabs: vec![PersistedCustomTab {
                id: "custom-1".into(),
                title: "Guest Note".into(),
                kind: PersistedCustomTabKind::Page { body: "guest-only".into() },
            }],
            active_custom_tab_id: Some("custom-1".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let account_a_session = WorkspaceTabSessionV1 {
        active_panel: Some(PersistedActiveWorkspacePanel::ContentHub(
            PersistedContentHubSection::AppStore,
        )),
        active_chat_id: Some(5001),
        ..Default::default()
    };
    let account_b_session = WorkspaceTabSessionV1 {
        active_panel: Some(PersistedActiveWorkspacePanel::Browser),
        active_chat_id: Some(6002),
        ..Default::default()
    };

    save_workspace_tab_session(&guest_dir, &guest_session).expect("save guest");
    save_workspace_tab_session(&dir_a, &account_a_session).expect("save a");
    save_workspace_tab_session(&dir_b, &account_b_session).expect("save b");

    let loaded_guest = load_workspace_tab_session(&guest_dir).expect("load guest");
    let loaded_a = load_workspace_tab_session(&dir_a).expect("load a");
    let loaded_b = load_workspace_tab_session(&dir_b).expect("load b");

    assert_eq!(loaded_guest.active_chat_id, None);
    assert_eq!(
        loaded_guest.unscoped_side_panel.as_ref().unwrap().custom_tabs[0].title,
        "Guest Note"
    );
    assert_eq!(loaded_a.active_chat_id, Some(5001));
    assert!(loaded_a.unscoped_side_panel.is_none());
    assert_eq!(loaded_b.active_chat_id, Some(6002));
    assert_eq!(loaded_b.active_panel, Some(PersistedActiveWorkspacePanel::Browser));
}

#[test]
fn test_canonical_fingerprint_dedup_stability() {
    let mut s1 = WorkspaceTabSessionV1 {
        saved_at_unix_ms: 1_700_000_000_000,
        active_panel: Some(PersistedActiveWorkspacePanel::Chats),
        active_chat_id: Some(77),
        side_panels_by_chat: BTreeMap::from([(
            77,
            PersistedRightSidePanel {
                open: true,
                width_px: 500.0,
                open_tabs: vec![SidePanelPaneKind::Files],
                active_top_tab: Some(SidePanelPaneKind::Files),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let fp1 = serialize_workspace_tab_session_canonical(&s1).expect("fp1");
    s1.saved_at_unix_ms = 1_888_888_888_888;
    let fp2 = serialize_workspace_tab_session_canonical(&s1).expect("fp2");
    assert_eq!(fp1, fp2, "changing only saved_at_unix_ms must keep canonical bytes identical");

    s1.side_panels_by_chat.get_mut(&77).unwrap().width_px = 640.0;
    let fp3 = serialize_workspace_tab_session_canonical(&s1).expect("fp3");
    assert_ne!(fp1, fp3, "mutating layout width must change canonical fingerprint");
}

#[test]
fn test_online_miniapp_empty_short_name_and_hosted_live_url_roundtrip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let session = WorkspaceTabSessionV1 {
        active_chat_id: Some(88),
        side_panels_by_chat: BTreeMap::from([(
            88,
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
                        app_title: "Main WebApp".into(),
                        source_chat_id: Some(88),
                    },
                    PersistedMiniAppTab {
                        instance_id: "miniapp-tab-2".into(),
                        kind: PersistedMiniAppTabKind::HostedUrl {
                            app_id: "web.thirdparty.com.sarvakosa".into(),
                            url: "https://sarvakosa.com/sutra/heart?chapter=2".into(),
                            short_name: "sarvakosa".into(),
                        },
                        app_title: "Sarvakosa".into(),
                        source_chat_id: Some(88),
                    },
                ],
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    save_workspace_tab_session(tmp.path(), &session).expect("save");
    let loaded = load_workspace_tab_session(tmp.path()).expect("load");
    let tabs = &loaded.side_panels_by_chat[&88].miniapp_tabs;
    assert_eq!(tabs.len(), 2);
    assert!(matches!(
        &tabs[0].kind,
        PersistedMiniAppTabKind::OnlineBotMiniApp { short_name, custom_url, .. }
            if short_name.is_empty() && custom_url.as_deref() == Some("https://mini.fabushi.example/main")
    ));
    assert!(matches!(
        &tabs[1].kind,
        PersistedMiniAppTabKind::HostedUrl { url, .. }
            if url == "https://sarvakosa.com/sutra/heart?chapter=2"
    ));
}

#[test]
fn test_headless_appshell_workspace_tab_persistence_restart_lazy_hydration_and_occlusion() {
    headless_e2e::run_restart_lazy_hydration_and_occlusion_test(
        "test_headless_appshell_workspace_tab_persistence_restart_lazy_hydration_and_occlusion",
    );
}

#[test]
fn test_headless_appshell_p1_regressions_deferred_cold_cache_browser_moments_and_miniapps() {
    p1_regressions::run_p1_regressions_test(
        "test_headless_appshell_p1_regressions_deferred_cold_cache_browser_moments_and_miniapps",
    );
}
