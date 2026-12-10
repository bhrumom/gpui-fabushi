//! Desktop integration tests for Fabushi Code Scenes ("视界 · 代码场景").
//!
//! Verifies:
//! 1. Douyin-style `Scenes` entry is pinned on the 52px `PageRail` (`AppleSidebarSection::Scenes`),
//!    pinnable in `RailMoreMenu`, and upgrades legacy v2 default pin configs automatically.
//! 2. `ScenesWorkspaceState` opens directly on *The Pilot* (`the-pilot`, `RezAIT00/agent-demos`),
//!    with real companion scenes for immediate vertical up/down Douyin switching.
//! 3. Debounced wheel gestures, up/down wrapping, guest like/bookmark + `Saved` tab,
//!    publish draft starter template, and workspace tab persistence (`PersistedActiveWorkspacePanel::Scenes`).

use fabushi_harness::scenes::SCENE_SLUG_THE_PILOT;
use gpui_telegram_desktop::theme::IconName;
use gpui_telegram_desktop::views::app_shell::tab_session_store::PersistedActiveWorkspacePanel;
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleSidebarSection, DEFAULT_PINNED_SECTIONS, PAGE_RAIL_PINS_FILE, PINNABLE_SECTIONS,
    load_page_rail_pins,
};
use gpui_telegram_desktop::views::nav_rail::NavDestination;
use gpui_telegram_desktop::views::scenes::{PublishSceneDraft, ScenesWorkspaceState};
use gpui_telegram_desktop::views::shell::ActiveWorkspacePanel;
use gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneFeedTab;

#[test]
fn scenes_entry_pinned_on_page_rail_and_migrates_v2_defaults() {
    assert!(DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Scenes));
    assert!(PINNABLE_SECTIONS.contains(&AppleSidebarSection::Scenes));
    assert!(AppleSidebarSection::Scenes.is_pinnable());
    assert_eq!(AppleSidebarSection::Scenes.icon_name(), IconName::HubScenes);
    assert_eq!(AppleSidebarSection::Scenes.localized_label("zh-CN"), "视界");
    assert_eq!(AppleSidebarSection::Scenes.localized_label("en"), "Scenes");
    assert_eq!(
        AppleSidebarSection::Scenes.element_id(),
        "apple-sidebar-nav-scenes"
    );
    assert_eq!(NavDestination::Scenes.icon_name(), IconName::HubScenes);
    assert!(!IconName::HubScenes.embedded_bytes().is_empty());

    // Legacy v2 default pins automatically receive Scenes right after Community
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join(PAGE_RAIL_PINS_FILE),
        r#"{"version":2,"pinned_sections":["workflows","community","remote_computer"]}"#,
    )
    .expect("write v2 pins");
    let migrated = load_page_rail_pins(tmp.path());
    assert_eq!(
        migrated,
        vec![
            AppleSidebarSection::Workflows,
            AppleSidebarSection::Community,
            AppleSidebarSection::Scenes,
            AppleSidebarSection::RemoteComputer,
        ]
    );
}

#[test]
fn scenes_workspace_state_starts_on_the_pilot_and_switches_douyin_style() {
    let mut state = ScenesWorkspaceState::new();
    assert!(state.visible_count() >= 4);

    let first = state.active_scene().expect("first scene");
    assert_eq!(first.slug, SCENE_SLUG_THE_PILOT);
    assert!(
        first
            .source_repo_url
            .as_deref()
            .unwrap_or("")
            .contains("RezAIT00/agent-demos/tree/main/prompts/the-pilot")
    );
    assert!(
        first
            .video_url
            .as_deref()
            .unwrap_or("")
            .contains("the-pilot_share.mp4")
    );

    // Wheel down switches to scene #2; immediate second wheel within debounce window is ignored.
    assert!(state.handle_wheel_step(48.0));
    assert_eq!(state.active_index, 1);
    assert!(!state.handle_wheel_step(48.0));
    assert_eq!(state.active_index, 1);

    // Explicit step_prev returns cleanly to The Pilot.
    assert!(state.step_prev());
    assert_eq!(state.active_index, 0);
    assert!(state.is_active_the_pilot());

    // Bookmark + Saved tab
    let likes_before = state.active_scene().unwrap().likes_count;
    state.toggle_active_like_local();
    assert_eq!(state.active_scene().unwrap().likes_count, likes_before + 1);
    state.toggle_active_bookmark_local();
    state.set_tab(CodeSceneFeedTab::Saved);
    assert_eq!(state.visible_count(), 1);
    assert_eq!(state.active_scene().unwrap().slug, SCENE_SLUG_THE_PILOT);

    // Publish starter template builds a valid scene request
    let mut draft = PublishSceneDraft::default();
    draft.load_starter_template();
    let req = draft.build_request().expect("starter publish request");
    assert!(req.html_bundle.contains("WebGLRenderer"));

    // Persisted workspace panel roundtrips cleanly
    let persisted: PersistedActiveWorkspacePanel = ActiveWorkspacePanel::Scenes.into();
    assert_eq!(persisted, PersistedActiveWorkspacePanel::Scenes);
    let restored: ActiveWorkspacePanel = persisted.into();
    assert_eq!(restored, ActiveWorkspacePanel::Scenes);
}
