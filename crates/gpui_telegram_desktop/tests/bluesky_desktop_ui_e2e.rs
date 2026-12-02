//! Bluesky Desktop UI Contract & Probe E2E Suite (`bluesky-desktop-ui-v1`, `BSKY-F21`..`BSKY-F30`).
//!
//! ZERO `Application::headless().run(...)` calls — fast, deterministic, X11-free live state & layout execution.
//! Covers M5 Core (`bluesky_ui_probe::m5_core`) and M6 Secondary Screens (`bluesky_ui_probe::m6_screens`).

mod bluesky_ui_probe;

use std::collections::HashMap;
use std::path::PathBuf;

use atproto_core::lexicon::app_bsky::richtext::{ByteSlice, Facet, FacetFeature};
use atproto_core::syntax::Did;
use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
use gpui_telegram_desktop::views::app_shell::openbot_shell_layout::{
    compute_openbot_shell_frame_layout, OpenBotShellFrameInput,
};
use gpui_telegram_desktop::views::community::composer_modal::validate_composer_link_url;
use gpui_telegram_desktop::views::community::shared_widgets::compute_community_hub_layout;
use gpui_telegram_desktop::views::community::{
    alf_blues_legacy_audit, apply_bsky_mark_all_seen, bsky_can_toggle_adult_content,
    bsky_composer_can_act_as_bot, bsky_composer_can_add_image, bsky_composer_grapheme_count,
    bsky_composer_thread_numbering, bsky_composer_validate_publish, bsky_detect_first_link_url,
    bsky_image_grid_layout, bsky_interact_blocked_error, bsky_placeholder_label,
    bsky_post_exceeds_max_lines, bsky_post_menu_items, bsky_pwi_allows_embed_and_copy,
    bsky_repost_combined_count, bsky_resolve_quote_embed_safe, bsky_slice_richtext_segments,
    bsky_thread_can_non_author_reply, bsky_thread_nested_indent_px, bsky_thread_show_quotes_count,
    build_bot_studio_identity_summary, build_bsky_bookmark_views, build_chat_with_bot_action,
    compose_advanced_search_query, compute_bsky_profile_visibility, default_bsky_feeds_directory,
    default_bsky_starter_packs, evaluate_bsky_content_hider, feeds_directory_has_ai_bot_feeds,
    format_bsky_badge_count, format_bsky_handle_or_invalid_badge, format_exact_timestamp,
    group_bsky_notifications, has_post_only_search_filters, ozone_role_can_takedown,
    remove_bsky_not_found_bookmark, resolve_bsky_profile_kind, resolve_bsky_profile_tabs,
    resolve_bsky_search_tabs, trigger_bsky_notifications_refresh_pill, try_subscribe_bsky_labeler,
    validate_bsky_custom_feed_registration, validate_bsky_profile_edit_limits,
    validate_bsky_report_reason, validate_ozone_label_value, validate_ozone_mod_event_for_role,
    verify_cjk_ime_preedit_cleared_on_input_switch, verify_cmd_shift_c_toggle_contract,
    verify_community_shell_bridge_methods, verify_escape_cascade_order,
    verify_logout_workspace_teardown_contract, BlueskyBreakpoint, BlueskyFontScale,
    BlueskyLayoutSpec, BlueskyPalette, BlueskyThemeMode, BlueskyThemeVariant,
    BskyAdvancedSearchFilters, BskyAtprotoAccountState, BskyBookmarkEntryView,
    BskyCustomFeedRegistrationDraft, BskyEmbedView, BskyGroupedNotificationRow, BskyListPurpose,
    BskyNotificationGroupKind, BskyOzoneConsoleState, BskyPostLabel, BskyProfileHeaderGeometry,
    BskyProfileKind, BskyRecordPlaceholderKind, BskyRecordQuoteEmbed, BskyReportCategory,
    BskyRichTextSegmentKind, BskySavedFeedRow, BskySavedFeedsEditorState,
    BskyStarterPackWizardState, BskyStarterPackWizardStep, BskyThreadgateConfig,
    BskyThreadgateMode, BskyUserModerationPrefsState, CommunityWorkspaceAction,
    CommunityWorkspaceState, ComposerMediaDraft, OzoneModEventKind, OzoneQueueTab, OzoneTeamRole,
    BSKY_ANCHOR_FONT_PX, BSKY_BLOCKED_USER_TOAST, BSKY_BUTTERFLY_SIZE_PX,
    BSKY_COMPOSE_CTA_TEXT, BSKY_COMPOSE_MINIMAL_PX, BSKY_COMPOSE_PROMPT_AVI_PX,
    BSKY_COMPOSER_MAX_ALT_TEXT, BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES,
    BSKY_COMPOSER_MAX_GALLERY_IMAGES, BSKY_COMPOSER_MAX_GRAPHEMES, BSKY_COMPOSER_OVER_300_PIE_HEX,
    BSKY_CONTENT_FILTER_LABELS, BSKY_DELETED_ANCHOR_TOMBSTONE, BSKY_EXPLORE_SECTIONS,
    BSKY_INVALID_HANDLE_BADGE, BSKY_LABELER_SUB_CAP, BSKY_LEFT_NAV_ITEMS_COUNT,
    BSKY_LINEAR_AVI_PX, BSKY_LOAD_LATEST_BTN_PX, BSKY_MAX_BIO_G, BSKY_MAX_DISPLAY_NAME_G,
    BSKY_MAX_POST_LINES, BSKY_MAX_PRONOUNS_G, BSKY_MODERATION_LABELER_CAP, BSKY_NOTIF_TABS,
    BSKY_POST_AVATAR_PX, BSKY_POST_MENU_ITEM_COUNT, BSKY_PROFILE_CARD_AVATAR_PX,
    BSKY_REPLY_DISABLED_OPACITY, BSKY_REPORT_CATEGORIES_COUNT, BSKY_REPORT_MAX_REASON_G,
    BSKY_RIGHT_NAV_TRENDING_MAX, BSKY_SAVED_FEEDS_ROW_HEIGHT_PX, BSKY_SEARCH_TABS,
    BSKY_SELF_LABEL_VALUES, BSKY_STARTER_PACK_DEFAULT_SIZE, BSKY_STARTER_PACK_MAX_SIZE,
    BSKY_TAB_ACTIVE_UNDERLINE_PX, BSKY_TAB_BAR_WIDTH_PX, BSKY_THREADGATE_RULE_NAMES,
    BSKY_THREAD_LINE_PX, BSKY_TREE_AVI_PX, BSKY_TREE_INDENT_PX,
};
use gpui_telegram_desktop::views::shell::ActiveWorkspacePanel;
use gpui_telegram_proto::community_contracts::{ActorKind, CommunityNotificationKind};
use serde_json::Value;

