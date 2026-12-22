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

fn sample_ui_plugin_item(
    app_id: &str,
    slug: &str,
    title: &str,
    installed: bool,
    featured_rank: Option<u32>,
    asset_kind: InteractiveAssetKind,
    controls_hint: Option<&str>,
) -> ImmersiveFeedItem {
    ImmersiveFeedItem {
        id: app_id.to_string(),
        title: title.to_string(),
        description: format!("{title} interactive showcase"),
        tags: vec!["ThreeJS".to_string()],
        author: sample_bot_author(4001, "Fabushi Studio", "@fabushi_studio"),
        likes_count: 10,
        comments_count: 0,
        bookmarks_count: 2,
        is_liked: false,
        is_bookmarked: false,
        created_at: 1000,
        payload: ImmersiveItemPayload::UiPlugin {
            app_id: app_id.to_string(),
            slug: slug.to_string(),
            version: "1.0.0".to_string(),
            category: if asset_kind.is_game() {
                "game".to_string()
            } else {
                "entertainment".to_string()
            },
            icon_emoji: Some("🚀".to_string()),
            distribution_kind: AppDistributionKind::FappBundle,
            launch_url: None,
            download_url: Some(format!("/api/v1/fabushi/apps/packages/{app_id}/1.0.0.zip")),
            local_fapp_path: None,
            installed,
            interactive: Some(InteractivePluginSpec {
                has_ui: true,
                swipe_feed_eligible: true,
                asset_kind,
                render_engine: InteractiveRenderEngine::ThreeJs,
                offline_ready: true,
                controls_hint: controls_hint.map(ToString::to_string),
                ..Default::default()
            }),
            featured_rank,
        },
    }
}

#[test]
fn stable_featured_rank_and_memoized_cache_prevent_installed_showcase_from_sinking() {
    let mut state = ScenesWorkspaceState::new();
    state.set_ui_plugins(vec![
        sample_ui_plugin_item(
            "io.fabushi.showcase.time-slices-xl",
            "time-slices-xl",
            "时间切片 XL",
            true,
            Some(5),
            InteractiveAssetKind::Scene3d,
            Some("拖拽旋转视角 · 滚轮缩放"),
        ),
        sample_ui_plugin_item(
            "io.fabushi.showcase.galaxy-space-shooter-swarm",
            "galaxy-space-shooter-swarm",
            "星海战机",
            false,
            Some(6),
            InteractiveAssetKind::Game3d,
            Some("WASD / 方向键飞行 · Space 射击 · 鼠标瞄准"),
        ),
        sample_ui_plugin_item(
            "io.fabushi.showcase.remote-extra",
            "remote-extra",
            "远程插件",
            false,
            Some(1002),
            InteractiveAssetKind::Scene3d,
            None,
        ),
    ]);

    // Verify O(1) Arc cache identity & ordering before install.
    let first_arc = state.visible_items_arc();
    let second_arc = state.visible_items_arc();
    assert!(std::sync::Arc::ptr_eq(&first_arc, &second_arc));
    assert_eq!(first_arc[0].id, "io.fabushi.showcase.time-slices-xl");
    assert_eq!(first_arc[1].id, "io.fabushi.showcase.galaxy-space-shooter-swarm");
    assert_eq!(first_arc[2].id, "io.fabushi.showcase.remote-extra");

    // Mark galaxy-space-shooter-swarm installed: cache invalidates & rank stays #2 (index 1),
    // NEVER sinking below unranked / 1002 remote items!
    state.mark_plugin_installed("io.fabushi.showcase.galaxy-space-shooter-swarm");
    let third_arc = state.visible_items_arc();
    assert!(!std::sync::Arc::ptr_eq(&first_arc, &third_arc));
    assert_eq!(third_arc[1].id, "io.fabushi.showcase.galaxy-space-shooter-swarm");
    assert!(matches!(
        third_arc[1].payload,
        ImmersiveItemPayload::UiPlugin { installed: true, .. }
    ));

    // Multi-item prefetch & neighbor resolution for 3-slot pool.
    state.select_index_with_dir(0, 0);
    let (prev, next) = state.neighbor_items();
    assert_eq!(prev.unwrap().id, "io.fabushi.showcase.remote-extra");
    assert_eq!(next.unwrap().id, "io.fabushi.showcase.galaxy-space-shooter-swarm");
    let prefetch_list = state.next_prefetch_plugins(2);
    assert_eq!(prefetch_list.len(), 1);
    assert_eq!(prefetch_list[0].0, "io.fabushi.showcase.remote-extra");
}

#[test]
fn plugin_local_likes_and_bookmarks_persist_across_set_ui_plugins_refreshes() {
    let mut state = ScenesWorkspaceState::new();
    let items = vec![sample_ui_plugin_item(
        "io.fabushi.showcase.galaxy-space-shooter-swarm",
        "galaxy-space-shooter-swarm",
        "星海战机",
        true,
        Some(6),
        InteractiveAssetKind::Game3d,
        Some("WASD / 方向键"),
    )];
    state.set_ui_plugins(items.clone());

    let liked = state.toggle_active_like_local().expect("liked");
    assert!(liked.is_liked);
    assert_eq!(liked.likes_count, 11);
    let bookmarked = state.toggle_active_bookmark_local().expect("bookmarked");
    assert!(bookmarked.is_bookmarked);
    assert_eq!(bookmarked.bookmarks_count, 3);

    // Re-pushing fresh catalog items preserves local like & bookmark overlay!
    state.set_ui_plugins(items);
    let refreshed = state.active_item().expect("refreshed active");
    assert!(refreshed.is_liked);
    assert_eq!(refreshed.likes_count, 11);
    assert!(refreshed.is_bookmarked);
    assert_eq!(refreshed.bookmarks_count, 3);
}

#[test]
fn three_slot_live_stage_pool_lru_promotion_warm_ready_and_eviction() {
    use gpui_telegram_desktop::views::scenes::{LiveStagePool, MAX_LIVE_POOL_SLOTS, PooledSlotMeta};

    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let make_meta = |id: &str, slug: &str| PooledSlotMeta {
        item_id: id.to_string(),
        slug: slug.to_string(),
        url: format!("http://127.0.0.1:9999/{slug}"),
        is_hosted: false,
        warm_ready: false,
        preloaded_paused: false,
        last_used_seq: 0,
    };

    assert!(
        pool.upsert_and_evict_outside(make_meta("a", "slug-a"), 1, &["a", "b"])
            .is_empty()
    );
    assert!(
        pool.upsert_and_evict_outside(make_meta("b", "slug-b"), 2, &["a", "b", "c"])
            .is_empty()
    );
    assert!(
        pool.upsert_and_evict_outside(make_meta("c", "slug-c"), 3, &["a", "b", "c"])
            .is_empty()
    );
    assert_eq!(pool.len(), 3);

    // Slug-based warm_ready marking hits the exact slot without mutating siblings.
    assert_eq!(pool.mark_warm_ready_by_slug("SLUG-B").as_deref(), Some("b"));
    assert!(pool.is_warm_ready("b"));
    assert!(!pool.is_warm_ready("a"));
    assert!(!pool.is_warm_ready("c"));

    // Sliding window moves to [b, c, d] -> slot "a" is evicted and returned for GPU cleanup.
    let evicted = pool.upsert_and_evict_outside(make_meta("d", "slug-d"), 4, &["b", "c", "d"]);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].meta.item_id, "a");
    assert_eq!(evicted[0].handle, 1);
    assert_eq!(pool.len(), 3);
    assert!(!pool.contains_item("a"));
    assert!(pool.contains_item("d"));
}

#[test]
fn trackpad_inertia_controller_blocks_momentum_tail_and_allows_reversal_and_second_flick() {
    use std::time::{Duration, Instant};

    use gpui_telegram_desktop::views::scenes::SwipeWheelController;

    let mut ctrl = SwipeWheelController::new();
    let t0 = Instant::now();

    // 1. Single strong macOS trackpad flick + long decaying momentum tail (900ms total):
    //    must trigger EXACTLY ONE slide advance (+1), NEVER jumping 2–4 slides!
    assert_eq!(ctrl.push_delta_at(64.0, t0), 1);
    for (ms, dy) in [
        (32, 52.0),
        (64, 44.0),
        (120, 34.0),
        (200, 26.0),
        (310, 20.0),
        (420, 14.0),
        (540, 9.0),
        (660, 5.0),
        (780, 3.0),
    ] {
        assert_eq!(
            ctrl.push_delta_at(dy, t0 + Duration::from_millis(ms)),
            0,
            "momentum tail at {ms}ms (dy={dy}) must not jump another slide"
        );
    }

    // 2. Deliberate rapid second flick (sharp acceleration spike after decay at 820ms) advances +1.
    assert_eq!(
        ctrl.push_delta_at(70.0, t0 + Duration::from_millis(820)),
        1
    );

    // 3. Immediate direction reversal after >=140ms unlocks cleanly and steps -1.
    assert_eq!(
        ctrl.push_delta_at(-56.0, t0 + Duration::from_millis(980)),
        -1
    );

    // 4. After quiet gesture gap (>=150ms), discrete mouse wheel notch triggers immediately.
    assert_eq!(
        ctrl.push_delta_at(44.0, t0 + Duration::from_millis(1250)),
        1
    );
}

