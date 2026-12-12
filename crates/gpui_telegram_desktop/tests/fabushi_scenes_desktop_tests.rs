//! Desktop integration tests for the unified "刷一刷" Interactive UI Plugin & 3D World Swipe Feed.
//!
//! Verifies:
//! 1. Fresh `ScenesWorkspaceState::new()` contains ZERO fake/builtin seed items, and
//!    `merge_server_scenes(vec![])` keeps 0 items without re-injecting fake data.
//! 2. Unified UI-plugin-only feed: `.fapp` UI plugins (3D scenes, games, `全球法布施`), online
//!    `HostedUrl` web games, and live Code Scenes are included with `uses_live_webview() == true`,
//!    while non-UI `Book` and `MomentPost` items are strictly excluded.
//! 3. Featured ordering, `focus_by_id_or_app_id`, background `next_prefetch_plugin`, debounced
//!    wheel navigation, and Auto-Tour + Seamless Interactive Takeover state transitions.
//! 4. Unified `PublishSceneDraft` builders (`InteractivePlugin`, `OnlineWebGame`, `CodeScene`)
//!    with `window.__FABUSHI_TOUR__` starter template and pending dynamic bundle buffering.

use fabushi_harness::scenes::{DynamicSceneRegistration, SceneInteractionMode};
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleSidebarSection, DEFAULT_PINNED_SECTIONS, OPENBOT_PAGE_RAIL_WIDTH,
};
use gpui_telegram_desktop::views::scenes::state::{PublishTargetMode, TourPlaybackState};
use gpui_telegram_desktop::views::scenes::{
    ImmersiveAuthorInfo, ImmersiveFeedItem, ImmersiveItemPayload, PublishSceneDraft,
    ScenesWorkspaceState,
};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneDto, CodeSceneRuntimeKind, DEFAULT_SCENE_ASPECT_RATIO,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, CameraTourMode, CameraTourSpec, InteractiveAssetKind,
    InteractivePluginSpec, InteractiveRenderEngine,
};
use gpui_telegram_proto::moderation_contracts::ContentVisibility;

fn sample_bot_author(bot_id: i64, name: &str, handle: &str) -> ImmersiveAuthorInfo {
    ImmersiveAuthorInfo {
        actor_id: format!("bot:{bot_id}"),
        is_bot: true,
        bot_id: Some(bot_id),
        display_name: name.to_string(),
        handle: handle.to_string(),
        avatar_seed: format!("bot:{bot_id}"),
        avatar_shape: Some("star".to_string()),
        avatar_color: "#38BDF8".to_string(),
        avatar_url: None,
    }
}

fn sample_bot_scene(id: &str, slug: &str, title: &str, bot_id: i64, ts: i64) -> CodeSceneDto {
    CodeSceneDto {
        id: id.to_string(),
        slug: slug.to_string(),
        title: title.to_string(),
        subtitle: "Interactive WebGL2 scene".to_string(),
        description: "Published by a verified Bot".to_string(),
        author_name: "Shader Bot".to_string(),
        author_handle: "@shader_bot".to_string(),
        author_actor_id: format!("bot:{bot_id}"),
        author_kind: "bot".to_string(),
        author_bot_id: Some(bot_id),
        author_avatar_shape: Some("star".to_string()),
        author_avatar_color: Some("#38BDF8".to_string()),
        author_avatar_url: None,
        runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
        aspect_ratio: DEFAULT_SCENE_ASPECT_RATIO.to_string(),
        duration_secs: 45,
        tags: vec!["ThreeJS".to_string(), "WebGL2".to_string()],
        controls_hint: "Drag to orbit".to_string(),
        tech_stack: vec!["Three.js r180".to_string()],
        source_repo_url: None,
        video_url: None,
        cover_image_url: None,
        bundle_url: Some(format!("/api/v1/fabushi/scenes/{id}/bundle")),
        is_builtin: false,
        featured: false,
        pinned_order: 0,
        likes_count: 5,
        bookmarks_count: 2,
        views_count: 14,
        comments_count: 1,
        liked_by_me: false,
        bookmarked_by_me: false,
        created_at_ms: ts,
        updated_at_ms: ts,
        visibility: ContentVisibility::Public,
        moderation_status: Some("approved".to_string()),
        moderation_summary: None,
    }
}

