//! Bluesky Desktop UI Contract & Probe E2E Suite (`bluesky-desktop-ui-v1`, `BSKY-F21`..`BSKY-F25`).
//!
//! ZERO `Application::headless().run(...)` calls — fast, deterministic, X11-free live state & layout execution.
//! Extended by Milestone M6 via `bluesky_ui_probe::m6_secondary`.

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
    alf_blues_legacy_audit, bsky_composer_can_act_as_bot, bsky_composer_can_add_image,
    bsky_composer_grapheme_count, bsky_composer_thread_numbering, bsky_composer_validate_publish,
    bsky_detect_first_link_url, bsky_image_grid_layout, bsky_interact_blocked_error,
    bsky_placeholder_label, bsky_post_exceeds_max_lines, bsky_post_menu_items,
    bsky_pwi_allows_embed_and_copy, bsky_repost_combined_count, bsky_resolve_quote_embed_safe,
    bsky_slice_richtext_segments, bsky_thread_can_non_author_reply, bsky_thread_nested_indent_px,
    bsky_thread_show_quotes_count, evaluate_bsky_content_hider, format_bsky_badge_count,
    format_exact_timestamp, BlueskyBreakpoint, BlueskyFontScale, BlueskyLayoutSpec, BlueskyPalette,
    BlueskyThemeMode, BlueskyThemeVariant, BskyEmbedView, BskyPostLabel, BskyRecordPlaceholderKind,
    BskyRecordQuoteEmbed, BskyRichTextSegmentKind, BskyThreadgateConfig, BskyThreadgateMode,
    CommunityWorkspaceState, ComposerMediaDraft, BSKY_ANCHOR_FONT_PX, BSKY_BLOCKED_USER_TOAST,
    BSKY_BUTTERFLY_SIZE_PX, BSKY_COMPOSE_CTA_TEXT, BSKY_COMPOSE_MINIMAL_PX,
    BSKY_COMPOSE_PROMPT_AVI_PX, BSKY_COMPOSER_MAX_ALT_TEXT, BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES,
    BSKY_COMPOSER_MAX_GALLERY_IMAGES, BSKY_COMPOSER_MAX_GRAPHEMES, BSKY_COMPOSER_OVER_300_PIE_HEX,
    BSKY_DELETED_ANCHOR_TOMBSTONE, BSKY_LEFT_NAV_ITEMS_COUNT, BSKY_LINEAR_AVI_PX,
    BSKY_LOAD_LATEST_BTN_PX, BSKY_MAX_POST_LINES, BSKY_POST_AVATAR_PX, BSKY_POST_MENU_ITEM_COUNT,
    BSKY_PROFILE_CARD_AVATAR_PX, BSKY_REPLY_DISABLED_OPACITY, BSKY_RIGHT_NAV_TRENDING_MAX,
    BSKY_SELF_LABEL_VALUES, BSKY_TAB_ACTIVE_UNDERLINE_PX, BSKY_TAB_BAR_WIDTH_PX,
    BSKY_THREADGATE_RULE_NAMES, BSKY_THREAD_LINE_PX, BSKY_TREE_AVI_PX, BSKY_TREE_INDENT_PX,
};
use gpui_telegram_desktop::views::shell::ActiveWorkspacePanel;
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