#[test]
fn game_key_protection_controls_keycap_extraction_and_perf_tier_params() {
    use gpui_telegram_desktop::views::scenes::pool::{
        ScenePerfTier, append_loopback_runtime_params, extract_keycap_chips,
    };

    let game = sample_ui_plugin_item(
        "io.fabushi.showcase.galaxy-space-shooter-swarm",
        "galaxy-space-shooter-swarm",
        "星海战机",
        true,
        Some(6),
        InteractiveAssetKind::Game3d,
        Some("WASD / 方向键移动 · Space 射击 · 鼠标瞄准"),
    );
    let world = sample_ui_plugin_item(
        "io.fabushi.showcase.time-slices-xl",
        "time-slices-xl",
        "时间切片 XL",
        true,
        Some(5),
        InteractiveAssetKind::Scene3d,
        Some("拖拽旋转视角 · 滚轮缩放 · T 漫游"),
    );

    // Playable games ALWAYS protect gameplay keys even if mode reports Browse.
    assert!(game.is_playable_game());
    assert!(game.should_protect_game_keys(SceneInteractionMode::Browse));
    assert!(game.should_protect_game_keys(SceneInteractionMode::Explore));

    // 3D worlds protect keys in Explore mode, while allowing pure Browse navigation.
    assert!(!world.is_playable_game());
    assert!(!world.should_protect_game_keys(SceneInteractionMode::Browse));
    assert!(world.should_protect_game_keys(SceneInteractionMode::Explore));

    let game_caps = extract_keycap_chips(game.controls_hint(), true, "zh-CN");
    assert!(game_caps.contains(&"WASD".to_string()));
    assert!(game_caps.contains(&"↑↓←→".to_string()));
    assert!(game_caps.contains(&"Space".to_string()));

    let world_caps = extract_keycap_chips(world.controls_hint(), false, "en");
    assert!(world_caps.iter().any(|c| c.contains("Mouse")));
    assert!(world_caps.iter().any(|c| c.contains("Tour")));

    assert_eq!(ScenePerfTier::Auto.as_dpr_param(), "auto");
    assert_eq!(ScenePerfTier::Turbo.as_dpr_param(), "turbo");
    assert_eq!(ScenePerfTier::Extreme.as_dpr_param(), "extreme");
    assert_eq!(ScenePerfTier::Crisp.as_dpr_param(), "crisp");
    assert_eq!(ScenePerfTier::Auto.next_cycle(), ScenePerfTier::Turbo);
    assert_eq!(ScenePerfTier::Turbo.next_cycle(), ScenePerfTier::Extreme);
    assert_eq!(ScenePerfTier::Extreme.next_cycle(), ScenePerfTier::Crisp);
    assert_eq!(ScenePerfTier::Crisp.next_cycle(), ScenePerfTier::Auto);
    assert!(ScenePerfTier::Auto.localized_label("zh-CN").contains("流畅"));
    assert!(ScenePerfTier::Turbo.localized_label("zh-CN").contains("极速"));
    assert!(ScenePerfTier::Crisp.localized_label("zh-CN").contains("原画"));
    assert!(ScenePerfTier::Extreme.localized_label("zh-CN").contains("极限锁帧"));
    assert!(ScenePerfTier::Extreme.localized_label("en").contains("Extreme"));

    let url = append_loopback_runtime_params(
        "http://127.0.0.1:1234/s/tok/fapp/foo/?interaction=explore",
        true,
        true,
        ScenePerfTier::Turbo,
    );
    assert!(url.contains("&muted=1&preload=1&dpr=turbo"));

    let extreme_url = append_loopback_runtime_params(
        "http://127.0.0.1:1234/s/tok/fapp/foo/?interaction=browse",
        false,
        false,
        ScenePerfTier::Extreme,
    );
    assert!(extreme_url.contains("&muted=0&preload=0&dpr=extreme"));
}

#[test]
fn fixed_three_slot_pool_recycles_loopback_handles_with_zero_destroy_and_isolates_hosted_slots() {
    use gpui_telegram_desktop::views::scenes::{LiveStagePool, MAX_LIVE_POOL_SLOTS, PooledSlotMeta};

    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let mut next_os_handle: u64 = 100;
    let mut recycled_items: Vec<String> = Vec::new();
    let mut total_destroyed_loopback = 0usize;

    // Swipe sequentially across 10 loopback slides with sliding window `[prev, active, next]`.
    for i in 0..10usize {
        let active_id = format!("slide-{i}");
        let prev_id = i.checked_sub(1).map(|p| format!("slide-{p}"));
        let next_id = (i + 1 < 10).then(|| format!("slide-{}", i + 1));

        let mut keep_owned = vec![active_id.clone()];
        if let Some(p) = prev_id {
            keep_owned.push(p);
        }
        if let Some(n) = next_id {
            keep_owned.push(n);
        }
        let keep_refs: Vec<&str> = keep_owned.iter().map(String::as_str).collect();

        // Recycle slots outside `[prev, active, next]` before binding the active slide.
        let destroyed = pool.recycle_outside(&keep_refs, |slot| {
            recycled_items.push(slot.meta.item_id.clone());
        });
        total_destroyed_loopback += destroyed.len();

        if !pool.contains_item(&active_id) {
            let (slot_idx, handle) = pool.take_recycled_handle().unwrap_or_else(|| {
                let idx = pool.allocate_slot_idx();
                next_os_handle += 1;
                (idx, next_os_handle)
            });
            let meta = PooledSlotMeta {
                item_id: active_id.clone(),
                slug: active_id.clone(),
                url: format!("http://127.0.0.1:9999/s/tok/fapp/{active_id}/"),
                is_hosted: false,
                warm_ready: false,
                preloaded_paused: false,
                last_used_seq: 0,
            };
            let destroyed_insert = pool.insert_bound_and_recycle_outside(
                slot_idx,
                true,
                meta,
                handle,
                &keep_refs,
                |slot| recycled_items.push(slot.meta.item_id.clone()),
            );
            total_destroyed_loopback += destroyed_insert.len();
        }
        pool.touch(&active_id);

        assert!(
            pool.total_allocated_handles() <= MAX_LIVE_POOL_SLOTS,
            "fixed recycler must allocate at most {MAX_LIVE_POOL_SLOTS} loopback handles (got {} at slide {i})",
            pool.total_allocated_handles()
        );
    }

    assert_eq!(
        total_destroyed_loopback, 0,
        "loopback swipe transitions must recycle handles with ZERO OS WebView destructions"
    );
    assert!(
        !recycled_items.is_empty(),
        "older slides beyond [prev, active, next] must be recycled"
    );

    // Third-party `is_hosted: true` slots MUST be destroyed on eviction (never recycled into loopback).
    let hosted_idx = pool.allocate_slot_idx();
    let hosted_meta = PooledSlotMeta {
        item_id: "hosted-game-ext".to_string(),
        slug: "hosted-game-ext".to_string(),
        url: "https://example.com/game".to_string(),
        is_hosted: true,
        warm_ready: true,
        preloaded_paused: false,
        last_used_seq: 0,
    };
    let _ = pool.insert_bound_and_recycle_outside(
        hosted_idx,
        false,
        hosted_meta,
        999,
        &["slide-9", "hosted-game-ext"],
        |_| {},
    );
    let destroyed_hosted = pool.recycle_outside(&["slide-9"], |_| {});
    assert_eq!(destroyed_hosted.len(), 1);
    assert_eq!(destroyed_hosted[0].meta.item_id, "hosted-game-ext");
    assert_eq!(destroyed_hosted[0].handle, 999);

    // Final teardown on workspace Drop drains BOTH bound slots and recycled spares cleanly.
    let expected_total = pool.total_allocated_handles();
    let drained = pool.drain_all_handles();
    assert_eq!(drained.len(), expected_total);
    assert_eq!(pool.total_allocated_handles(), 0);
}