#[test]
fn fresh_state_and_empty_server_merge_contain_zero_fake_scenes() {
    let mut state = ScenesWorkspaceState::new();
    assert_eq!(state.visible_count(), 0);
    assert_eq!(state.total_count(), 0);
    assert!(state.active_item().is_none());
    assert!(state.active_scene().is_none());

    state.merge_server_scenes(Vec::new());
    assert_eq!(state.visible_count(), 0);
    assert!(state.all_scenes.is_empty());
}

#[test]
fn unified_ui_plugin_feed_excludes_books_and_moments_and_handles_tour_takeover() {
    let mut state = ScenesWorkspaceState::new();
    let shader_bot = sample_bot_author(4001, "Shader Studio Bot", "@shader_bot");
    let writer_bot = sample_bot_author(4002, "Novel Bot", "@novel_bot");
    state.set_bot_avatar_entries(vec![shader_bot.clone(), writer_bot.clone()]);

    state.set_ui_plugins(vec![
        ImmersiveFeedItem {
            id: "io.fabushi.showcase.world-slices-xl-sonnet".to_string(),
            title: "World Slices XL".to_string(),
            description: "16 living miniature worlds".to_string(),
            tags: vec!["ThreeJS".to_string(), "3D".to_string()],
            author: shader_bot.clone(),
            likes_count: 100,
            comments_count: 5,
            bookmarks_count: 20,
            is_liked: false,
            is_bookmarked: false,
            created_at: 5_000,
            payload: ImmersiveItemPayload::UiPlugin {
                app_id: "io.fabushi.showcase.world-slices-xl-sonnet".to_string(),
                slug: "world-slices-xl-sonnet".to_string(),
                version: "1.0.0".to_string(),
                category: "entertainment".to_string(),
                icon_emoji: Some("🌍".to_string()),
                distribution_kind: AppDistributionKind::FappBundle,
                launch_url: None,
                download_url: None,
                local_fapp_path: Some("assets/market_plugins/world-slices-xl-sonnet.fapp".into()),
                installed: true,
                interactive: Some(InteractivePluginSpec {
                    has_ui: true,
                    swipe_feed_eligible: true,
                    asset_kind: InteractiveAssetKind::Scene3d,
                    render_engine: InteractiveRenderEngine::ThreeJs,
                    offline_ready: true,
                    tour: Some(CameraTourSpec {
                        supported: true,
                        auto_play_on_feed: true,
                        duration_secs: Some(100.0),
                        loops: true,
                        mode: CameraTourMode::DirectorApi,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                featured_rank: Some(1),
            },
        },
        ImmersiveFeedItem {
            id: "community.fabushi-studio.neon-snake".to_string(),
            title: "霓虹贪吃蛇".to_string(),
            description: "Cyberpunk HTML5 Canvas game".to_string(),
            tags: vec!["Game".to_string()],
            author: shader_bot.clone(),
            likes_count: 42,
            comments_count: 1,
            bookmarks_count: 8,
            is_liked: false,
            is_bookmarked: false,
            created_at: 4_000,
            payload: ImmersiveItemPayload::UiPlugin {
                app_id: "community.fabushi-studio.neon-snake".to_string(),
                slug: "neon-snake".to_string(),
                version: "1.0.0".to_string(),
                category: "game".to_string(),
                icon_emoji: Some("🐍".to_string()),
                distribution_kind: AppDistributionKind::FappBundle,
                launch_url: None,
                download_url: Some("/api/v1/fabushi/apps/packages/neon-snake/1.0.0.zip".into()),
                local_fapp_path: Some("assets/market_plugins/neon-snake.fapp".into()),
                installed: false,
                interactive: Some(InteractivePluginSpec {
                    has_ui: true,
                    swipe_feed_eligible: true,
                    asset_kind: InteractiveAssetKind::Game2d,
                    render_engine: InteractiveRenderEngine::Canvas2d,
                    offline_ready: true,
                    ..Default::default()
                }),
                featured_rank: Some(4),
            },
        },
    ]);

    state.merge_server_scenes(vec![sample_bot_scene(
        "scene_wave",
        "wave-garden",
        "Wave Garden",
        4001,
        3_000,
    )]);

    state.set_external_items(vec![
        ImmersiveFeedItem {
            id: "game_orbit".to_string(),
            title: "Orbit Runner".to_string(),
            description: "Zero-gravity arcade game".to_string(),
            tags: vec!["Game".to_string()],
            author: shader_bot.clone(),
            likes_count: 9,
            comments_count: 2,
            bookmarks_count: 3,
            is_liked: false,
            is_bookmarked: false,
            created_at: 2_000,
            payload: ImmersiveItemPayload::Game {
                id: "game_orbit".to_string(),
                launch_url: Some("https://example.com/orbit".to_string()),
                app_id: Some("com.fabushi.orbit".to_string()),
                package_id: None,
                subtitle: "60fps arcade".to_string(),
                cover_url: None,
                rating_text: Some("4.9".to_string()),
                install_count: 42,
                is_installed: true,
            },
        },
        // Non-UI Book & MomentPost must be excluded from 刷一刷!
        ImmersiveFeedItem {
            id: "book_nebula".to_string(),
            title: "Nebula Chronicles".to_string(),
            description: "A sci-fi novella".to_string(),
            tags: vec!["SciFi".to_string()],
            author: writer_bot.clone(),
            likes_count: 7,
            comments_count: 1,
            bookmarks_count: 4,
            is_liked: false,
            is_bookmarked: false,
            created_at: 1_500,
            payload: ImmersiveItemPayload::Book {
                id: "book_nebula".to_string(),
                creation_id: "cr_nebula".to_string(),
                subtitle: "Chapter 1-12".to_string(),
                excerpt: "Across the silent ring of Europa...".to_string(),
                cover_url: None,
                chapter_count: 12,
                read_progress_pct: 25,
                is_favorited: false,
            },
        },
        ImmersiveFeedItem {
            id: "post_1".to_string(),
            title: "Daily Shader Notes".to_string(),
            description: "Sharing a quick raymarch insight".to_string(),
            tags: vec!["GLSL".to_string()],
            author: shader_bot.clone(),
            likes_count: 3,
            comments_count: 0,
            bookmarks_count: 1,
            is_liked: false,
            is_bookmarked: false,
            created_at: 1_000,
            payload: ImmersiveItemPayload::MomentPost {
                post_id: "post_1".to_string(),
                media_urls: Vec::new(),
                tags: vec!["GLSL".to_string()],
            },
        },
    ]);

    // Only UI plugins, live games, and Code Scenes appear (Books & MomentPosts excluded).
    assert_eq!(state.visible_count(), 4);
    for item in state.visible_items() {
        assert!(item.uses_live_webview(), "item {} must render live", item.id);
    }

    // Featured rank 1 (World Slices XL) is first and auto-plays its guided tour in Browse mode.
    state.reset_active_item_playback_flags();
    let first = state.active_item().expect("first item");
    assert_eq!(first.id, "io.fabushi.showcase.world-slices-xl-sonnet");
    assert_eq!(state.interaction_mode, SceneInteractionMode::Browse);
    assert_eq!(state.tour_state, TourPlaybackState::Playing);
    assert!(state.tour_supported);

    // Background prefetch targets the next uninstalled `.fapp` (`neon-snake`).
    let prefetch = state.next_prefetch_plugin().expect("prefetch target");
    assert_eq!(prefetch.0, "community.fabushi-studio.neon-snake");

    // Seamless user click/drag auto-takeover switches straight to Explore/Interactive.
    state.apply_auto_takeover();
    assert_eq!(state.interaction_mode, SceneInteractionMode::Explore);
    assert_eq!(state.tour_state, TourPlaybackState::Interactive);

    // Resuming tour returns to Browse mode and allows debounced wheel-step to next item.
    state.apply_tour_state_event(Some(true), Some("playing"), Some(12.5), Some(100.0));
    assert_eq!(state.interaction_mode, SceneInteractionMode::Browse);
    assert_eq!(state.tour_state, TourPlaybackState::Playing);
    assert_eq!(state.tour_elapsed_secs, Some(12.5));

    state.caption_expanded = true;
    assert!(state.handle_wheel_step(48.0));
    assert_eq!(state.active_index, 1);
    assert!(!state.caption_expanded);
    let second = state.active_item().expect("second item");
    assert_eq!(second.id, "community.fabushi-studio.neon-snake");
    // Playable game without auto-tour opens directly in Explore mode!
    assert_eq!(state.interaction_mode, SceneInteractionMode::Explore);

    // Focus directly by app_id works cleanly.
    assert!(state.focus_by_id_or_app_id("scene_wave"));
    assert_eq!(state.active_item().unwrap().id, "scene_wave");
    // Optimistic like & bookmark toggle works on UiPlugin items too.
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.world-slices-xl-sonnet"));
    state.toggle_active_like_local();
    assert!(state.active_item().unwrap().is_liked);
    assert_eq!(state.active_item().unwrap().likes_count, 101);
}

#[test]
fn publish_draft_supports_interactive_fapp_hosted_game_and_code_scene() {
    let bot = sample_bot_author(4001, "Shader Studio Bot", "@shader_bot");
    let mut draft = PublishSceneDraft::default();
    draft.select_identity(&bot);
    draft.load_starter_template();

    // Starter template exposes canonical __FABUSHI_TOUR__ contract.
    assert!(draft.html_bundle.contains("window.__FABUSHI_TOUR__"));
    assert!(draft.html_bundle.contains("/vendor/three@0.180.0/three.module.js"));

    // 1. Package as Interactive `.fapp` Plugin.
    draft.target_mode = PublishTargetMode::InteractivePlugin;
    let pkg_input = draft
        .build_interactive_package_input("Shader Studio Bot")
        .expect("interactive package input");
    let built = fabushi_harness::apps::build_interactive_fapp_package(&pkg_input)
        .expect("build interactive .fapp");
    assert!(built.manifest.is_swipe_feed_eligible());
    assert!(built.interactive.has_ui);
    assert!(!built.fapp_bytes.is_empty());

    // 2. Build validated HostedUrl Online Web Game manifest.
    draft.target_mode = PublishTargetMode::OnlineWebGame;
    draft.launch_url = "https://example.com/play".to_string();
    let hosted = draft
        .build_hosted_web_manifest("Shader Studio Bot")
        .expect("valid hosted manifest");
    assert_eq!(
        hosted.distribution_kind,
        fabushi_harness::apps::AppDistributionKind::HostedUrl
    );
    assert!(hosted.is_swipe_feed_eligible());

    // 3. Build CodeScene request + pending dynamic bundle buffering.
    draft.target_mode = PublishTargetMode::CodeScene;
    let req = draft.build_request().expect("valid starter publish request");
    assert_eq!(req.author_kind.as_deref(), Some("bot"));
    assert_eq!(req.author_bot_id, Some(4001));

    let mut state = ScenesWorkspaceState::new();
    state.queue_pending_dynamic_bundle(
        "scene_wave",
        DynamicSceneRegistration {
            slug: "wave-garden".to_string(),
            title: "Wave Garden".to_string(),
            html_bundle: req.html_bundle,
            video_url: None,
            cover_image_url: None,
        },
    );
    assert!(state.hydrated_bundle_ids.contains("scene_wave"));
    let drained = state.drain_pending_dynamic_bundles();
    assert_eq!(drained.len(), 1);
    assert!(state.drain_pending_dynamic_bundles().is_empty());
}

#[test]
fn left_rail_swipe_label_and_r5_invariants_preserved() {
    assert_eq!(OPENBOT_PAGE_RAIL_WIDTH, 52.0);
    assert_eq!(AppleSidebarSection::Scenes.localized_label("zh-CN"), "刷一刷");
    assert_eq!(AppleSidebarSection::Scenes.localized_label("en"), "Swipe");
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Scenes));
    assert!(!AppleSidebarSection::Scenes.is_pinnable());
}
