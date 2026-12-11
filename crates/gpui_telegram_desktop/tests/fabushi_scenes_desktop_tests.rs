//! Desktop integration tests for the Unified Douyin-style Immersive Browse Stage & Code Scenes.
//!
//! Verifies:
//! 1. Fresh `ScenesWorkspaceState::new()` contains ZERO fake/builtin seed scenes, and
//!    `merge_server_scenes(vec![])` keeps 0 scenes without re-injecting fake data.
//! 2. Polymorphic `ImmersiveFeedItem` filtering (`All`, `CodeScenes`, `Games`, `Books`, `Moments`),
//!    vertical up/down & debounced wheel navigation, focus-by-id, and caption expand/collapse reset.
//! 3. Bot author binding & canonical avatar enrichment on Code Scenes and `PublishSceneDraft`.
//! 4. Pending dynamic bundle buffering when `LocalSceneRuntimeServer` is not yet ready.

use fabushi_harness::scenes::DynamicSceneRegistration;
use gpui_telegram_desktop::views::scenes::{
    ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload,
    PublishSceneDraft, ScenesWorkspaceState,
};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneDto, CodeSceneRuntimeKind, DEFAULT_SCENE_ASPECT_RATIO,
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
fn polymorphic_feed_filtering_navigation_caption_toggle_and_bot_binding() {
    let mut state = ScenesWorkspaceState::new();
    let shader_bot = sample_bot_author(4001, "Shader Studio Bot", "@shader_bot");
    let writer_bot = sample_bot_author(4002, "Novel Bot", "@novel_bot");
    state.set_bot_avatar_entries(vec![shader_bot.clone(), writer_bot.clone()]);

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

    assert_eq!(state.visible_count(), 4);
    let first = state.active_item().expect("first item");
    assert_eq!(first.id, "scene_wave");
    assert!(first.author.is_bot);
    assert_eq!(first.author.bot_id, Some(4001));
    assert_eq!(first.author.display_name, "Shader Studio Bot");

    // Expand caption, then wheel-step down -> moves to game_orbit and auto-collapses caption.
    state.caption_expanded = true;
    assert!(state.handle_wheel_step(48.0));
    assert_eq!(state.active_index, 1);
    assert!(!state.caption_expanded);
    assert_eq!(state.active_item().unwrap().id, "game_orbit");
    // Debounce suppresses immediate duplicate wheel event.
    assert!(!state.handle_wheel_step(48.0));
    assert_eq!(state.active_index, 1);

    // Filter to Books & focus specific creation.
    state.set_filter(ImmersiveFeedFilter::Books, Some("book_nebula"));
    assert_eq!(state.visible_count(), 1);
    let book = state.active_item().unwrap();
    assert_eq!(book.id, "book_nebula");
    assert_eq!(book.author.bot_id, Some(4002));

    // Filter to Moments.
    state.set_filter(ImmersiveFeedFilter::Moments, None);
    assert_eq!(state.visible_count(), 1);
    assert_eq!(state.active_item().unwrap().id, "post_1");

    // Optimistic like & bookmark toggle works on Moments items too.
    state.toggle_active_like_local();
    assert!(state.active_item().unwrap().is_liked);
    assert_eq!(state.active_item().unwrap().likes_count, 4);
    state.toggle_active_bookmark_local();
    assert!(state.active_item().unwrap().is_bookmarked);
    assert_eq!(state.active_item().unwrap().bookmarks_count, 2);

    // Back to All + step_prev wraps cleanly.
    state.set_filter(ImmersiveFeedFilter::All, Some("scene_wave"));
    assert_eq!(state.active_index, 0);
    assert!(state.step_prev());
    assert_eq!(state.active_index, 3);
}

#[test]
fn publish_draft_binds_bot_identity_and_buffers_pending_bundles() {
    let bot = sample_bot_author(4001, "Shader Studio Bot", "@shader_bot");
    let mut draft = PublishSceneDraft::default();
    draft.select_identity(&bot);
    draft.load_starter_template();
    let req = draft.build_request().expect("valid starter publish request");
    assert_eq!(req.author_kind.as_deref(), Some("bot"));
    assert_eq!(req.author_bot_id, Some(4001));
    assert_eq!(req.author_avatar_shape.as_deref(), Some("star"));
    assert!(req.html_bundle.contains("/vendor/three@0.180.0/three.module.js"));
    assert!(!req.html_bundle.contains("The Pilot"));

    // Pending dynamic bundle buffering prevents 404 drops while runtime server is starting.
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
    assert_eq!(drained[0].0, "scene_wave");
    assert_eq!(drained[0].1.slug, "wave-garden");
    assert!(state.drain_pending_dynamic_bundles().is_empty());
}