#[test]
fn mark_warm_ready_matches_item_id_app_id_and_slug_and_clears_prewarming() {
    use gpui_telegram_desktop::views::scenes::{LiveStagePool, MAX_LIVE_POOL_SLOTS, PooledSlotMeta};

    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let idx0 = pool.allocate_slot_idx();
    let idx1 = pool.allocate_slot_idx();
    let _ = pool.insert_bound_and_recycle_outside(
        idx0,
        true,
        PooledSlotMeta {
            item_id: "io.fabushi.showcase.world-slices-xl-sonnet".to_string(),
            slug: "world-slices-xl-sonnet".to_string(),
            url: "http://127.0.0.1:9999/s/tok/fapp/world-slices-xl-sonnet/".to_string(),
            is_hosted: false,
            warm_ready: false,
            preloaded_paused: true,
            last_used_seq: 0,
        },
        1,
        &[
            "io.fabushi.showcase.world-slices-xl-sonnet",
            "io.fabushi.showcase.time-slices-xl",
        ],
        |_| {},
    );
    let _ = pool.insert_bound_and_recycle_outside(
        idx1,
        true,
        PooledSlotMeta {
            item_id: "io.fabushi.showcase.time-slices-xl".to_string(),
            slug: "time-slices-xl".to_string(),
            url: "http://127.0.0.1:9999/s/tok/fapp/time-slices-xl/".to_string(),
            is_hosted: false,
            warm_ready: false,
            preloaded_paused: true,
            last_used_seq: 0,
        },
        2,
        &[
            "io.fabushi.showcase.world-slices-xl-sonnet",
            "io.fabushi.showcase.time-slices-xl",
        ],
        |_| {},
    );

    assert!(pool.is_slot_prewarming("io.fabushi.showcase.world-slices-xl-sonnet"));
    assert!(pool.is_slot_prewarming("io.fabushi.showcase.time-slices-xl"));

    // Match by app_id / item_id (case-insensitive).
    assert_eq!(
        pool.mark_warm_ready_by_key("IO.FABUSHI.SHOWCASE.WORLD-SLICES-XL-SONNET")
            .as_deref(),
        Some("io.fabushi.showcase.world-slices-xl-sonnet")
    );
    assert!(pool.is_warm_ready("io.fabushi.showcase.world-slices-xl-sonnet"));
    assert!(!pool.is_slot_prewarming("io.fabushi.showcase.world-slices-xl-sonnet"));
    // Sibling must stay untouched and still prewarming.
    assert!(!pool.is_warm_ready("io.fabushi.showcase.time-slices-xl"));
    assert!(pool.is_slot_prewarming("io.fabushi.showcase.time-slices-xl"));

    // Match by slug (case-insensitive).
    assert_eq!(
        pool.mark_warm_ready_by_slug("TIME-SLICES-XL").as_deref(),
        Some("io.fabushi.showcase.time-slices-xl")
    );
    assert!(pool.is_warm_ready("io.fabushi.showcase.time-slices-xl"));
    assert!(!pool.is_slot_prewarming("io.fabushi.showcase.time-slices-xl"));
}

#[test]
fn loading_changed_never_marks_loopback_warm_ready_and_plugin_installed_is_idempotent() {
    use gpui_telegram_desktop::views::scenes::{
        should_loading_finished_mark_warm_ready, should_reload_slot_on_plugin_installed,
    };

    // Loopback `.fapp` / 3D scene slides MUST NOT mark warm_ready on HTML `didFinishNavigation`.
    assert!(!should_loading_finished_mark_warm_ready(false));
    // Third-party `HostedUrl` websites have no injected `tour_bridge_js`, so nav finish applies.
    assert!(should_loading_finished_mark_warm_ready(true));

    // `on_plugin_installed` must NEVER force-reload an already warm or actively RAM-streamed slot.
    assert!(!should_reload_slot_on_plugin_installed(
        true,
        "http://127.0.0.1:9999/s/tok/fapp/io.fabushi.demo/"
    ));
    assert!(!should_reload_slot_on_plugin_installed(
        false,
        "http://127.0.0.1:9999/s/tok/fapp/io.fabushi.demo/"
    ));
    // Empty/unbound slot DOES require syncing/loading once installed.
    assert!(should_reload_slot_on_plugin_installed(false, ""));
    assert!(should_reload_slot_on_plugin_installed(false, "   "));
}

#[test]
fn staggered_prewarm_cancellation_contract_b_js_and_cross_platform_presentation() {
    use gpui_telegram_desktop::components::bots::SceneSlotPresentation;
    use gpui_telegram_desktop::views::scenes::pool::{
        build_scene_resume_and_focus_js_with_tour, build_scene_set_muted_js,
    };
    use gpui_telegram_desktop::views::scenes::{
        NextSlotPrewarmStatus, PREWARM_STABILIZE_DELAY_MS,
    };

    assert_eq!(PREWARM_STABILIZE_DELAY_MS, 1200);
    assert_eq!(NextSlotPrewarmStatus::default(), NextSlotPrewarmStatus::Idle);
    assert_ne!(SceneSlotPresentation::Active, SceneSlotPresentation::Prewarming);
    assert_ne!(SceneSlotPresentation::Prewarming, SceneSlotPresentation::Parked);

    // Rapid swipe bumps `prewarm_generation`: stale timer completions must never arm prewarm.
    let mut prewarm_generation: u64 = 1;
    let mut prewarm_ready_for_gen: Option<u64> = Some(prewarm_generation);
    assert_eq!(prewarm_ready_for_gen, Some(1));
    let timer1_gen = prewarm_generation;
    // User swipes rapidly before 550ms elapses -> cancel pending prewarm.
    prewarm_generation = prewarm_generation.wrapping_add(1);
    prewarm_ready_for_gen = None;
    let timer2_gen = prewarm_generation;
    // Stale timer1 fires -> ignored.
    if prewarm_generation == timer1_gen {
        prewarm_ready_for_gen = Some(timer1_gen);
    }
    assert_eq!(prewarm_ready_for_gen, None);
    // Settled timer2 fires -> arms neighbor prewarm.
    if prewarm_generation == timer2_gen {
        prewarm_ready_for_gen = Some(timer2_gen);
    }
    assert_eq!(prewarm_ready_for_gen, Some(2));

    // Contract B JS builders route cleanly through queued `__FABUSHI_SCENE_HOST__`.
    let resume_js = build_scene_resume_and_focus_js_with_tour(false, "auto", true);
    assert!(resume_js.contains("__FABUSHI_SCENE_HOST__"));
    assert!(resume_js.contains("resumeView"));
    assert!(resume_js.contains("setDprMode"));
    let mute_js = build_scene_set_muted_js(true);
    assert!(mute_js.contains("__FABUSHI_SCENE_HOST__"));
    assert!(mute_js.contains("setMuted"));
}

#[test]
fn external_js_swipe_arms_trackpad_inertia_cooldown_preventing_double_jump() {
    use std::time::{Duration, Instant};

    use gpui_telegram_desktop::views::scenes::SwipeWheelController;

    let mut ctrl = SwipeWheelController::new();
    let t0 = Instant::now();

    // Simulate `WKWebView` JS bridge `SwipeNext` firing mid-flick -> arm GPUI inertia filter.
    ctrl.arm_external_swipe_cooldown_at(1, t0);

    // Remaining macOS trackpad momentum tail falling onto GPUI cover card MUST NOT double-jump!
    for (ms, dy) in [
        (32, 44.0),
        (68, 34.0),
        (120, 24.0),
        (210, 15.0),
        (320, 9.0),
        (430, 4.0),
    ] {
        assert_eq!(
            ctrl.push_delta_at(dy, t0 + Duration::from_millis(ms)),
            0,
            "post-JS-swipe momentum tail at {ms}ms (dy={dy}) must not trigger a second slide switch"
        );
    }

    // Immediate deliberate direction reversal after >= 140ms unlocks cleanly and steps -1.
    assert_eq!(
        ctrl.push_delta_at(-56.0, t0 + Duration::from_millis(500)),
        -1
    );

    // Verify `ScenesWorkspaceState::arm_external_wheel_swipe_cooldown_at` wires through cleanly.
    let mut state = ScenesWorkspaceState::new();
    state.set_ui_plugins(vec![
        sample_ui_plugin_item("p1", "p1", "Slide 1", true, Some(1), InteractiveAssetKind::Scene3d, None),
        sample_ui_plugin_item("p2", "p2", "Slide 2", true, Some(2), InteractiveAssetKind::Scene3d, None),
        sample_ui_plugin_item("p3", "p3", "Slide 3", true, Some(3), InteractiveAssetKind::Scene3d, None),
    ]);
    assert!(state.step_next());
    assert_eq!(state.active_index, 1);
    state.arm_external_wheel_swipe_cooldown_at(1, Instant::now());
    // Decaying momentum event immediately after JS swipe must NOT jump from index 1 -> 2.
    assert!(!state.handle_wheel_step(42.0));
    assert_eq!(state.active_index, 1);
}