#[test]
fn emit_bluesky_ui_probe_json() {
    let single = bluesky_ui_probe::build_probe_single_pass();
    assert!(
        single.get("replay_deterministic").is_none(),
        "build_probe_single_pass must NOT hardcode replay_deterministic before live dual-pass replay"
    );

    let payload = bluesky_ui_probe::build_bluesky_ui_probe_json();
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["suite"], "bluesky-desktop-ui-v1");
    assert_eq!(payload["panics"], 0);
    assert_eq!(payload["replay_deterministic"], true);

    for section in [
        "theme_shell",
        "home_feeds",
        "post_card",
        "post_thread",
        "composer",
        "profile",
        "search_notifications",
        "feeds_lists_packs_bookmarks",
        "moderation_ozone",
        "settings_bot_studio_compat",
        "scenarios",
    ] {
        assert!(
            payload.get(section).is_some_and(Value::is_object),
            "missing required Bluesky probe section `{section}`"
        );
    }

    let scenarios = payload["scenarios"].as_object().expect("scenarios object");
    for sc in [
        "f21_narrow_640",
        "f21_dim_vs_dark",
        "f22_empty_saved_feeds",
        "f23_no_override_label",
        "f23_blocked_and_detached",
        "f24_threadgate_nobody",
        "f25_over_300_graphemes",
        "f25_non_owner_bot_403",
    ] {
        assert!(
            scenarios.get(sc).is_some_and(Value::is_object),
            "missing required Bluesky M5 scenario `{sc}`"
        );
    }

    if let Ok(out_path) = std::env::var("BLUESKY_UI_EMIT_PROBE_JSON") {
        let trimmed = out_path.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let serialized =
                serde_json::to_string_pretty(&payload).expect("serialize bluesky ui probe json");
            std::fs::write(&path, serialized).expect("write bluesky ui probe json");
        }
    }
}

#[test]
fn bsky_f21_alf_themes_breakpoints_and_inset_card_shell() {
    let light = BlueskyPalette::for_mode(BlueskyThemeMode::Light, BlueskyFontScale::Default);
    let dim = BlueskyPalette::for_mode(BlueskyThemeMode::Dim, BlueskyFontScale::Default);
    let dark = BlueskyPalette::for_mode(BlueskyThemeMode::Dark, BlueskyFontScale::Default);

    assert_eq!(BlueskyPalette::hex_string(light.bg), "#FFFFFF");
    assert_eq!(BlueskyPalette::hex_string(light.border_contrast_low), "#DCE2EA");
    assert_eq!(BlueskyPalette::hex_string(light.primary_500), "#006AFF");

    assert_eq!(BlueskyPalette::hex_string(dim.bg), "#151D28");
    assert_eq!(BlueskyPalette::hex_string(dim.border_contrast_low), "#2C3A4E");
    assert_eq!(BlueskyPalette::hex_string(dim.primary_500), "#0F73FF");
    assert_eq!(BlueskyPalette::hex_string(dim.text_link), "#4D97FF");

    assert_eq!(BlueskyPalette::hex_string(dark.bg), "#000000");
    assert_eq!(BlueskyPalette::hex_string(dark.border_contrast_low), "#232E3E");
    assert_eq!(BlueskyPalette::hex_string(dark.primary_500), "#006AFF");
    assert_eq!(BlueskyPalette::hex_string(dark.text_link), "#4291FF");

    assert_eq!(BlueskyPalette::hex_string(light.like_pink), "#EC4899");
    assert_eq!(BlueskyPalette::hex_string(light.positive_500), "#09B35E");
    assert_eq!(BlueskyPalette::hex_string(light.labeler_purple), "#6900FF");

    // Host dark defaults to Bluesky Dim (#151D28)
    let td_dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0x007CF7, 14, 18);
    let td_light = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Day, 0x007CF7, 14, 18);
    assert_eq!(
        BlueskyPalette::resolve(&td_dark, BlueskyThemeVariant::System, BlueskyFontScale::Default).mode,
        BlueskyThemeMode::Dim
    );
    assert_eq!(
        BlueskyPalette::resolve(&td_light, BlueskyThemeVariant::System, BlueskyFontScale::Default).mode,
        BlueskyThemeMode::Light
    );

    // Responsive 3/2/1 breakpoints & non-finite clamp
    let b1440 = BlueskyLayoutSpec::resolve(1440.0, 52.0);
    assert_eq!(b1440.breakpoint, BlueskyBreakpoint::FullThreeCol);
    assert_eq!((b1440.left_nav_width_px, b1440.center_width_px, b1440.right_nav_width_px), (240.0, 600.0, 300.0));

    let b1200 = BlueskyLayoutSpec::resolve(1200.0, 52.0);
    assert_eq!(b1200.breakpoint, BlueskyBreakpoint::CompactThreeColOffset);
    assert_eq!((b1200.left_nav_width_px, b1200.center_width_px, b1200.right_nav_width_px, b1200.center_offset_x_px), (80.0, 600.0, 250.0, -105.0));

    let b900 = BlueskyLayoutSpec::resolve(900.0, 52.0);
    assert_eq!(b900.breakpoint, BlueskyBreakpoint::TwoColMinimal);
    assert_eq!((b900.left_nav_width_px, b900.center_width_px, b900.right_nav_width_px), (80.0, 600.0, 0.0));

    let b640 = BlueskyLayoutSpec::resolve(640.0, 52.0);
    assert_eq!(b640.breakpoint, BlueskyBreakpoint::MobileOneCol);
    assert_eq!((b640.columns, b640.left_nav_width_px, b640.right_nav_width_px, b640.horizontal_overflow_px), (1, 0.0, 0.0, 0.0));

    let b_nan = BlueskyLayoutSpec::resolve(f32::NAN, f32::INFINITY);
    assert!(b_nan.center_width_px.is_finite() && b_nan.horizontal_overflow_px == 0.0);

    // LeftNav / RightNav / Badge cap / OpenBot 52px PageRail inset card & legacy blue audit
    assert_eq!(BSKY_PROFILE_CARD_AVATAR_PX, 48.0);
    assert_eq!(BSKY_LEFT_NAV_ITEMS_COUNT, 10);
    assert_eq!(BSKY_COMPOSE_CTA_TEXT, "New post");
    assert_eq!(BSKY_COMPOSE_MINIMAL_PX, 48.0);
    assert_eq!(BSKY_RIGHT_NAV_TRENDING_MAX, 5);
    assert_eq!(format_bsky_badge_count(100), "99+");
    assert_eq!(format_bsky_badge_count(42), "42");

    let mut frame_in = OpenBotShellFrameInput::desktop_default(1440.0, 900.0, td_dark);
    frame_in.active_panel = ActiveWorkspacePanel::Community;
    let frame = compute_openbot_shell_frame_layout(&frame_in);
    assert_eq!(frame.page_rail_width_px, 52.0);
    assert!(frame.content_hub_mounted_inside_inset_card);
    assert_eq!(frame.frame_bg_hex.to_ascii_uppercase(), "#0D0D0D");

    let hub = compute_community_hub_layout(&td_dark, 1440.0);
    assert_eq!(hub.legacy_blue_pill_count, 0);
    assert_eq!(alf_blues_legacy_audit(), (0, 4));
}

#[test]
fn bsky_f22_home_header_tabbar_load_latest_and_empty_recovery() {
    assert_eq!(BSKY_BUTTERFLY_SIZE_PX, 28.0);
    assert_eq!(BSKY_TAB_BAR_WIDTH_PX, 600.0);
    assert_eq!(BSKY_TAB_ACTIVE_UNDERLINE_PX, 3.0);
    assert_eq!(BSKY_LOAD_LATEST_BTN_PX, 42.0);

    let mut st = CommunityWorkspaceState::default();
    assert_eq!(st.default_bsky_tab_names(), vec!["Following", "Discover"]);

    // Firehose new posts + soft-reset
    st.bsky_has_new_posts = true;
    st.pending_ws_new_posts = 4;
    st.trigger_bsky_soft_reset();
    assert_eq!(st.bsky_soft_reset_count, 1);
    assert!(!st.bsky_has_new_posts);
    assert_eq!(st.pending_ws_new_posts, 0);

    // Cursor pagination advance
    st.advance_bsky_feed_cursor(Some("cursor_abc".to_string()));
    assert_eq!(st.bsky_pagination_cursor_seq, 1);
    assert_eq!(st.next_cursor.as_deref(), Some("cursor_abc"));

    // Empty saved feeds recovery (`NoSavedFeedsOfAnyType` -> restores Following + Discover)
    st.clear_saved_bsky_feeds();
    assert!(st.bsky_no_saved_feeds);
    assert!(st.bsky_pinned_feeds.is_empty());
    let restored = st.restore_recommended_bsky_feeds();
    assert_eq!(restored, vec!["Following", "Discover"]);
    assert!(!st.bsky_no_saved_feeds);
}