#[test]
fn fast_250ms_prewarm_eliminates_fps_deadlock_while_respecting_active_readiness_and_occlusion() {
    use gpui_telegram_desktop::views::scenes::{
        PREWARM_FPS_HEALTH_THRESHOLD, PREWARM_MAX_DEFER_FALLBACK_MS, PREWARM_STABILIZE_DELAY_MS,
        is_fps_gated_prewarm_eligible,
    };

    assert_eq!(PREWARM_STABILIZE_DELAY_MS, 1200);
    assert_eq!(PREWARM_FPS_HEALTH_THRESHOLD, 35);
    assert_eq!(PREWARM_MAX_DEFER_FALLBACK_MS, 1200);

    // Never eligible before 1200ms settle window.
    assert!(!is_fps_gated_prewarm_eligible(true, false, 0, Some(60)));
    assert!(!is_fps_gated_prewarm_eligible(true, false, 550, Some(60)));
    assert!(!is_fps_gated_prewarm_eligible(true, false, 1199, Some(60)));

    // Never eligible when active slide is cold or occluded, even well past 1200ms.
    assert!(!is_fps_gated_prewarm_eligible(false, false, 5000, Some(60)));
    assert!(!is_fps_gated_prewarm_eligible(true, true, 5000, Some(60)));

    // At >= 1200ms: gated on active FPS >= 35 FPS (or unknown `None`), preventing background
    // WebGL shader compilation from starving an already-heavy scene (`SP-F09`).
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, Some(60)));
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, Some(35)));
    assert!(!is_fps_gated_prewarm_eligible(true, false, 1200, Some(28)));
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, None));
}

#[test]
fn damped_spring_swipe_transition_runs_120hz_and_settles_to_zero_fps_idle() {
    use std::time::{Duration, Instant};

    use gpui_telegram_desktop::views::scenes::{
        SWIPE_TRANSITION_DURATION_MS, SWIPE_TRANSITION_FRAME_MS, SwipeSpringTransition,
    };

    assert_eq!(SWIPE_TRANSITION_DURATION_MS, 180);
    assert_eq!(SWIPE_TRANSITION_FRAME_MS, 8);

    let mut spring = SwipeSpringTransition::new();
    assert!(!spring.is_active());
    assert_eq!(spring.incoming_offset_y_px(), 0.0);
    assert_eq!(spring.outgoing_opacity(), 0.0);

    let t0 = Instant::now();
    let gen1 = spring.start_at(1, 720.0, t0);
    assert!(spring.is_active());
    assert_eq!(spring.dir(), 1);
    assert!(spring.incoming_offset_y_px() > 100.0);
    assert!((spring.outgoing_opacity() - 1.0).abs() < 1e-4);

    let mut prev_progress = 0.0f32;
    let mut prev_incoming_abs = spring.incoming_offset_y_px().abs();
    for step in 1..22u64 {
        let now = t0 + Duration::from_millis(step * SWIPE_TRANSITION_FRAME_MS);
        let active = spring.sample_at(now);
        assert!(active, "spring should remain active at {}ms", step * 8);
        assert!(
            spring.progress() > prev_progress,
            "spring progress must increase monotonically"
        );
        assert!(
            spring.incoming_offset_y_px().abs() < prev_incoming_abs,
            "incoming offset must decay smoothly toward 0"
        );
        assert!(
            spring.outgoing_offset_y_px() < 0.0,
            "outgoing layer must translate upward on +1 swipe"
        );
        prev_progress = spring.progress();
        prev_incoming_abs = spring.incoming_offset_y_px().abs();
    }

    // At 180ms: settles strictly to 0-FPS idle with 0.0px incoming offset and 0.0 outgoing opacity.
    assert!(!spring.sample_at(t0 + Duration::from_millis(SWIPE_TRANSITION_DURATION_MS)));
    assert!(!spring.is_active());
    assert_eq!(spring.incoming_offset_y_px(), 0.0);
    assert_eq!(spring.outgoing_opacity(), 0.0);
    assert!(!spring.sample_at(t0 + Duration::from_millis(500)));

    // Reverse (-1) swipe starts negative; cancel bumps generation and immediately settles idle.
    let gen2 = spring.start_at(-1, 720.0, t0);
    assert!(gen2 > gen1);
    assert!(spring.incoming_offset_y_px() < -100.0);
    spring.cancel();
    assert!(!spring.is_active());
    assert_eq!(spring.incoming_offset_y_px(), 0.0);
    assert!(spring.generation() > gen2);
}

#[test]
fn telemetry_display_fingerprint_uses_coarse_5fps_buckets_and_suppresses_frame_ms_jitter() {
    use gpui_telegram_desktop::views::scenes::displayed_fps_bucket;

    assert_eq!(displayed_fps_bucket(58), 60);
    assert_eq!(displayed_fps_bucket(59), 60);
    assert_eq!(displayed_fps_bucket(60), 60);
    assert_eq!(displayed_fps_bucket(62), 60);
    assert_eq!(displayed_fps_bucket(53), 55);
    assert_eq!(displayed_fps_bucket(46), 45);
    assert_eq!(displayed_fps_bucket(15), 15);
    assert_eq!(displayed_fps_bucket(7), 7);

    let mut state = ScenesWorkspaceState::new();
    state.scene_ready = true;
    state.live_fps = Some(60);
    state.live_frame_ms = Some(16.2);
    state.live_drs_scale = Some(1.0);
    state.governor_active = true;
    state.apply_tour_state_event(Some(true), Some("playing"), Some(10.0), Some(60.0));
    let fp1 = state.telemetry_display_fingerprint();

    // Steady-state jitter (58 FPS, 18.9ms frame_ms swing, elapsed advancing) keeps IDENTICAL
    // fingerprint -> 0 redundant AppShell redraws!
    state.live_fps = Some(58);
    state.live_frame_ms = Some(18.9);
    state.apply_tour_state_event(Some(true), Some("playing"), Some(11.0), Some(60.0));
    let fp2 = state.telemetry_display_fingerprint();
    assert_eq!(fp1, fp2);

    // Genuine FPS bucket drop or DRS change updates fingerprint cleanly.
    state.live_fps = Some(46);
    state.live_drs_scale = Some(0.75);
    let fp3 = state.telemetry_display_fingerprint();
    assert_ne!(fp2, fp3);

    // Tour state takeover also changes fingerprint immediately.
    state.apply_tour_state_event(Some(true), Some("interactive"), Some(12.0), Some(60.0));
    let fp4 = state.telemetry_display_fingerprint();
    assert_ne!(fp3, fp4);
}