#[test]
fn bsky_f23_post_feed_item_10_embeds_shields_and_controls() {
    assert_eq!(BSKY_POST_AVATAR_PX, 42.0);
    assert_eq!(BSKY_THREAD_LINE_PX, 2.0);
    assert_eq!(BSKY_MAX_POST_LINES, 25);
    assert_eq!(BSKY_POST_MENU_ITEM_COUNT, 14);
    assert_eq!(BSKY_REPLY_DISABLED_OPACITY, 0.6);
    assert_eq!(BSKY_BLOCKED_USER_TOAST, "Cannot interact with a blocked user");
    assert_eq!(BskyEmbedView::ALL_SUPPORTED_NAMES.len(), 10);
    assert_eq!([1, 2, 3, 4].map(bsky_image_grid_layout), [1, 2, 3, 4]);
    assert_eq!(bsky_repost_combined_count(12, 8), 20);
    assert_eq!(bsky_interact_blocked_error(true), Some(BSKY_BLOCKED_USER_TOAST));
    assert_eq!(bsky_interact_blocked_error(false), None);

    // CJK + ZWJ Emoji UTF-8 byte-slice RichText facets + malformed mid-codepoint guard
    let text = bluesky_ui_probe::m5_core::UTF8_CJK_EMOJI_SAMPLE;
    let m0 = text.find("@alice.bsky.social").unwrap();
    let t0 = text.find("#rust").unwrap();
    let facets = vec![
        Facet {
            index: ByteSlice::new(m0, m0 + "@alice.bsky.social".len()),
            features: vec![FacetFeature::Mention {
                did: Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").unwrap(),
            }],
        },
        Facet {
            index: ByteSlice::new(t0, t0 + "#rust".len()),
            features: vec![FacetFeature::Tag {
                tag: "rust".to_string(),
            }],
        },
        Facet {
            index: ByteSlice::new(1, 2),
            features: vec![FacetFeature::Tag {
                tag: "mid_utf8".to_string(),
            }],
        },
    ];
    let segs = bsky_slice_richtext_segments(text, &facets);
    assert!(segs.iter().any(|s| s.text == "@alice.bsky.social" && matches!(s.kind, BskyRichTextSegmentKind::Mention { .. })));
    assert!(segs.iter().any(|s| s.text == "#rust" && matches!(s.kind, BskyRichTextSegmentKind::Hashtag { .. })));

    // ContentHider overridable vs noOverride
    let mut st = CommunityWorkspaceState::default();
    let warn = vec![BskyPostLabel {
        val: "sexual".to_string(),
        src_did: "did:plc:mod".to_string(),
        labeler_name: "Bluesky Mod".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    let prefs = HashMap::new();
    let d1 = evaluate_bsky_content_hider(&warn, &prefs, false).unwrap();
    assert!(d1.hidden && !d1.no_override);
    assert!(st.toggle_bsky_content_hider_reveal("post_w"));
    let d2 = evaluate_bsky_content_hider(&warn, &prefs, st.is_bsky_hider_revealed("post_w")).unwrap();
    assert!(!d2.hidden && d2.revealed);

    let no_ov = vec![BskyPostLabel {
        val: "!hide".to_string(),
        src_did: "did:plc:ozone".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: true,
        is_self_label: false,
    }];
    st.bsky_post_overlay_mut("post_noov").labels = no_ov.clone();
    assert!(!st.toggle_bsky_content_hider_reveal("post_noov"));
    let d_noov = evaluate_bsky_content_hider(&no_ov, &prefs, true).unwrap();
    assert!(d_noov.no_override && d_noov.hidden);

    // PWI !no-unauthenticated, 14-item PostMenu, placeholders, nested-quote block, 25-line collapse
    let pwi = vec![BskyPostLabel {
        val: "!no-unauthenticated".to_string(),
        src_did: "did:plc:a".to_string(),
        labeler_name: "author".to_string(),
        no_override: false,
        is_self_label: true,
    }];
    assert!(!bsky_pwi_allows_embed_and_copy(&pwi, false));
    assert!(bsky_pwi_allows_embed_and_copy(&pwi, true));
    assert_eq!(bsky_post_menu_items(true, true, true, false).len(), 14);
    assert_eq!(bsky_placeholder_label(BskyRecordPlaceholderKind::NotFound), "Deleted");
    assert_eq!(bsky_placeholder_label(BskyRecordPlaceholderKind::Blocked), "Blocked");
    assert_eq!(bsky_placeholder_label(BskyRecordPlaceholderKind::DetachedSelf), "Removed by you");
    assert_eq!(bsky_placeholder_label(BskyRecordPlaceholderKind::DetachedAuthor), "Removed by author");

    let q = BskyEmbedView::Record(BskyRecordQuoteEmbed {
        uri: "at://did:plc:a/app.bsky.feed.post/1".to_string(),
        cid: "cid1".to_string(),
        author_handle: "a.bsky.social".to_string(),
        author_display_name: "A".to_string(),
        author_did: "did:plc:a".to_string(),
        author_is_bot: false,
        text: "q".to_string(),
        created_at_ms: 1_733_000_000_000,
        has_nested_quote: true,
    });
    assert!(bsky_resolve_quote_embed_safe(&q, 0, false));
    assert!(!bsky_resolve_quote_embed_safe(&q, 1, false));
    let lines_26 = (0..26).map(|i| format!("L{i}")).collect::<Vec<_>>().join("\n");
    assert!(bsky_post_exceeds_max_lines(&lines_26));
}

#[test]
fn bsky_f24_post_thread_ancestors_anchor_gates_and_tree() {
    assert_eq!(BSKY_LINEAR_AVI_PX, 42.0);
    assert_eq!(BSKY_TREE_INDENT_PX, 16.0);
    assert_eq!(BSKY_TREE_AVI_PX, 24.0);
    assert_eq!(BSKY_ANCHOR_FONT_PX, 16.9);
    assert_eq!(BSKY_COMPOSE_PROMPT_AVI_PX, 24.0);
    assert_eq!(BSKY_DELETED_ANCHOR_TOMBSTONE, "Post has been deleted");
    assert_eq!(bsky_thread_nested_indent_px(1), 16.0);
    assert_eq!(bsky_thread_nested_indent_px(12), 96.0);
    assert!(!bsky_thread_show_quotes_count(true));
    assert!(bsky_thread_show_quotes_count(false));
    assert!(!format_exact_timestamp(1_733_000_000_000, "en").is_empty());

    let gate_nobody = BskyThreadgateConfig {
        mode: BskyThreadgateMode::Nobody,
        hidden_replies: Vec::new(),
        reply_disabled_for_viewer: false,
    };
    assert!(!bsky_thread_can_non_author_reply(&gate_nobody, false));
    assert!(bsky_thread_can_non_author_reply(&gate_nobody, true));
}

#[test]
fn bsky_f25_composer_graphemes_facets_gates_and_bot_tools() {
    assert_eq!(BSKY_COMPOSER_MAX_GRAPHEMES, 300);
    assert_eq!(BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES, 1000);
    assert_eq!(BSKY_COMPOSER_MAX_GALLERY_IMAGES, 4);
    assert_eq!(BSKY_COMPOSER_MAX_ALT_TEXT, 2000);
    assert_eq!(BlueskyPalette::hex_string(BSKY_COMPOSER_OVER_300_PIE_HEX), "#E60000");
    assert_eq!(BSKY_SELF_LABEL_VALUES, ["sexual", "nudity", "porn", "graphic-media"]);
    assert_eq!(BSKY_THREADGATE_RULE_NAMES.len(), 6);
    assert_eq!(bsky_composer_thread_numbering(0, 3), "1/3");

    let sample = bluesky_ui_probe::m5_core::UTF8_CJK_EMOJI_SAMPLE;
    let g_count = bsky_composer_grapheme_count(sample);
    assert!(g_count > 0 && g_count < sample.len());

    assert!(bsky_composer_validate_publish("   ", &[], false, false).is_err());
    assert!(bsky_composer_validate_publish(&"x".repeat(301), &[], false, false).is_err());
    assert!(bsky_composer_validate_publish(&"x".repeat(301), &[], false, true).is_ok());
    assert!(bsky_composer_validate_publish(&"x".repeat(1001), &[], false, true).is_err());
    assert!(bsky_composer_can_add_image(3));
    assert!(!bsky_composer_can_add_image(4));

    let img_no_alt = vec![ComposerMediaDraft {
        url_or_id: "https://cdn.bsky.app/1.png".to_string(),
        kind: "image".to_string(),
        alt_text: String::new(),
    }];
    assert!(bsky_composer_validate_publish("pic", &img_no_alt, true, false).is_err());
    assert!(bsky_composer_validate_publish("pic", &img_no_alt, false, false).is_ok());

    let url = bsky_detect_first_link_url("See https://bsky.app/docs").expect("link url");
    assert_eq!(validate_composer_link_url(&url).unwrap(), "bsky.app");

    let mut owned = std::collections::HashSet::new();
    owned.insert("bot_owned".to_string());
    assert!(bsky_composer_can_act_as_bot("bot_owned", &owned));
    assert!(!bsky_composer_can_act_as_bot("bot_foreign", &owned));
}

#[test]
fn bsky_f26_profile_standard_labeler_and_ai_bot_tabs() {
    let geom = BskyProfileHeaderGeometry::desktop_default();
    assert_eq!(geom.banner_height_px, 150.0);
    assert_eq!(geom.avatar_px, 90.0);
    assert_eq!(geom.avatar_frame_px, 94.0);
    assert_eq!(geom.avatar_top_px, 104.0);
    assert_eq!(geom.avatar_left_px, 10.0);
    assert_eq!(geom.labeler_avatar_radius_px, 12.0);
    assert_eq!(geom.live_ring_hex, "#E91646");

    let human = bluesky_ui_probe::m6_screens::make_m6_actor(
        "u:1001",
        "alice.bsky.social",
        "Alice",
        ActorKind::Human,
        Some(1001),
    );
    let labeler = bluesky_ui_probe::m6_screens::make_m6_actor(
        "did:web:ozone.ombhrum.com",
        "ozone.ombhrum.com",
        "Ozone Mod",
        ActorKind::Human,
        None,
    );
    let bot = bluesky_ui_probe::m6_screens::make_m6_actor(
        "b:42001",
        "ferris-bot.bsky.social",
        "Ferris AI Bot",
        ActorKind::Bot,
        Some(42001),
    );

    assert_eq!(resolve_bsky_profile_kind(&human, false), BskyProfileKind::Standard);
    assert_eq!(resolve_bsky_profile_kind(&labeler, true), BskyProfileKind::Labeler);
    assert_eq!(resolve_bsky_profile_kind(&bot, false), BskyProfileKind::AiBot);

    let std_tabs = resolve_bsky_profile_tabs(BskyProfileKind::Standard);
    for tab in ["Posts", "Replies", "Media", "Videos", "Likes", "Feeds", "Starter Packs", "Lists"] {
        assert!(std_tabs.contains(&tab), "missing standard profile tab `{tab}`");
    }
    let lbl_tabs = resolve_bsky_profile_tabs(BskyProfileKind::Labeler);
    assert_eq!(lbl_tabs[0], "Labels");
    assert!(lbl_tabs.contains(&"Lists"));
    let bot_tabs = resolve_bsky_profile_tabs(BskyProfileKind::AiBot);
    assert!(bot_tabs.contains(&"Bot Capabilities & Creations"));

    assert_eq!(
        build_chat_with_bot_action(&bot),
        Some(CommunityWorkspaceAction::OpenDmWithActor { linked_user_id: 42001 })
    );

    // 20-labeler cap + 21st CantSubscribePrompt error
    let mut subs = Vec::new();
    for idx in 1..=BSKY_LABELER_SUB_CAP {
        assert!(try_subscribe_bsky_labeler(&mut subs, &format!("did:plc:lbl{idx:018}")).is_ok());
    }
    assert_eq!(subs.len(), 20);
    let err_21 = try_subscribe_bsky_labeler(&mut subs, "did:plc:lbl000000000000000021")
        .expect_err("21st labeler must be rejected");
    assert!(err_21.contains("Can't subscribe"));

    // Exact invalid handle badge (U+26A0, no FE0F, no space)
    assert_eq!(BSKY_INVALID_HANDLE_BADGE, "\u{26A0}Invalid Handle");
    assert_eq!(format_bsky_handle_or_invalid_badge("handle.invalid"), "\u{26A0}Invalid Handle");
    assert_eq!(format_bsky_handle_or_invalid_badge("alice.bsky.social"), "@alice.bsky.social");

    // Blocked profile hides bio & tabs
    let vis_blocked = compute_bsky_profile_visibility(true);
    assert!(!vis_blocked.show_bio && !vis_blocked.show_tabs && vis_blocked.show_unblock_prompt);
    let vis_normal = compute_bsky_profile_visibility(false);
    assert!(vis_normal.show_bio && vis_normal.show_tabs && !vis_normal.show_unblock_prompt);

    // UAX #29 grapheme boundaries: 64 / 256 / 20
    assert_eq!((BSKY_MAX_DISPLAY_NAME_G, BSKY_MAX_BIO_G, BSKY_MAX_PRONOUNS_G), (64, 256, 20));
    assert!(validate_bsky_profile_edit_limits(&"a".repeat(64), &"b".repeat(256), &"p".repeat(20)).is_ok());
    assert!(validate_bsky_profile_edit_limits(&"a".repeat(65), "bio", "they/them").is_err());
    assert!(validate_bsky_profile_edit_limits("Alice", &"b".repeat(257), "they/them").is_err());
    assert!(validate_bsky_profile_edit_limits("Alice", "bio", &"p".repeat(21)).is_err());
}

#[test]
fn bsky_f27_search_advanced_collapse_and_grouped_notifications() {
    assert_eq!(
        BSKY_EXPLORE_SECTIONS,
        ["trends", "videos", "suggested_accounts", "starter_packs", "featured_ai_bots"]
    );
    assert_eq!(
        BSKY_SEARCH_TABS,
        ["Top", "Latest", "People", "AI Bots", "Feeds", "Starter Packs"]
    );

    let default_f = BskyAdvancedSearchFilters::default();
    assert!(!has_post_only_search_filters(&default_f));
    assert_eq!(resolve_bsky_search_tabs(&default_f), BSKY_SEARCH_TABS.to_vec());

    // Post-only filter collapses strictly to ["Top", "Latest"]
    let post_only = BskyAdvancedSearchFilters {
        from_handle: "alice.bsky.social".to_string(),
        has_media: true,
        ..Default::default()
    };
    assert!(has_post_only_search_filters(&post_only));
    assert_eq!(resolve_bsky_search_tabs(&post_only), vec!["Top", "Latest"]);
    let composed = compose_advanced_search_query("rust", &post_only);
    assert!(composed.contains("from:@alice.bsky.social") && composed.contains("has:media"));

    // lang: alone preserves all 6 tabs
    let lang_only = BskyAdvancedSearchFilters {
        lang: "en".to_string(),
        ..Default::default()
    };
    assert!(!has_post_only_search_filters(&lang_only));
    assert_eq!(resolve_bsky_search_tabs(&lang_only), BSKY_SEARCH_TABS.to_vec());

    // Grouped Likes, Reposts, Follows vs Individual Reply
    let notifs = vec![
        bluesky_ui_probe::m6_screens::make_m6_notif("n1", "u:2", "bob.bsky.social", "Bob", ActorKind::Human, CommunityNotificationKind::Like, Some("p1"), 1001),
        bluesky_ui_probe::m6_screens::make_m6_notif("n2", "u:3", "carol.bsky.social", "Carol", ActorKind::Human, CommunityNotificationKind::Like, Some("p1"), 1002),
        bluesky_ui_probe::m6_screens::make_m6_notif("n3", "u:2", "bob.bsky.social", "Bob", ActorKind::Human, CommunityNotificationKind::Repost, Some("p1"), 1003),
        bluesky_ui_probe::m6_screens::make_m6_notif("n4", "b:9", "ferris.bsky.social", "Ferris", ActorKind::Bot, CommunityNotificationKind::Repost, Some("p1"), 1004),
        bluesky_ui_probe::m6_screens::make_m6_notif("n5", "u:4", "dave.bsky.social", "Dave", ActorKind::Human, CommunityNotificationKind::Follow, None, 1005),
        bluesky_ui_probe::m6_screens::make_m6_notif("n6", "u:5", "eve.bsky.social", "Eve", ActorKind::Human, CommunityNotificationKind::Follow, None, 1006),
        bluesky_ui_probe::m6_screens::make_m6_notif("n7", "b:9", "ferris.bsky.social", "Ferris", ActorKind::Bot, CommunityNotificationKind::Reply, Some("p1"), 1007),
    ];
    let grouped = group_bsky_notifications(&notifs);
    assert_eq!(grouped.len(), 4);
    assert!(grouped.iter().any(|r| matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Like, count: 2, .. })));
    assert!(grouped.iter().any(|r| matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Repost, count: 2, .. })));
    assert!(grouped.iter().any(|r| matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Follow, count: 2, .. })));
    assert!(grouped.iter().any(|r| matches!(r, BskyGroupedNotificationRow::Individual(n) if n.kind == CommunityNotificationKind::Reply)));

    // RefreshPill reload + markAllSeen clearing badge to integer 0
    let mut st = CommunityWorkspaceState::default();
    st.bsky_notif_refresh_pill_visible = true;
    assert!(trigger_bsky_notifications_refresh_pill(&mut st));
    assert!(!st.bsky_notif_refresh_pill_visible);
    assert_eq!(st.bsky_notif_reload_count, 1);

    st.notifications = notifs;
    st.unread_notifications = 7;
    let (badge, action) = apply_bsky_mark_all_seen(&mut st);
    assert_eq!(badge, 0);
    assert_eq!(action, CommunityWorkspaceAction::UnreadCountChanged(0));
    assert_eq!(st.unread_notifications, 0);
    assert!(BSKY_NOTIF_TABS.len() >= 2);
}

#[test]
fn bsky_f28_feeds_saved_lists_starter_packs_and_bookmarks() {
    let dir = default_bsky_feeds_directory();
    assert!(feeds_directory_has_ai_bot_feeds(&dir));
    assert!(!default_bsky_starter_packs().is_empty());

    let valid_draft = BskyCustomFeedRegistrationDraft {
        service_did: "did:web:feeds.ombhrum.com".to_string(),
        rkey: "bot-showcase".to_string(),
        display_name: "Bot Showcase".to_string(),
        description: "AI Bots feed".to_string(),
        accepts_interactions: true,
    };
    assert_eq!(
        validate_bsky_custom_feed_registration(&valid_draft).unwrap(),
        "at://did:web:feeds.ombhrum.com/app.bsky.feed.generator/bot-showcase"
    );
    assert!(validate_bsky_custom_feed_registration(&BskyCustomFeedRegistrationDraft {
        service_did: "bad-did".to_string(),
        ..valid_draft.clone()
    })
    .is_err());
    assert!(validate_bsky_custom_feed_registration(&BskyCustomFeedRegistrationDraft {
        display_name: String::new(),
        ..valid_draft
    })
    .is_err());

    // SavedFeeds 68px row height, reorder dirty-save, and InvalidFeedsNotice save lock
    assert_eq!(BSKY_SAVED_FEEDS_ROW_HEIGHT_PX, 68.0);
    let mut editor = BskySavedFeedsEditorState::default_seeded();
    assert!(!editor.is_dirty && !editor.can_save());
    assert!(editor.move_down(0));
    assert!(editor.is_dirty && editor.can_save());
    editor.mark_saved();
    assert!(!editor.is_dirty && !editor.can_save());

    editor.rows.push(BskySavedFeedRow {
        id: "invalid".to_string(),
        uri: "at://did:plc:gone/app.bsky.feed.generator/deleted".to_string(),
        display_name: "Deleted Feed".to_string(),
        pinned: true,
        is_valid: false,
    });
    editor.is_dirty = true;
    assert!(editor.has_invalid_feeds_notice());
    assert!(!editor.can_save());

    // List purposes
    let purposes = BskyListPurpose::all_lexicon_ids();
    assert!(purposes.iter().any(|p| p.ends_with("#curatelist")));
    assert!(purposes.iter().any(|p| p.ends_with("#modlist")));
    assert!(purposes.iter().any(|p| p.ends_with("#referencelist")));

    // 3-step Starter Pack Wizard (150 default, 500 max, <=3 feeds)
    assert_eq!(BskyStarterPackWizardStep::ALL.len(), 3);
    assert_eq!(BSKY_STARTER_PACK_DEFAULT_SIZE, 150);
    assert_eq!(BSKY_STARTER_PACK_MAX_SIZE, 500);
    let mut wiz = BskyStarterPackWizardState::default();
    assert_eq!(wiz.target_size, 150);
    assert!(wiz.set_target_size(500).is_ok());
    assert!(wiz.set_target_size(501).is_err());
    wiz.name = "Rust Citizens".to_string();
    assert!(wiz.next_step().is_ok());
    wiz.selected_member_dids.push("did:web:bots.ombhrum.com".to_string());
    assert!(wiz.next_step().is_ok());
    assert!(wiz.add_feed("at://did:web:a/app.bsky.feed.generator/1".to_string()).is_ok());
    assert!(wiz.add_feed("at://did:web:a/app.bsky.feed.generator/2".to_string()).is_ok());
    assert!(wiz.add_feed("at://did:web:a/app.bsky.feed.generator/3".to_string()).is_ok());
    assert!(wiz.add_feed("at://did:web:a/app.bsky.feed.generator/4".to_string()).is_err());
    assert!(wiz.validate_complete().is_ok());

    // BookmarkNotFound graceful delete without panic
    let mut st = CommunityWorkspaceState::default();
    let tomb_uri = "at://did:plc:alice/app.bsky.feed.post/gone".to_string();
    st.bsky_bookmark_tombstones.push((tomb_uri.clone(), "gone".to_string(), 1000));
    let deleted_item = bluesky_ui_probe::m6_screens::make_m6_deleted_feed_item("gone2");
    let views = build_bsky_bookmark_views(&[deleted_item], &st.bsky_bookmark_tombstones);
    assert_eq!(views.len(), 2);
    assert!(views.iter().all(|v| matches!(v, BskyBookmarkEntryView::NotFound { .. })));
    assert!(remove_bsky_not_found_bookmark(&mut st, &tomb_uri));
    assert!(!remove_bsky_not_found_bookmark(&mut st, &tomb_uri));
}