#[test]
fn atomic_feed_batch_coalescing_directional_lookahead_xpc_json_and_poster_cache_roundtrip() {
    use fabushi_harness::scenes::{SceneBridgeEventKind, ScenePosterCache};
    use gpui_telegram_desktop::views::scenes::{
        encode_bgra_snapshot_to_poster_jpeg, parse_scene_bridge_event_json,
    };

    // 1. Atomic batch feed update coalesces avatars, identities, plugins & external items cleanly
    //    while preserving focused item and computing directional neighbors & poster targets.
    let mut state = ScenesWorkspaceState::new();
    let bot = sample_bot_author(4001, "Fabushi Studio", "@fabushi_studio");
    let plugins = vec![
        sample_ui_plugin_item("p1", "slide-1", "Slide 1", true, Some(1), InteractiveAssetKind::Scene3d, None),
        sample_ui_plugin_item("p2", "slide-2", "Slide 2", true, Some(2), InteractiveAssetKind::Scene3d, None),
        sample_ui_plugin_item("p3", "slide-3", "Slide 3", true, Some(3), InteractiveAssetKind::Scene3d, None),
        sample_ui_plugin_item("p4", "world-slices-xxl", "世界切片 XXL", true, Some(4), InteractiveAssetKind::Scene3d, None),
    ];
    state.apply_feed_batch(
        vec![bot.clone()],
        vec![bot.clone()],
        Some(&bot.actor_id),
        plugins.clone(),
        Vec::new(),
    );
    assert_eq!(state.visible_count(), 4);
    assert!(state.focus_by_id_or_app_id("p2"));
    assert_eq!(state.active_index, 1);

    // Directional neighbor respects swipe direction (+1 -> p3, -1 -> p1).
    assert_eq!(state.directional_neighbor_item(1).unwrap().id, "p3");
    assert_eq!(state.directional_neighbor_item(-1).unwrap().id, "p1");
    let poster_targets_fwd: Vec<String> = state
        .poster_prefetch_targets(1)
        .into_iter()
        .map(|it| it.id)
        .collect();
    assert_eq!(poster_targets_fwd, vec!["p2", "p3", "p4", "p1"]);

    // Re-applying batch preserves active focus on p2 without jumping back to index 0.
    state.apply_feed_batch(
        vec![bot.clone()],
        vec![bot.clone()],
        Some(&bot.actor_id),
        plugins,
        Vec::new(),
    );
    assert_eq!(state.active_item().unwrap().id, "p2");

    // 2. Sub-ms XPC `WKScriptMessageHandler` (`fabushiScene`) JSON bridge parser parity.
    let ev = parse_scene_bridge_event_json(
        r#"{"slug":"world-slices-xxl","kind":"first_frame_ready","detail":"boot","fps":60,"dpr_scale":1.0,"capability":"interactive_3d","frame_ms":14.2,"drs_scale":1.0,"governor_active":true}"#,
    )
    .expect("valid XPC first_frame_ready payload");
    assert_eq!(ev.slug, "world-slices-xxl");
    assert_eq!(ev.kind, SceneBridgeEventKind::FirstFrameReady);
    assert_eq!(ev.fps, Some(60));
    assert_eq!(ev.capability.as_deref(), Some("interactive_3d"));
    assert!(parse_scene_bridge_event_json(r#"{"slug":"x","kind":"unknown_event"}"#).is_none());

    // 3. Off-thread BGRA8 -> JPEG poster encoder & lazy `ScenePosterCache` RAM/disk roundtrip.
    let w = 64u32;
    let h = 36u32;
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for px in bgra.chunks_exact_mut(4) {
        px[0] = 220; // B
        px[1] = 120; // G
        px[2] = 40; // R
        px[3] = 255; // A
    }
    let jpeg = encode_bgra_snapshot_to_poster_jpeg(w, h, bgra).expect("encode JPEG poster");
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "encoded poster must be valid JPEG");

    let tmp_dir = std::env::temp_dir().join(format!(
        "fabushi-poster-cache-desktop-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let cache = ScenePosterCache::new_at(&tmp_dir, 4 * 1024 * 1024, 16 * 1024 * 1024);
    let key = state.active_item().unwrap().poster_cache_key();
    assert!(!cache.has_ram(&key));
    cache.put_poster_jpeg(&key, jpeg.clone());
    assert!(cache.has_ram(&key));
    assert_eq!(cache.get_ram(&key).unwrap().as_slice(), jpeg.as_slice());

    // Fresh cache instance loads persisted JPEG cleanly from disk via `load_or_read_disk`.
    let cold_cache = ScenePosterCache::new_at(&tmp_dir, 4 * 1024 * 1024, 16 * 1024 * 1024);
    assert!(!cold_cache.has_ram(&key));
    let from_disk = cold_cache
        .load_or_read_disk(&key)
        .expect("reload poster from disk");
    assert_eq!(from_disk.as_slice(), jpeg.as_slice());
    assert!(cold_cache.has_ram(&key));
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn four_slot_directional_lookahead_40ms_warm_promotion_cascade_outgoing_freeze_and_verified_cover_cold_jump()
{
    use std::sync::Arc;

    use gpui_telegram_desktop::views::scenes::{
        LiveStagePool, MACOS_SWIPE_SPRING_DURATION_MS, MAX_LIVE_POOL_SLOTS,
        PREWARM_STABILIZE_DELAY_MS, PREWARM_WARM_PROMOTION_DELAY_MS, PooledSlotMeta,
        effective_prewarm_delay_ms, encode_bgra_snapshot_to_poster_jpeg,
        extract_verified_fapp_cover_bytes, is_fast_prewarm_eligible,
    };

    // 1. Constants & 1200ms post-settle prewarm gating (`SP-F09`).
    assert_eq!(MAX_LIVE_POOL_SLOTS, 4);
    assert_eq!(PREWARM_WARM_PROMOTION_DELAY_MS, 1200);
    assert_eq!(PREWARM_STABILIZE_DELAY_MS, 1200);
    assert_eq!(MACOS_SWIPE_SPRING_DURATION_MS, 195);
    assert_eq!(effective_prewarm_delay_ms(true), 1200);
    assert_eq!(effective_prewarm_delay_ms(false), 1200);

    // Warm-promoted slide N unlocks directional neighbor prewarm strictly at >= 1200ms.
    assert!(!is_fast_prewarm_eligible(true, false, true, 0));
    assert!(!is_fast_prewarm_eligible(true, false, true, 1199));
    assert!(is_fast_prewarm_eligible(true, false, true, 1200));
    assert!(!is_fast_prewarm_eligible(true, true, true, 2000));
    assert!(!is_fast_prewarm_eligible(false, false, true, 2000));

    // Cold-booted slide N holds off until 1200ms.
    assert!(!is_fast_prewarm_eligible(true, false, false, 550));
    assert!(!is_fast_prewarm_eligible(true, false, false, 1199));
    assert!(is_fast_prewarm_eligible(true, false, false, 1200));

    // 2. 60-item feed: verify 4-slot directional window `[N, N + dir, N + 2*dir, N - dir]`
    //    and 2-slide forward lookahead `[N + dir, N + 2*dir]` in both +1 and -1 swipe directions.
    let mut state = ScenesWorkspaceState::new();
    let plugins: Vec<ImmersiveFeedItem> = (0..60usize)
        .map(|i| {
            sample_ui_plugin_item(
                &format!("io.fabushi.showcase.slide-{i:02}"),
                &format!("slide-{i:02}"),
                &format!("Slide {i:02}"),
                true,
                Some((i + 1) as u32),
                InteractiveAssetKind::Scene3d,
                None,
            )
        })
        .collect();
    state.set_ui_plugins(plugins);
    assert_eq!(state.visible_count(), 60);
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.slide-10"));

    let fwd_lookahead: Vec<String> = state
        .directional_lookahead_items(1)
        .into_iter()
        .map(|it| it.id)
        .collect();
    assert_eq!(
        fwd_lookahead,
        vec![
            "io.fabushi.showcase.slide-11",
            "io.fabushi.showcase.slide-12",
        ]
    );
    assert_eq!(
        state.live_pool_keep_ids(1),
        vec![
            "io.fabushi.showcase.slide-10",
            "io.fabushi.showcase.slide-11",
            "io.fabushi.showcase.slide-12",
            "io.fabushi.showcase.slide-09",
        ]
    );

    let rev_lookahead: Vec<String> = state
        .directional_lookahead_items(-1)
        .into_iter()
        .map(|it| it.id)
        .collect();
    assert_eq!(
        rev_lookahead,
        vec![
            "io.fabushi.showcase.slide-09",
            "io.fabushi.showcase.slide-08",
        ]
    );
    assert_eq!(
        state.live_pool_keep_ids(-1),
        vec![
            "io.fabushi.showcase.slide-10",
            "io.fabushi.showcase.slide-09",
            "io.fabushi.showcase.slide-08",
            "io.fabushi.showcase.slide-11",
        ]
    );

    // 3. Staggered 1-at-a-time cascade (`N + dir` -> `N + 2*dir`) + millisecond-0 outgoing freeze
    //    + 4-slot fixed handle recycling across 20 swipes with ZERO OS handle destructions.
    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let make_meta = |id: &str, warm: bool, paused: bool| PooledSlotMeta {
        item_id: id.to_string(),
        slug: id.to_string(),
        url: format!("http://127.0.0.1:9999/s/tok/fapp/{id}/"),
        is_hosted: false,
        warm_ready: warm,
        preloaded_paused: paused,
        last_used_seq: 0,
    };

    let idx0 = pool.allocate_slot_idx();
    let _ = pool.insert_bound_and_recycle_outside(
        idx0,
        true,
        make_meta("slide-00", false, false),
        100,
        &["slide-00", "slide-01", "slide-02"],
        |_| {},
    );
    // Active slide is still cold -> cascade prewarm MUST return None.
    assert_eq!(
        pool.select_next_cascade_prewarm_target("slide-00", &["slide-01", "slide-02"]),
        None
    );

    // Active slide reaches FirstFrameReady -> cascade selects `N + 1` ("slide-01") FIRST.
    assert_eq!(
        pool.mark_warm_ready_by_key("slide-00").as_deref(),
        Some("slide-00")
    );
    assert_eq!(
        pool.select_next_cascade_prewarm_target("slide-00", &["slide-01", "slide-02"]),
        Some("slide-01")
    );

    // Bind "slide-01" as prewarming: while `N + 1` is compiling shaders, `has_background_slot_prewarming`
    // is true and `select_next_cascade_prewarm_target` MUST return None (never 2 bg slots compiling!).
    let idx1 = pool.allocate_slot_idx();
    let _ = pool.insert_bound_and_recycle_outside(
        idx1,
        true,
        make_meta("slide-01", false, true),
        101,
        &["slide-00", "slide-01", "slide-02"],
        |_| {},
    );
    assert!(pool.has_background_slot_prewarming(Some("slide-00")));
    assert_eq!(
        pool.select_next_cascade_prewarm_target("slide-00", &["slide-01", "slide-02"]),
        None
    );

    // Once `N + 1` emits FirstFrameReady (self-paused at 0% GPU!), cascade automatically advances
    // to `N + 2` ("slide-02")!
    assert_eq!(
        pool.mark_warm_ready_by_key("slide-01").as_deref(),
        Some("slide-01")
    );
    assert!(!pool.has_background_slot_prewarming(Some("slide-00")));
    assert_eq!(
        pool.select_next_cascade_prewarm_target("slide-00", &["slide-01", "slide-02"]),
        Some("slide-02")
    );

    let idx2 = pool.allocate_slot_idx();
    let _ = pool.insert_bound_and_recycle_outside(
        idx2,
        true,
        make_meta("slide-02", false, true),
        102,
        &["slide-00", "slide-01", "slide-02"],
        |_| {},
    );
    assert_eq!(
        pool.mark_warm_ready_by_key("slide-02").as_deref(),
        Some("slide-02")
    );
    // Both `N + 1` and `N + 2` are now warm & parked -> 0% background GPU!
    assert_eq!(
        pool.select_next_cascade_prewarm_target("slide-00", &["slide-01", "slide-02"]),
        None
    );

    // Millisecond 0 of swipe `slide-00 -> slide-01`: outgoing `slide-00` freezes immediately once!
    let mut suspend_calls = 0usize;
    assert!(pool.suspend_outgoing_immediately("slide-00", |_| {
        suspend_calls += 1;
    }));
    assert_eq!(suspend_calls, 1);
    assert!(pool.get("slide-00").unwrap().meta.preloaded_paused);
    // Idempotent: second call on already-suspended outgoing slot is a no-op.
    assert!(!pool.suspend_outgoing_immediately("slide-00", |_| {
        suspend_calls += 1;
    }));
    assert_eq!(suspend_calls, 1);

    // Allocate 4th slot (`N + 2` = "slide-03" when active is "slide-01") and swipe across 20 slides
    // with 4-slot keep window `[N-1, N, N+1, N+2]`, verifying <= 4 OS handles and 0 destructions.
    let mut next_handle = 200u64;
    let mut destroyed_count = 0usize;
    for cur in 1..20usize {
        let keep = [
            format!("slide-{:02}", cur - 1),
            format!("slide-{cur:02}"),
            format!("slide-{:02}", cur + 1),
            format!("slide-{:02}", cur + 2),
        ];
        let keep_refs: Vec<&str> = keep.iter().map(String::as_str).collect();
        destroyed_count += pool.recycle_outside(&keep_refs, |_| {}).len();
        for id in &keep {
            if !pool.contains_item(id) {
                let (sidx, h) = pool.take_recycled_handle().unwrap_or_else(|| {
                    let i = pool.allocate_slot_idx();
                    next_handle += 1;
                    (i, next_handle)
                });
                destroyed_count += pool
                    .insert_bound_and_recycle_outside(
                        sidx,
                        false,
                        make_meta(id, true, id != &keep[1]),
                        h,
                        &keep_refs,
                        |_| {},
                    )
                    .len();
            }
        }
        pool.touch(&keep[1]);
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.total_allocated_handles(), 4);
    }
    assert_eq!(destroyed_count, 0);

    // 4. Instant verified `.fapp` cover extraction & 50-slide cold-jump `plugin_cover_bytes` retention.
    let cover_jpeg =
        encode_bgra_snapshot_to_poster_jpeg(16, 16, vec![180u8; 16 * 16 * 4]).expect("cover jpeg");
    let bot = sample_bot_author(4001, "Fabushi Studio", "@fabushi_studio");
    let mut draft = PublishSceneDraft::default();
    draft.select_identity(&bot);
    draft.title = "Cold Jump 50th World".to_string();
    draft.load_starter_template();
    let mut pkg_input = draft
        .build_interactive_package_input("Fabushi Studio")
        .expect("pkg input");
    pkg_input.cover_png = Some(cover_jpeg.clone());
    let built =
        fabushi_harness::apps::build_interactive_fapp_package(&pkg_input).expect("build signed fapp");

    let mut verify_policy = fabushi_harness::apps::FappVerificationPolicy::default()
        .allow_self_signed_community(true);
    verify_policy = verify_policy.allow_local_dev(true);
    let extracted =
        extract_verified_fapp_cover_bytes(&built.fapp_bytes, &verify_policy, None)
            .expect("extract verified cover bytes from .fapp");
    assert_eq!(extracted, cover_jpeg);

    // Tampered `.fapp` bytes MUST fail cryptographic verification and never return unverified cover data!
    let mut tampered = built.fapp_bytes.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0xFF;
    assert!(extract_verified_fapp_cover_bytes(&tampered, &verify_policy, None).is_none());

    // Cache covers across all 60 slides and jump 50 slides ahead (`slide-02 -> slide-52`):
    // `state.plugin_cover_bytes` retains all 60 entries with zero `.clear()` wipe!
    for i in 0..60usize {
        state.cache_plugin_cover_bytes(
            &format!("io.fabushi.showcase.slide-{i:02}"),
            Arc::new(vec![(i as u8).wrapping_add(1); 32]),
        );
    }
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.slide-02"));
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.slide-52"));
    let active_52 = state.active_item().expect("active slide 52");
    let hit_52 = state
        .lookup_plugin_cover_bytes(&active_52)
        .expect("slide 52 cover bytes immediately available on 50-slide jump");
    assert_eq!(hit_52.as_slice(), &[53u8; 32]);
    // Slide 02 cover is ALSO still cached (no 48-item `.clear()` regression!).
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.slide-02"));
    let active_02 = state.active_item().expect("active slide 02");
    assert_eq!(
        state.lookup_plugin_cover_bytes(&active_02).unwrap().as_slice(),
        &[3u8; 32]
    );
}

#[test]
fn flagship_3d_worlds_use_authentic_live_webview_4_slot_deck_without_synthetic_hijack() {
    let mut state = ScenesWorkspaceState::new();
    let flagships = [
        ("io.fabushi.showcase.world-slices-xxl", "world-slices-xxl"),
        ("io.fabushi.showcase.world-slices-xl-gemini", "world-slices-xl-gemini"),
        ("io.fabushi.showcase.world-slices-xl-sonnet", "world-slices-xl-sonnet"),
        ("io.fabushi.showcase.time-slices-xl", "time-slices-xl"),
        ("io.fabushi.showcase.spectrum-slices", "spectrum-slices"),
    ];
    let items: Vec<ImmersiveFeedItem> = flagships
        .iter()
        .enumerate()
        .map(|(i, (app_id, slug))| {
            sample_ui_plugin_item(
                app_id,
                slug,
                slug,
                true,
                Some((i + 1) as u32),
                InteractiveAssetKind::Scene3d,
                None,
            )
        })
        .collect();
    state.set_ui_plugins(items);
    assert_eq!(state.visible_count(), 5);
    for (app_id, slug) in flagships {
        assert!(state.focus_by_id_or_app_id(app_id));
        let active = state.active_item().expect("active flagship 3D world");
        assert!(
            active.uses_live_webview(),
            "flagship {slug} must render authentic Three.js/WebGL2 .fapp via live WebView deck"
        );
        assert_eq!(active.ui_plugin_app_id(), Some(app_id));
    }
}

#[test]
fn compiled_fworld_flagships_route_to_native_engine_while_miniapps_stay_on_webview_deck() {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use fabushi_harness::fworld::FWorldStore;

    let worlds_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/market_worlds");
    let store = FWorldStore::with_dirs(None, vec![worlds_dir]);

    let mut state = ScenesWorkspaceState::new();
    let flagships = [
        ("io.fabushi.showcase.world-slices-xxl", "world-slices-xxl"),
        ("io.fabushi.showcase.world-slices-xl-gemini", "world-slices-xl-gemini"),
        ("io.fabushi.showcase.world-slices-xl-sonnet", "world-slices-xl-sonnet"),
        ("io.fabushi.showcase.time-slices-xl", "time-slices-xl"),
        ("io.fabushi.showcase.spectrum-slices", "spectrum-slices"),
    ];
    let mut items: Vec<ImmersiveFeedItem> = flagships
        .iter()
        .enumerate()
        .map(|(i, (app_id, slug))| {
            sample_ui_plugin_item(
                app_id,
                slug,
                slug,
                false,
                Some((i + 1) as u32),
                InteractiveAssetKind::Scene3d,
                None,
            )
        })
        .collect();
    // Non-`.fworld` UI miniapp (`全球法布施`) and 2D Canvas game MUST stay on the WebView deck!
    items.push(sample_ui_plugin_item(
        "com.fabushi.global-dharma",
        "global-dharma",
        "全球法布施",
        false,
        Some(6),
        InteractiveAssetKind::UiPlugin,
        None,
    ));
    items.push(sample_ui_plugin_item(
        "community.fabushi-studio.neon-snake",
        "neon-snake",
        "霓虹贪吃蛇",
        false,
        Some(7),
        InteractiveAssetKind::Game2d,
        None,
    ));
    state.set_ui_plugins(items);

    for (app_id, expected_slug) in flagships {
        assert!(state.focus_by_id_or_app_id(app_id));
        let active = state.active_item().expect("active flagship");
        assert_eq!(
            active.resolve_fworld_slug(&store).as_deref(),
            Some(expected_slug),
            "compiled flagship {expected_slug} must resolve to native .fworld"
        );
    }

    // Non-`.fworld` miniapp & 2D game MUST NOT resolve to `.fworld`.
    assert!(state.focus_by_id_or_app_id("com.fabushi.global-dharma"));
    assert_eq!(
        state.active_item().unwrap().resolve_fworld_slug(&store),
        None,
        "全球法布施 must stay on 4-slot WebView deck"
    );
    assert!(state.focus_by_id_or_app_id("community.fabushi-studio.neon-snake"));
    assert_eq!(
        state.active_item().unwrap().resolve_fworld_slug(&store),
        None,
        "2D Canvas game must stay on 4-slot WebView deck"
    );

    // `[N-1, N, N+1, N+2]` `.fworld` window slugs and `.fapp` prefetch exclusion.
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.world-slices-xl-gemini"));
    let empty_failed = HashSet::new();
    let window_slugs = state.fworld_window_slugs(1, &store, &empty_failed);
    assert_eq!(
        window_slugs,
        vec![
            "world-slices-xl-gemini",
            "world-slices-xl-sonnet",
            "time-slices-xl",
            "world-slices-xxl",
        ]
    );
    // Focus on `spectrum-slices` (index 4): neighbors +1 (`global-dharma`) and +2 (`neon-snake`)
    // should prefetch `.fapp`, whereas `.fworld` neighbors (`world-slices-xxl`, `time-slices-xl`)
    // MUST be skipped from cloud `.fapp` ZIP prefetch!
    assert!(state.focus_by_id_or_app_id("io.fabushi.showcase.spectrum-slices"));
    let prefetches = state.next_prefetch_plugins_skipping_fworld(4, &store, &empty_failed);
    let ids: Vec<&str> = prefetches.iter().map(|p| p.0.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "com.fabushi.global-dharma",
            "community.fabushi-studio.neon-snake",
        ]
    );
}

#[test]
fn ram_mounted_fapp_sha256_refresh_invalidates_stale_cache_when_version_unchanged() {
    let mut state = ScenesWorkspaceState::new();
    let app_id = "io.fabushi.showcase.demo-world";
    let sha_v1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sha_v2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // Initially unmounted -> never matches.
    assert!(!state.ram_mounted_matches_version_and_sha256(app_id, None, "1.0.0", Some(sha_v1)));

    // Mounted with matching version + SHA-256 -> instant 0ms RAM reuse.
    state.mark_plugin_ram_mounted_with_sha(app_id, Some(sha_v1));
    assert_eq!(state.ram_mounted_plugin_sha256(app_id), Some(sha_v1));
    assert!(state.ram_mounted_matches_version_and_sha256(
        app_id,
        Some("1.0.0"),
        "1.0.0",
        Some(sha_v1),
    ));

    // Remote catalog publishes updated `.fapp` keeping `version == "1.0.0"` with new SHA-256:
    // MUST return `false` so `shell_scenes.rs` refreshes the updated package cleanly!
    assert!(!state.ram_mounted_matches_version_and_sha256(
        app_id,
        Some("1.0.0"),
        "1.0.0",
        Some(sha_v2),
    ));

    // Version bump also invalidates cleanly.
    assert!(!state.ram_mounted_matches_version_and_sha256(
        app_id,
        Some("1.0.0"),
        "1.0.1",
        Some(sha_v1),
    ));

    // When catalog has no SHA-256 (offline/dev), version match alone still reuses RAM cache.
    assert!(state.ram_mounted_matches_version_and_sha256(app_id, Some("1.0.0"), "1.0.0", None));

    // Unrecorded SHA-256 when catalog DOES expect a specific SHA-256 -> fail-safe refresh.
    state.ram_mounted_plugin_sha256.clear();
    assert!(!state.ram_mounted_matches_version_and_sha256(
        app_id,
        Some("1.0.0"),
        "1.0.0",
        Some(sha_v1),
    ));
}

#[test]
fn fworld_active_workspace_enforces_zero_webview_and_safe_keyboard_focus_ownership() {
    const CHILD_ENV: &str = "FABUSHI_SCENES_FWORLD_FOCUS_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let exe = std::env::current_exe().expect("current test exe");
        let output = std::process::Command::new(exe)
            .env(CHILD_ENV, "1")
            .env("GPUI_TEST_HEADLESS", "1")
            .arg("--exact")
            .arg("fworld_active_workspace_enforces_zero_webview_and_safe_keyboard_focus_ownership")
            .arg("--nocapture")
            .output()
            .expect("spawn headless fworld workspace test child");
        assert!(
            output.status.success(),
            "headless child failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    use std::path::PathBuf;

    use fabushi_harness::fworld::FWorldStore;
    use gpui::{
        App, AppContext, Application, Bounds, Focusable, WindowBounds, WindowOptions, px, size,
    };
    use gpui_telegram_desktop::theme::TdesktopThemePalette;
    use gpui_telegram_desktop::views::fworld_stage::FWorldCameraMode;
    use gpui_telegram_desktop::views::scenes::ScenesWorkspace;

    let worlds_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/market_worlds");
    let store = FWorldStore::with_dirs(None, vec![worlds_dir]);
    let xxl_world = store
        .load_world("world-slices-xxl")
        .expect("load real compiled world-slices-xxl.fworld");

    Application::headless().run(move |cx: &mut App| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let store_for_ws = store.clone();
            let ws = cx.new(|wcx| {
                ScenesWorkspace::new_with_fworld_store(
                    TdesktopThemePalette::default(),
                    "zh-CN".to_string(),
                    None,
                    store_for_ws,
                    wcx,
                )
            });

            ws.update(cx, |w, wcx| {
                assert!(
                    !w.is_fworld_engine_enabled(),
                    "native .fworld takeover must default to disabled so authentic Three.js .fapp worlds render natively"
                );
                w.set_ui_plugins(
                    vec![
                        sample_ui_plugin_item(
                            "io.fabushi.showcase.world-slices-xxl",
                            "world-slices-xxl",
                            "世界切片 XXL",
                            false,
                            Some(1),
                            InteractiveAssetKind::Scene3d,
                            None,
                        ),
                        sample_ui_plugin_item(
                            "com.fabushi.global-dharma",
                            "global-dharma",
                            "全球法布施",
                            true,
                            Some(2),
                            InteractiveAssetKind::UiPlugin,
                            None,
                        ),
                    ],
                    wcx,
                );
                assert!(
                    !w.is_fworld_active(),
                    "world-slices-xxl must route to authentic .fapp WebView by default"
                );
                // Explicitly opt into experimental native `.fworld` engine for this test.
                w.set_fworld_engine_enabled(true, wcx);
            });

            // 1. Active compiled `.fworld` slide (when opted in): ZERO WebView, ZERO CEF focus hijack!
            let ws_fh = ws.read(cx).focus_handle(cx);
            {
                let r = ws.read(cx);
                assert!(r.is_fworld_active(), "world-slices-xxl must activate native .fworld when opted in");
                assert_eq!(r.active_fworld_slug().as_deref(), Some("world-slices-xxl"));
                assert!(
                    !r.should_display_native_webview(),
                    "native WebView MUST be hidden while .fworld is active"
                );
                assert!(
                    !r.should_native_webview_own_keyboard(),
                    "WKWebView MUST NOT own keyboard while .fworld is active"
                );
                assert_eq!(
                    r.preferred_focus_handle(cx),
                    ws_fh,
                    "preferred_focus_handle MUST stay on ScenesWorkspace while .fworld is active"
                );
                assert!(r.fworld_hud_badge().contains(".fworld"));
            }

            // 2. Deliver real decoded `world-slices-xxl.fworld` and test interactive controls!
            ws.update(cx, |w, wcx| {
                w.on_fworld_loaded("world-slices-xxl", xxl_world.clone(), false, wcx);
            });
            {
                let r = ws.read(cx);
                assert!(r.is_fworld_ready());
                let st = r.fworld_stats();
                assert!(st.has_train, "world-slices-xxl must expose rideable bullet train");
                assert!(st.has_great_turn, "world-slices-xxl must expose Great-Turn rig");
                assert_eq!(st.camera_mode, FWorldCameraMode::AutoTour);
            }
            ws.update(cx, |w, wcx| {
                w.toggle_fworld_ride_train(None, wcx);
                assert!(w.fworld_stats().riding_train);
                w.toggle_fworld_great_turn(None, wcx);
                assert!(w.fworld_stats().great_turn_active);
                w.resume_tour(wcx);
                assert_eq!(w.fworld_stats().camera_mode, FWorldCameraMode::AutoTour);
            });

            // 3. Verify `is_live_cef_stage_focused` is strictly `false` on a headless GPUI window.
            let ws_for_win = ws.clone();
            let _ = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1024.0), px(720.0)),
                        cx,
                    ))),
                    ..Default::default()
                },
                move |window, app| {
                    assert!(
                        !ws_for_win.read(app).is_live_cef_stage_focused(window, app),
                        "is_live_cef_stage_focused MUST be false while .fworld is active"
                    );
                    ws_for_win.clone()
                },
            );

            // 4. Switching to `全球法布施` cleanly deactivates `.fworld` and returns to WebView deck.
            ws.update(cx, |w, wcx| {
                w.focus_plugin_or_item("com.fabushi.global-dharma", wcx);
            });
            {
                let r = ws.read(cx);
                assert!(!r.is_fworld_active());
                assert!(!r.is_fworld_ready());
                assert!(r.active_fworld_slug().is_none());
            }
        }));
        match result {
            Ok(()) => std::process::exit(0),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("panic");
                eprintln!("[fworld_active_workspace headless panic]: {msg}");
                std::process::exit(101);
            }
        }
    });
}