#[test]
fn bsky_f29_moderation_report_dialog_and_ozone_console() {
    assert_eq!(BSKY_MODERATION_LABELER_CAP, 20);
    assert_eq!(
        BSKY_CONTENT_FILTER_LABELS,
        ["porn", "sexual", "graphic-media", "nudity"]
    );
    assert_eq!(BSKY_REPORT_CATEGORIES_COUNT, 8);
    assert_eq!(BSKY_REPORT_MAX_REASON_G, 2000);

    // User Moderation Settings: 20-cap labelers, <18 adult toggle lock, Muted Words CRUD
    let mut prefs = BskyUserModerationPrefsState::default();
    let initial = prefs.subscribed_labelers.len();
    for idx in initial..BSKY_MODERATION_LABELER_CAP {
        assert!(prefs
            .subscribe_labeler(format!("did:plc:modlbl{idx:017}"))
            .is_ok());
    }
    assert_eq!(prefs.subscribed_labelers.len(), 20);
    assert!(prefs
        .subscribe_labeler("did:plc:modlbloverflow00001".to_string())
        .is_err());

    assert!(!bsky_can_toggle_adult_content(Some(16)));
    assert!(bsky_can_toggle_adult_content(Some(18)));
    prefs.set_user_age_years(Some(16));
    assert!(!prefs.set_adult_content_enabled(true));
    assert!(!prefs.adult_content_enabled);

    let mw_id = prefs
        .add_muted_word("spoiler", false, "7 days", true)
        .expect("create muted word");
    assert!(prefs.update_muted_word(&mw_id, "spoiler-v2", true, "Forever", false));
    assert_eq!(prefs.muted_words[0].value, "spoiler-v2");
    assert!(prefs.remove_muted_word(&mw_id));
    assert!(prefs.muted_words.is_empty());

    // 8-category ReportDialog incl. "Fake account or bot" & 2000-grapheme cap
    assert_eq!(BskyReportCategory::ALL.len(), 8);
    assert!(BskyReportCategory::includes_fake_bot());
    assert_eq!(BskyReportCategory::FakeAccountOrBot.title(), "Fake account or bot");
    assert!(validate_bsky_report_reason(&"x".repeat(2000)).is_ok());
    assert!(validate_bsky_report_reason(&"x".repeat(2001)).is_err());

    // Ozone Console: exact 5 queue tabs, 7 mod events, AI-Bot audit trail, RBAC triage guard, label syntax
    let tabs: Vec<&str> = OzoneQueueTab::ALL.iter().map(|t| t.label()).collect();
    assert_eq!(tabs, vec!["Open", "Escalated", "Queued", "Assigned", "Closed"]);
    let events: Vec<&str> = OzoneModEventKind::ALL.iter().map(|e| e.slug()).collect();
    assert_eq!(
        events,
        vec![
            "label",
            "negate",
            "takedown",
            "reverse_takedown",
            "escalate",
            "acknowledge",
            "comment"
        ]
    );
    assert!(validate_ozone_label_value("creation-approved").is_ok());
    assert!(validate_ozone_label_value("Bad Label!").is_err());
    assert!(validate_ozone_label_value(&"a".repeat(129)).is_err());

    assert!(!ozone_role_can_takedown(OzoneTeamRole::Triage));
    assert!(!ozone_role_can_takedown(OzoneTeamRole::Verifier));
    assert!(ozone_role_can_takedown(OzoneTeamRole::Moderator));
    assert!(ozone_role_can_takedown(OzoneTeamRole::Admin));
    assert!(validate_ozone_mod_event_for_role(
        OzoneTeamRole::Triage,
        OzoneModEventKind::Takedown,
        None
    )
    .is_err());

    let mut ozone = BskyOzoneConsoleState::default();
    assert!(ozone.has_ai_bot_audit_trail());
    let subj = ozone.subjects[0].subject_uri.clone();
    assert!(ozone
        .emit_event(
            OzoneTeamRole::Triage,
            subj.clone(),
            OzoneModEventKind::Takedown,
            None,
            "blocked".to_string()
        )
        .is_err());
    assert!(ozone
        .emit_event(
            OzoneTeamRole::Moderator,
            subj,
            OzoneModEventKind::Label,
            Some("spam".to_string()),
            "confirmed".to_string()
        )
        .is_ok());
}

#[test]
fn bsky_f30_atproto_settings_bot_studio_ime_escape_and_shell_bridge() {
    let mut acct = BskyAtprotoAccountState::default();
    assert!(acct.displays_did_handle_pds_relay());

    // .car export trigger
    let summary = acct.trigger_car_export().expect("trigger CAR export");
    assert!(summary.contains("com.atproto.sync.getRepo"));
    assert_eq!(acct.car_export_count, 1);

    // App Password create + revoke
    let pw = acct
        .create_app_password("desktop-e2e", false)
        .expect("create app password");
    assert_eq!(pw.name, "desktop-e2e");
    assert!(!pw.privileged);
    assert_eq!(pw.secret_once.as_deref().map(str::len), Some(19));
    assert!(acct.revoke_app_password("desktop-e2e"));
    assert!(acct.app_passwords.is_empty());

    // Official {val: "bot"} Automation Label toggle
    let on = acct.toggle_automation_bot_label();
    assert!(acct.automation_label_bot_enabled);
    assert_eq!(on["values"][0]["val"], "bot");
    let off = acct.toggle_automation_bot_label();
    assert!(!acct.automation_label_bot_enabled);
    assert_eq!(off["values"].as_array().map(Vec::len), Some(0));

    // AI Bot Studio DID + Multikey + declaration lexicon + autonomy
    let bot = bluesky_ui_probe::m6_screens::make_m6_actor(
        "b:42001",
        "ferris-bot.bsky.social",
        "Ferris AI Bot",
        ActorKind::Bot,
        Some(42001),
    );
    let bot_id = build_bot_studio_identity_summary(&bot);
    assert!(bot_id.did.starts_with("did:"));
    assert!(!bot_id.signing_key_multikey.is_empty());
    assert_eq!(bot_id.declaration_lexicon, "app.fabushi.bot.declaration");
    assert_eq!(bot_id.autonomy_mode, bot.bot_autonomy_mode);

    // 27 shell bridge methods, Cmd+Shift+C, 5-level Escape cascade, CJK IME, Logout teardown
    assert_eq!(verify_community_shell_bridge_methods(), 27);
    assert!(verify_cmd_shift_c_toggle_contract());
    assert_eq!(
        verify_escape_cascade_order(),
        vec!["Popover", "Modal", "InputBlur", "RouteBack", "Chats"]
    );
    assert!(verify_cjk_ime_preedit_cleared_on_input_switch());
    assert!(verify_logout_workspace_teardown_contract());

    // Zero OpenBot legacy blue regressions & live filesystem zero #![allow(dead_code|unused)]
    let td_dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0x007CF7, 14, 18);
    let hub = compute_community_hub_layout(&td_dark, 1440.0);
    assert_eq!(hub.legacy_blue_pill_count, 0);
    assert_eq!(bluesky_ui_probe::m6_screens::scan_desktop_allow_dead_code_count(), 0);
}