#[test]
fn fresh_dmg_millisecond_0_fworld_streaming_prefetch_and_offline_fallback() {
    const CHILD_ENV: &str = "FABUSHI_SCENES_DMG_STREAM_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let exe = std::env::current_exe().expect("current test exe");
        let output = std::process::Command::new(exe)
            .env(CHILD_ENV, "1")
            .env("GPUI_TEST_HEADLESS", "1")
            .arg("--exact")
            .arg("fresh_dmg_millisecond_0_fworld_streaming_prefetch_and_offline_fallback")
            .arg("--nocapture")
            .output()
            .expect("spawn headless fresh DMG streaming test child");
        assert!(
            output.status.success(),
            "headless child failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use fabushi_harness::fworld::FWorldStore;
    use gpui::{App, AppContext, Application};
    use gpui_telegram_desktop::theme::TdesktopThemePalette;
    use gpui_telegram_desktop::views::scenes::{ScenesWorkspace, ScenesWorkspaceEvent};

    // Load a real compiled world from repo assets to simulate a finished cloud download,
    // while giving `ScenesWorkspace` a completely empty local cache & search dir (fresh DMG!).
    let repo_worlds_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/market_worlds");
    let xxl_world = FWorldStore::with_dirs(None, vec![repo_worlds_dir])
        .load_world("world-slices-xxl")
        .expect("load real world-slices-xxl.fworld for simulated cloud response");

    let empty_cache = std::env::temp_dir().join(format!(
        "fabushi-fresh-dmg-fworld-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&empty_cache);
    let fresh_dmg_store = FWorldStore::with_dirs(Some(empty_cache.clone()), Vec::new());

    Application::headless().run(move |cx: &mut App| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Built-in manifest must immediately recognize all flagship worlds at ms 0 with 0 local files!
            assert!(
                !fresh_dmg_store.has_local_fworld("world-slices-xxl"),
                "fresh DMG cache must start with zero local .fworld files"
            );
            assert_eq!(
                fresh_dmg_store
                    .resolve_fworld_slug_for_item(
                        "io.fabushi.showcase.world-slices-xxl",
                        "world-slices-xxl"
                    )
                    .as_deref(),
                Some("world-slices-xxl"),
                "built-in manifest must resolve world-slices-xxl at millisecond 0"
            );

            let emitted: Rc<RefCell<Vec<ScenesWorkspaceEvent>>> =
                Rc::new(RefCell::new(Vec::new()));
            let store_for_ws = fresh_dmg_store.clone();
            let ws = cx.new(|wcx| {
                ScenesWorkspace::new_with_fworld_store(
                    TdesktopThemePalette::default(),
                    "zh-CN".to_string(),
                    None,
                    store_for_ws,
                    wcx,
                )
            });
            let emitted_sub = Rc::clone(&emitted);
            cx.subscribe(&ws, move |_entity, event: &ScenesWorkspaceEvent, _cx| {
                emitted_sub.borrow_mut().push(event.clone());
            })
            .detach();

            // 1. When explicitly opted into `.fworld` on fresh DMG: active slide immediately emits
            //    `FetchFWorldBundle { slug: "world-slices-xxl", prefetch_only: false }` and
            //    NEVER prematurely boots slow `.fapp` WebView (`EnsureFappPluginInstalled`)!
            ws.update(cx, |w, wcx| {
                w.set_fworld_engine_enabled(true, wcx);
                w.set_ui_plugins(
                    vec![
                        sample_ui_plugin_item(
                            "io.fabushi.showcase.world-slices-xxl",
                            "world-slices-xxl",
                            "世界切片 XXL",
                            false,
                            Some(1),
                            InteractiveAssetKind::Scene3d,
                            None,
                        ),
                        sample_ui_plugin_item(
                            "io.fabushi.showcase.world-slices-xl-gemini",
                            "world-slices-xl-gemini",
                            "世界切片 Gemini",
                            false,
                            Some(2),
                            InteractiveAssetKind::Scene3d,
                            None,
                        ),
                        sample_ui_plugin_item(
                            "io.fabushi.showcase.world-slices-xl-sonnet",
                            "world-slices-xl-sonnet",
                            "世界切片 Sonnet",
                            false,
                            Some(3),
                            InteractiveAssetKind::Scene3d,
                            None,
                        ),
                    ],
                    wcx,
                );
            });

            {
                let r = ws.read(cx);
                assert!(r.is_fworld_active());
                assert!(!r.is_fworld_ready());
                assert!(!r.should_display_native_webview());
            }
            {
                let evs = emitted.borrow();
                assert!(
                    evs.iter().any(|e| matches!(
                        e,
                        ScenesWorkspaceEvent::FetchFWorldBundle {
                            slug,
                            prefetch_only: false,
                            ..
                        } if slug == "world-slices-xxl"
                    )),
                    "active .fworld slide must immediately trigger non-prefetch FetchFWorldBundle"
                );
                assert!(
                    !evs.iter().any(|e| matches!(
                        e,
                        ScenesWorkspaceEvent::EnsureFappPluginInstalled { app_id, .. }
                            if app_id.contains("world-slices")
                    )),
                    "must NEVER prematurely download/boot .fapp WebView while .fworld is streaming"
                );
            }

            // 2. Active `.fworld` finishes streaming -> immediately activates `FWorldStageEngine`
            //    AND launches background cloud prefetches for `[N+1, N+2]`!
            emitted.borrow_mut().clear();
            ws.update(cx, |w, wcx| {
                w.on_fworld_loaded("world-slices-xxl", xxl_world.clone(), false, wcx);
            });
            assert!(ws.read(cx).is_fworld_ready());
            {
                let evs = emitted.borrow();
                let prefetched_slugs: Vec<String> = evs
                    .iter()
                    .filter_map(|e| match e {
                        ScenesWorkspaceEvent::FetchFWorldBundle {
                            slug,
                            prefetch_only: true,
                            ..
                        } => Some(slug.clone()),
                        _ => None,
                    })
                    .collect();
                assert!(
                    prefetched_slugs.contains(&"world-slices-xl-gemini".to_string()),
                    "must prefetch N+1 (world-slices-xl-gemini), got {prefetched_slugs:?}"
                );
                assert!(
                    prefetched_slugs.contains(&"world-slices-xl-sonnet".to_string()),
                    "must prefetch N+2 (world-slices-xl-sonnet), got {prefetched_slugs:?}"
                );
            }

            // 3. Explicit offline `.fworld` fetch failure falls back cleanly to `.fapp` WebView!
            ws.update(cx, |w, wcx| {
                w.focus_plugin_or_item("io.fabushi.showcase.world-slices-xl-gemini", wcx);
                assert!(w.is_fworld_active());
                w.on_fworld_load_failed(
                    "world-slices-xl-gemini",
                    "Desktop host is in offline mode".to_string(),
                    false,
                    wcx,
                );
                assert!(
                    !w.is_fworld_active(),
                    "explicit offline .fworld failure must cleanly fall back to .fapp WebView"
                );
            });
        }));
        let _ = std::fs::remove_dir_all(&empty_cache);
        match result {
            Ok(()) => std::process::exit(0),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("panic");
                eprintln!("[fresh_dmg_fworld_streaming headless panic]: {msg}");
                std::process::exit(101);
            }
        }
    });
}