#[test]
fn t5_f02_content_hider_multi_label_takedown_and_show_pref() {
    use gpui_telegram_desktop::views::community::BskyLabelVisibilityPref;

    // Attack 1: Prepending self-label "sexual" before Ozone "!takedown" with is_revealed=true
    // MUST still return hidden=true, no_override=true for "!takedown"!
    let mixed = vec![
        BskyPostLabel {
            val: "sexual".to_string(),
            src_did: "did:plc:author1".to_string(),
            labeler_name: "the author".to_string(),
            no_override: false,
            is_self_label: true,
        },
        BskyPostLabel {
            val: "!takedown".to_string(),
            src_did: "did:plc:ozone1".to_string(),
            labeler_name: "Ozone".to_string(),
            no_override: false,
            is_self_label: false,
        },
    ];
    let dec1 = evaluate_bsky_content_hider(&mixed, &HashMap::new(), true)
        .expect("mixed labels must produce ContentHider decision");
    assert!(dec1.hidden, "Attack 1: !takedown must remain hidden even when is_revealed=true");
    assert!(dec1.no_override, "Attack 1: !takedown must force no_override=true");
    assert!(!dec1.revealed);
    assert_eq!(dec1.label_val, "!takedown");

    // Attack 2: !takedown / !suspend / !hide with no_override=false + viewer pref "ignore" or "show" MUST still hide!
    for forced_val in ["!takedown", "!suspend", "!hide", "!TAKEDOWN", "!SUSPEND", "!HIDE"] {
        let lbls = vec![BskyPostLabel {
            val: forced_val.to_string(),
            src_did: "did:plc:ozone1".to_string(),
            labeler_name: "Ozone".to_string(),
            no_override: false,
            is_self_label: false,
        }];
        let mut prefs = HashMap::new();
        prefs.insert(forced_val.to_string(), "ignore".to_string());
        prefs.insert(forced_val.to_ascii_lowercase(), "show".to_string());
        let dec = evaluate_bsky_content_hider(&lbls, &prefs, true)
            .expect("forced label must never be skipped by ignore/show");
        assert!(dec.hidden && dec.no_override && !dec.revealed);
        if forced_val.eq_ignore_ascii_case("!suspend") {
            assert_eq!(dec.label_display, "Account Suspended");
        }
    }

    // Attack 3: toggle_bsky_content_hider_reveal MUST return false on !takedown/!suspend/!hide even when no_override=false
    let mut st = CommunityWorkspaceState::default();
    st.bsky_post_overlay_mut("p_td").labels = vec![BskyPostLabel {
        val: "!takedown".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    assert!(!st.toggle_bsky_content_hider_reveal("p_td"));
    assert!(!st.is_bsky_hider_revealed("p_td"));

    st.bsky_post_overlay_mut("p_susp").labels = vec![BskyPostLabel {
        val: "!suspend".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    assert!(!st.toggle_bsky_content_hider_reveal("p_susp"));
    assert!(!st.is_bsky_hider_revealed("p_susp"));

    st.bsky_post_overlay_mut("p_hd").labels = vec![BskyPostLabel {
        val: "!HIDE".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    assert!(!st.toggle_bsky_content_hider_reveal("p_hd"));
    assert!(!st.is_bsky_hider_revealed("p_hd"));

    // Attack 4: BskyLabelVisibilityPref::Show ("show") un-hides warnable label ("sexual") without un-hiding !takedown
    let mut show_prefs = HashMap::new();
    show_prefs.insert(
        "sexual".to_string(),
        BskyLabelVisibilityPref::Show.as_pref_str().to_string(),
    );
    show_prefs.insert(
        "!takedown".to_string(),
        BskyLabelVisibilityPref::Show.as_pref_str().to_string(),
    );
    let warn_only = vec![BskyPostLabel {
        val: "sexual".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    assert!(
        evaluate_bsky_content_hider(&warn_only, &show_prefs, false).is_none(),
        "BskyLabelVisibilityPref::Show must allow viewing non-forced warnable label"
    );
    let mixed_with_show = evaluate_bsky_content_hider(&mixed, &show_prefs, true)
        .expect("!takedown must still block even when both sexual and !takedown have Show pref");
    assert!(mixed_with_show.hidden && mixed_with_show.no_override);
}

#[test]
fn t5_f02_compact_density_masks_content_hider_takedown() {
    use gpui_telegram_desktop::views::community::compact_post_preview_text_with_hider;
    use gpui_telegram_proto::community_contracts::CommunityPostDto;

    let td_labels = vec![BskyPostLabel {
        val: "!takedown".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    let dec = evaluate_bsky_content_hider(&td_labels, &HashMap::new(), true)
        .expect("!takedown decision");
    assert!(dec.hidden && dec.no_override);

    // Attack 5: Compact density preview MUST mask raw title/body whenever hider_decision.hidden is true
    // even when post.is_nsfw == false and post.is_spoiler == false.
    let post: CommunityPostDto = serde_json::from_value(serde_json::json!({
        "post_id": "p_td_compact",
        "author_actor_id": "u:1",
        "author_handle": "badactor",
        "author_display_name": "Bad Actor",
        "title": "TAKEDOWN_ILLEGAL_TITLE_LEAK",
        "body": "TAKEDOWN_ILLEGAL_TEXT_LEAKED_IN_COMPACT_MODE",
        "is_nsfw": false,
        "is_spoiler": false,
        "created_at_ms": 1_700_000_000_000i64
    }))
    .expect("deserialize post");
    let preview_en = compact_post_preview_text_with_hider(&post, false, Some(&dec), "en");
    assert!(!preview_en.contains("TAKEDOWN_ILLEGAL_TITLE_LEAK"));
    assert!(!preview_en.contains("TAKEDOWN_ILLEGAL_TEXT_LEAKED_IN_COMPACT_MODE"));
    assert!(preview_en.contains("Takedown"));
    let preview_zh = compact_post_preview_text_with_hider(&post, false, Some(&dec), "zh");
    assert!(!preview_zh.contains("TAKEDOWN_ILLEGAL_TITLE_LEAK"));
    assert!(!preview_zh.contains("TAKEDOWN_ILLEGAL_TEXT_LEAKED_IN_COMPACT_MODE"));

    // Attack 6: !suspend MUST also mask raw title/body in Compact density mode!
    let susp_labels = vec![BskyPostLabel {
        val: "!suspend".to_string(),
        src_did: "did:plc:ozone1".to_string(),
        labeler_name: "Ozone".to_string(),
        no_override: false,
        is_self_label: false,
    }];
    let dec_susp = evaluate_bsky_content_hider(&susp_labels, &HashMap::new(), true)
        .expect("!suspend decision");
    assert!(dec_susp.hidden && dec_susp.no_override);
    let preview_susp = compact_post_preview_text_with_hider(&post, false, Some(&dec_susp), "en");
    assert!(!preview_susp.contains("TAKEDOWN_ILLEGAL_TITLE_LEAK"));
    assert!(!preview_susp.contains("TAKEDOWN_ILLEGAL_TEXT_LEAKED_IN_COMPACT_MODE"));
    assert!(preview_susp.contains("Account Suspended"));
}

#[test]
fn t5_f07_composer_and_profile_utf8_byte_limits() {
    // 150 x family ZWJ emoji = 150 graphemes, 3750 UTF-8 bytes (> 3000B limit)
    let zwj_150 = "👨‍👩‍👧‍👦".repeat(150);
    assert_eq!(bsky_composer_grapheme_count(&zwj_150), 150);
    assert_eq!(zwj_150.len(), 3750);
    assert_eq!(
        bsky_composer_validate_publish(&zwj_150, &[], false, false),
        Err("over_3000_bytes")
    );
    // Still within draft 10_000 byte cap
    assert!(bsky_composer_validate_publish(&zwj_150, &[], false, true).is_ok());

    // 100 x family ZWJ emoji = 100 graphemes, 2500 UTF-8 bytes (<= 3000B)
    let zwj_100 = "👨‍👩‍👧‍👦".repeat(100);
    assert_eq!(zwj_100.len(), 2500);
    assert!(bsky_composer_validate_publish(&zwj_100, &[], false, false).is_ok());

    // Combining mark bomb: 1 grapheme, 4001 bytes (> 3000B publish); 10001 bytes (> 10000B draft)
    let comb_4001 = format!("a{}", "\u{0301}".repeat(2000));
    assert_eq!(bsky_composer_grapheme_count(&comb_4001), 1);
    assert_eq!(comb_4001.len(), 4001);
    assert_eq!(
        bsky_composer_validate_publish(&comb_4001, &[], false, false),
        Err("over_3000_bytes")
    );
    let comb_10001 = format!("a{}", "\u{0301}".repeat(5000));
    assert_eq!(comb_10001.len(), 10_001);
    assert_eq!(
        bsky_composer_validate_publish(&comb_10001, &[], false, true),
        Err("over_10000_draft_bytes")
    );

    // 300 ASCII chars accepted
    assert!(bsky_composer_validate_publish(&"a".repeat(300), &[], false, false).is_ok());

    // Profile edit UTF-8 byte caps: 640B displayName, 2560B bio, 200B pronouns
    let dn_750 = "👨‍👩‍👧‍👦".repeat(30); // 30g <= 64g, 750B > 640B
    assert_eq!(dn_750.len(), 750);
    assert!(validate_bsky_profile_edit_limits(&dn_750, "ok bio", "they/them").is_err());

    let bio_2750 = "👨‍👩‍👧‍👦".repeat(110); // 110g <= 256g, 2750B > 2560B
    assert_eq!(bio_2750.len(), 2750);
    assert!(validate_bsky_profile_edit_limits("Alice", &bio_2750, "they/them").is_err());

    let pr_250 = "👨‍👩‍👧‍👦".repeat(10); // 10g <= 20g, 250B > 200B
    assert_eq!(pr_250.len(), 250);
    assert!(validate_bsky_profile_edit_limits("Alice", "ok bio", &pr_250).is_err());

    // Valid multi-byte strings within both grapheme and byte caps succeed
    let dn_ok = "👨‍👩‍👧‍👦".repeat(25); // 25g, 625B <= 640B
    let bio_ok = "👨‍👩‍👧‍👦".repeat(100); // 100g, 2500B <= 2560B
    let pr_ok = "👨‍👩‍👧‍👦".repeat(8); // 8g, 200B <= 200B
    assert!(validate_bsky_profile_edit_limits(&dn_ok, &bio_ok, &pr_ok).is_ok());
}

#[test]
fn t5_f08_nested_record_with_media_recursion_and_p2_4_labeler_did() {
    use gpui_telegram_desktop::views::community::BSKY_MAX_EMBED_DEPTH;

    let make_quote = || {
        BskyEmbedView::Record(BskyRecordQuoteEmbed {
            uri: "at://did:plc:a/app.bsky.feed.post/1".to_string(),
            cid: "cid1".to_string(),
            author_handle: "a.bsky.social".to_string(),
            author_display_name: "A".to_string(),
            author_did: "did:plc:a".to_string(),
            author_is_bot: false,
            text: "quoted".to_string(),
            created_at_ms: 1_733_000_000_000,
            has_nested_quote: false,
        })
    };

    // Valid RecordWithMedia (media = Images, record = Record) allowed at depth 0, blocked at depth >= 1
    let valid_rwm = BskyEmbedView::RecordWithMedia {
        media: Box::new(BskyEmbedView::Images(Vec::new())),
        record: Box::new(make_quote()),
    };
    assert!(bsky_resolve_quote_embed_safe(&valid_rwm, 0, false));
    assert!(!bsky_resolve_quote_embed_safe(&valid_rwm, 1, false));
    assert!(!bsky_resolve_quote_embed_safe(&valid_rwm, 1, true));
    assert!(!bsky_resolve_quote_embed_safe(
        &BskyEmbedView::Images(Vec::new()),
        BSKY_MAX_EMBED_DEPTH,
        true
    ));

    // Malicious RecordWithMedia where `media` is a Record(_) MUST be rejected at depth 0
    let media_is_record = BskyEmbedView::RecordWithMedia {
        media: Box::new(make_quote()),
        record: Box::new(make_quote()),
    };
    assert!(!bsky_resolve_quote_embed_safe(&media_is_record, 0, false));

    // Malicious 3-level nested RecordWithMedia inside `media` MUST be rejected at depth 0 and depth 1
    let nested_rwm_in_media = BskyEmbedView::RecordWithMedia {
        media: Box::new(BskyEmbedView::RecordWithMedia {
            media: Box::new(valid_rwm),
            record: Box::new(make_quote()),
        }),
        record: Box::new(make_quote()),
    };
    assert!(!bsky_resolve_quote_embed_safe(&nested_rwm_in_media, 0, false));
    assert!(!bsky_resolve_quote_embed_safe(&nested_rwm_in_media, 1, false));

    // P2-4: Labeler DID validation & case-insensitive dedup in both helpers
    let mut subs = Vec::new();
    assert!(try_subscribe_bsky_labeler(&mut subs, "not-a-did").is_err());
    assert!(try_subscribe_bsky_labeler(&mut subs, "http://evil.example").is_err());
    assert!(try_subscribe_bsky_labeler(&mut subs, "did:UPPER:abc").is_err());
    assert!(try_subscribe_bsky_labeler(&mut subs, "did:web:Ozone.Ombhrum.Com").is_ok());
    assert!(try_subscribe_bsky_labeler(&mut subs, "did:web:ozone.ombhrum.com").is_ok());
    assert_eq!(subs.len(), 1, "try_subscribe_bsky_labeler must deduplicate case-insensitively");

    let mut mod_prefs = BskyUserModerationPrefsState::default();
    assert!(mod_prefs.subscribe_labeler("not-a-did".to_string()).is_err());
    assert!(mod_prefs.subscribe_labeler("did:plc:bad/path".to_string()).is_err());
    let before = mod_prefs.subscribed_labelers.len();
    assert!(mod_prefs
        .subscribe_labeler("did:web:mod.ombhrum.com".to_string())
        .is_ok());
    assert!(mod_prefs
        .subscribe_labeler("did:web:MOD.OMBHRUM.COM".to_string())
        .is_ok());
    assert_eq!(mod_prefs.subscribed_labelers.len(), before + 1);
}
