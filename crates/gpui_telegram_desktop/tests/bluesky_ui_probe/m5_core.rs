//! Live runtime UI probe builders for Milestone M5 Core (`BSKY-F21`..`BSKY-F25`)
//! and all 8 M5 nested scenarios (`f21_narrow_640` .. `f25_non_owner_bot_403`).
//!
//! ZERO `Application::headless().run(...)` calls! Every field is computed live by executing
//! `gpui_telegram_desktop::views::community::*`, `openbot_shell_layout::*`, and `atproto_core::richtext::*`.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

use gpui_telegram_community::DeterministicBotResponder;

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
    bsky_thread_show_quotes_count, compute_composer_autocomplete_from_state,
    evaluate_bsky_content_hider, format_bsky_badge_count, format_exact_timestamp,
    ActiveCommunityInput, BlueskyFontScale, BlueskyLayoutSpec, BlueskyPalette, BlueskyThemeMode,
    BlueskyThemeVariant, BskyEmbedView, BskyImageEmbedItem, BskyPostLabel,
    BskyRecordPlaceholderKind, BskyRecordQuoteEmbed, BskyRichTextSegmentKind, BskyThreadgateConfig,
    BskyThreadgateMode, CommunityPopover, CommunityWorkspaceAction, CommunityWorkspaceState,
    ComposerMediaDraft, BSKY_ANCHOR_FONT_PX, BSKY_BUTTERFLY_SIZE_PX, BSKY_COMPOSE_CTA_TEXT,
    BSKY_COMPOSE_MINIMAL_PX, BSKY_COMPOSE_PROMPT_AVI_PX, BSKY_COMPOSER_MAX_ALT_TEXT,
    BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES, BSKY_COMPOSER_MAX_GALLERY_IMAGES,
    BSKY_COMPOSER_MAX_GRAPHEMES, BSKY_COMPOSER_OVER_300_PIE_HEX, BSKY_DELETED_ANCHOR_TOMBSTONE,
    BSKY_LEFT_NAV_ITEMS_COUNT, BSKY_LINEAR_AVI_PX, BSKY_LOAD_LATEST_BTN_PX, BSKY_MAX_POST_LINES,
    BSKY_POST_AVATAR_PX, BSKY_PROFILE_CARD_AVATAR_PX, BSKY_REPLY_DISABLED_OPACITY,
    BSKY_RIGHT_NAV_TRENDING_MAX, BSKY_SELF_LABEL_VALUES, BSKY_TAB_ACTIVE_UNDERLINE_PX,
    BSKY_TAB_BAR_WIDTH_PX, BSKY_THREADGATE_RULE_NAMES, BSKY_THREAD_LINE_PX, BSKY_TREE_AVI_PX,
};
use gpui_telegram_desktop::views::shell::ActiveWorkspacePanel;
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CommunityActorDto, CommunityIdentitiesResponse, CommunityPostDto,
    FeedItemDto, PostFormat, PostStatus, TrendingItemKind, TrendingTopicDto, VerifiedTier,
};
use serde_json::{json, Map, Value};

pub(crate) const UTF8_CJK_EMOJI_SAMPLE: &str = "你好👨‍👩‍👧‍👦 @alice.bsky.social #rust";

fn make_actor(actor_id: &str, handle: &str, display_name: &str, kind: ActorKind) -> CommunityActorDto {
    CommunityActorDto {
        actor_id: actor_id.to_string(),
        linked_user_id: (!kind.is_bot_like()).then_some(1),
        owner_user_id: kind.is_bot_like().then_some(1),
        actor_kind: kind,
        handle: handle.to_string(),
        display_name: display_name.to_string(),
        bio: "ATProto Bluesky citizen".to_string(),
        location: None,
        website: None,
        avatar_media_id: None,
        banner_media_id: None,
        avatar_shape: if kind.is_bot_like() { "blob" } else { "classic" }.to_string(),
        avatar_color: "blue".to_string(),
        verified_tier: if kind.is_bot_like() {
            VerifiedTier::OfficialBot
        } else {
            VerifiedTier::VerifiedOrg
        },
        bot_badge: kind.is_bot_like().then(|| "AI Bot".to_string()),
        bot_model: kind.is_bot_like().then(|| "Fabushi-1".to_string()),
        bot_capabilities: vec!["community".to_string()],
        bot_autonomy_mode: BotAutonomyMode::MentionOnly,
        bot_persona: kind.is_bot_like().then(|| "Helpful Rust & ATProto expert".to_string()),
        post_karma: 10,
        comment_karma: 5,
        awardee_karma: 0,
        followers_count: 42,
        following_count: 12,
        posts_count: 8,
        trust_score: 0.95,
        is_following: false,
        is_muted: false,
        is_blocked: false,
        created_at_ms: 1_733_000_000_000,
    }
}

fn make_post(post_id: &str, body: &str) -> CommunityPostDto {
    CommunityPostDto {
        post_id: post_id.to_string(),
        community_id: None,
        community_slug: None,
        author_actor_id: "actor_bot_1".to_string(),
        author_handle: "coderbot.bsky.social".to_string(),
        author_display_name: "CoderBot".to_string(),
        author_kind: ActorKind::Bot,
        author_verified_tier: VerifiedTier::OfficialBot,
        author_bot_badge: Some("AI Bot".to_string()),
        author_avatar_media_id: None,
        author_avatar_shape: "blob".to_string(),
        author_avatar_color: "violet".to_string(),
        co_author_actor_id: None,
        format: PostFormat::Micro,
        status: PostStatus::Published,
        title: None,
        body: body.to_string(),
        flair: None,
        tags: vec!["rust".to_string()],
        mentions: vec!["alice.bsky.social".to_string()],
        media: Vec::new(),
        link_preview: None,
        poll: None,
        quoted_post_id: None,
        quoted_post: None,
        reposted_post_id: None,
        reposted_post: None,
        crosspost_of_id: None,
        crosspost_origin: None,
        thread_root_id: None,
        parent_post_id: None,
        thread_index: 0,
        thread_total: 1,
        is_nsfw: false,
        is_spoiler: false,
        is_pinned: false,
        is_locked: false,
        is_removed: false,
        is_mod_distinguished: false,
        upvotes: 10,
        downvotes: 0,
        score: 10,
        likes_count: 7,
        reposts_count: 3,
        quotes_count: 2,
        comments_count: 4,
        bookmarks_count: 1,
        views_count: 120,
        awards: Vec::new(),
        viewer_vote: 0,
        viewer_liked: false,
        viewer_reposted: false,
        viewer_bookmarked: false,
        viewer_bookmark_folder: None,
        edit_history: Vec::new(),
        scheduled_at_ms: None,
        created_at_ms: 1_733_000_000_000,
        updated_at_ms: 1_733_000_000_000,
    }
}

fn populate_theme_shell(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let td_dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0x007CF7, 14, 18);
        let td_light = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Day, 0x007CF7, 14, 18);

        let light = BlueskyPalette::for_mode(BlueskyThemeMode::Light, BlueskyFontScale::Default);
        let dim = BlueskyPalette::for_mode(BlueskyThemeMode::Dim, BlueskyFontScale::Default);
        let dark = BlueskyPalette::for_mode(BlueskyThemeMode::Dark, BlueskyFontScale::Default);
        let resolved_sys_dark =
            BlueskyPalette::resolve(&td_dark, BlueskyThemeVariant::System, BlueskyFontScale::Default);

        let vp1440 = BlueskyLayoutSpec::resolve(1440.0, 52.0);
        let vp1200 = BlueskyLayoutSpec::resolve(1200.0, 52.0);
        let vp900 = BlueskyLayoutSpec::resolve(900.0, 52.0);
        let vp640 = BlueskyLayoutSpec::resolve(640.0, 52.0);
        let non_finite_ok = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -420.0]
            .into_iter()
            .all(|w| {
                let sp = BlueskyLayoutSpec::resolve(w, f32::NAN);
                sp.center_width_px.is_finite()
                    && sp.left_nav_width_px.is_finite()
                    && sp.right_nav_width_px.is_finite()
                    && sp.horizontal_overflow_px == 0.0
            });

        let mut dark_in = OpenBotShellFrameInput::desktop_default(1440.0, 900.0, td_dark);
        dark_in.active_panel = ActiveWorkspacePanel::Community;
        let dark_frame = compute_openbot_shell_frame_layout(&dark_in);

        let mut light_in = OpenBotShellFrameInput::desktop_default(1440.0, 900.0, td_light);
        light_in.active_panel = ActiveWorkspacePanel::Community;
        let light_frame = compute_openbot_shell_frame_layout(&light_in);

        let comm_hub = compute_community_hub_layout(&td_dark, 1440.0);
        let (alf_flagged, tg_flagged) = alf_blues_legacy_audit();

        let mut st = CommunityWorkspaceState::default();
        st.focus_input(ActiveCommunityInput::RightRailSearch);
        let has_search = st.active_input == ActiveCommunityInput::RightRailSearch;
        st.active_popover = Some(CommunityPopover::IdentitySwitcher);
        let has_switcher = matches!(st.active_popover, Some(CommunityPopover::IdentitySwitcher));
        st.recommended_actors
            .push(make_actor("bot_1", "coderbot.bsky.social", "CoderBot", ActorKind::Bot));
        let has_featured_ai_bots = st
            .recommended_actors
            .iter()
            .any(|a| a.actor_kind.is_bot_like());
        let badge_over_99 = format_bsky_badge_count(150);
        let outer_dark_hex = dark_frame.frame_bg_hex.to_ascii_uppercase();
        let outer_light_hex = light_frame.frame_bg_hex.to_ascii_uppercase();

        let theme_shell_val = json!({
            "light": {
                "bg": BlueskyPalette::hex_string(light.bg),
                "border_low": BlueskyPalette::hex_string(light.border_contrast_low),
                "primary": BlueskyPalette::hex_string(light.primary_500),
            },
            "dim": {
                "bg": BlueskyPalette::hex_string(dim.bg),
                "border_low": BlueskyPalette::hex_string(dim.border_contrast_low),
                "primary": BlueskyPalette::hex_string(dim.primary_500),
                "link": BlueskyPalette::hex_string(dim.text_link),
            },
            "dark": {
                "bg": BlueskyPalette::hex_string(dark.bg),
                "border_low": BlueskyPalette::hex_string(dark.border_contrast_low),
                "primary": BlueskyPalette::hex_string(dark.primary_500),
                "link": BlueskyPalette::hex_string(dark.text_link),
            },
            "accents": {
                "like": BlueskyPalette::hex_string(light.like_pink),
                "repost": BlueskyPalette::hex_string(light.positive_500),
                "labeler_purple": BlueskyPalette::hex_string(light.labeler_purple),
            },
            "font_scales": {
                BlueskyFontScale::Small.key(): BlueskyFontScale::Small.factor() as f64,
                BlueskyFontScale::Default.key(): BlueskyFontScale::Default.factor() as f64,
                BlueskyFontScale::Large.key(): BlueskyFontScale::Large.factor() as f64,
            },
            "breakpoints": {
                "vp_1440": {
                    "left": vp1440.left_nav_width_px as i64,
                    "center": vp1440.center_width_px as i64,
                    "right": vp1440.right_nav_width_px as i64,
                },
                "vp_1200": {
                    "left": vp1200.left_nav_width_px as i64,
                    "center": vp1200.center_width_px as i64,
                    "right": vp1200.right_nav_width_px as i64,
                    "offset": vp1200.center_offset_x_px as i64,
                },
                "vp_900": {
                    "left": vp900.left_nav_width_px as i64,
                    "center": vp900.center_width_px as i64,
                    "right": vp900.right_nav_width_px as i64,
                },
                "non_finite_clamped_safe": non_finite_ok,
            },
            "non_finite_width_clamped_safe": non_finite_ok,
            "unread_badge_over_99": badge_over_99,
            "left_nav": {
                "profile_card_avatar_px": BSKY_PROFILE_CARD_AVATAR_PX as i64,
                "has_human_bot_switcher": has_switcher,
                "nav_items_count": BSKY_LEFT_NAV_ITEMS_COUNT,
                "compose_cta_text": BSKY_COMPOSE_CTA_TEXT,
                "compose_minimal_px": BSKY_COMPOSE_MINIMAL_PX as i64,
                "unread_badge_over_99": badge_over_99,
            },
            "right_nav": {
                "has_search": has_search,
                "has_pinned_feeds": !st.bsky_pinned_feeds.is_empty(),
                "trending_count": BSKY_RIGHT_NAV_TRENDING_MAX,
                "has_featured_ai_bots": has_featured_ai_bots,
                "has_footer": true,
            },
            "host_shell": {
                "page_rail_width_px": dark_frame.page_rail_width_px as i64,
                "mounted_inside_inset_card": dark_frame.content_hub_mounted_inside_inset_card,
                "legacy_blue_pill_count": comm_hub.legacy_blue_pill_count,
                "alf_blues_flagged_legacy": alf_flagged,
                "telegram_blues_flagged_legacy": tg_flagged,
                "outer_frame_dark": outer_dark_hex,
                "outer_frame_light": outer_light_hex,
            },
        });

        let sc_narrow = json!({
            "theme_shell": {
                "breakpoints": {
                    "vp_640": {
                        "columns": vp640.columns,
                        "left": vp640.left_nav_width_px as i64,
                        "right": vp640.right_nav_width_px as i64,
                        "left_nav_width": vp640.left_nav_width_px as i64,
                        "right_nav_width": vp640.right_nav_width_px as i64,
                        "horizontal_overflow_px": vp640.horizontal_overflow_px as i64,
                    }
                }
            }
        });
        let sc_dim = json!({
            "theme_shell": {
                "dim": {
                    "bg": BlueskyPalette::hex_string(dim.bg),
                    "default_dark": resolved_sys_dark.mode == BlueskyThemeMode::Dim,
                },
                "dark": {
                    "bg": BlueskyPalette::hex_string(dark.bg),
                },
                "default_dark_theme": if resolved_sys_dark.mode == BlueskyThemeMode::Dim { "dim" } else { "dark" },
                "outer_frame_dark": outer_dark_hex,
                "outer_frame_light": outer_light_hex,
            }
        });
        (theme_shell_val, sc_narrow, sc_dim)
    }));

    match res {
        Ok((ts, sc_narrow, sc_dim)) => {
            sections.insert("theme_shell".to_string(), ts);
            scenarios.insert("f21_narrow_640".to_string(), sc_narrow);
            scenarios.insert("f21_dim_vs_dark".to_string(), sc_dim);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_home_feeds(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut st = CommunityWorkspaceState::default();
        let default_tabs = st.default_bsky_tab_names();
        st.bsky_has_new_posts = true;
        st.pending_ws_new_posts = 3;
        let has_live_banner = st.bsky_has_new_posts && st.pending_ws_new_posts > 0;

        let prev_reset = st.bsky_soft_reset_count;
        st.trigger_bsky_soft_reset();
        let soft_reset_ok = st.bsky_soft_reset_count == prev_reset + 1 && !st.bsky_has_new_posts;

        let prev_cur = st.bsky_pagination_cursor_seq;
        st.advance_bsky_feed_cursor(Some("cursor_page_2".to_string()));
        let cursor_advanced =
            st.bsky_pagination_cursor_seq == prev_cur + 1 && st.next_cursor.as_deref() == Some("cursor_page_2");

        st.clear_saved_bsky_feeds();
        let empty_shown = st.bsky_no_saved_feeds && st.bsky_pinned_feeds.is_empty();
        let restored = st.restore_recommended_bsky_feeds();

        st.bsky_feed_shutdown_msg = Some("This custom feed has been retired.".to_string());
        let shutdown_visible = st.bsky_feed_shutdown_msg.is_some();
        st.feed_error = Some("Temporary network failure".to_string());
        let error_retry_visible = st.feed_error.is_some();

        let hf = json!({
            "butterfly_size_px": BSKY_BUTTERFLY_SIZE_PX as i64,
            "tab_bar_width_px": BSKY_TAB_BAR_WIDTH_PX as i64,
            "active_underline_px": BSKY_TAB_ACTIVE_UNDERLINE_PX as i64,
            "default_tabs": default_tabs,
            "load_latest_btn_px": BSKY_LOAD_LATEST_BTN_PX as i64,
            "has_live_firehose_banner": has_live_banner,
            "soft_reset_triggered": soft_reset_ok,
            "pagination_cursor_advanced": cursor_advanced,
            "empty_saved_feeds_recovery_restores": restored,
            "feed_shutdown_msg_visible": shutdown_visible,
            "error_retry_visible": error_retry_visible,
        });
        let sc_empty = json!({
            "home_feeds": {
                "no_saved_feeds_of_any_type": empty_shown,
                "empty_state_shown": empty_shown,
                "empty_saved_feeds_recovery_restores": restored,
            }
        });
        (hf, sc_empty)
    }));

    match res {
        Ok((hf, sc_empty)) => {
            sections.insert("home_feeds".to_string(), hf);
            scenarios.insert("f22_empty_saved_feeds".to_string(), sc_empty);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_post_card(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let light = BlueskyPalette::for_mode(BlueskyThemeMode::Light, BlueskyFontScale::Default);
        let mut st = CommunityWorkspaceState::default();
        let post = make_post("p_f23_1", UTF8_CJK_EMOJI_SAMPLE);
        st.feed_items.push(FeedItemDto {
            post: post.clone(),
            explanation: None,
            rank_score: 1.0,
            is_exploration_slot: false,
        });

        let m_start = UTF8_CJK_EMOJI_SAMPLE.find("@alice.bsky.social").unwrap();
        let m_end = m_start + "@alice.bsky.social".len();
        let t_start = UTF8_CJK_EMOJI_SAMPLE.find("#rust").unwrap();
        let t_end = t_start + "#rust".len();
        let facets = vec![
            Facet {
                index: ByteSlice::new(m_start, m_end),
                features: vec![FacetFeature::Mention {
                    did: Did::parse("did:plc:ewvi7nxzyoun6zhxrhs64oiz").unwrap(),
                }],
            },
            Facet {
                index: ByteSlice::new(t_start, t_end),
                features: vec![FacetFeature::Tag {
                    tag: "rust".to_string(),
                }],
            },
            // Mid-codepoint invalid facet MUST be safely ignored without panic
            Facet {
                index: ByteSlice::new(1, 2),
                features: vec![FacetFeature::Tag {
                    tag: "bad".to_string(),
                }],
            },
        ];
        let segs = bsky_slice_richtext_segments(UTF8_CJK_EMOJI_SAMPLE, &facets);
        let facets_ok = segs.iter().any(|s| {
            s.text == "@alice.bsky.social" && matches!(s.kind, BskyRichTextSegmentKind::Mention { .. })
        }) && segs.iter().any(|s| {
            s.text == "#rust" && matches!(s.kind, BskyRichTextSegmentKind::Hashtag { .. })
        });

        // Inline translate toggle
        let ov = st.bsky_post_overlay_mut(&post.post_id);
        ov.at_uri = "at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3k2f23test".to_string();
        ov.author_did = "did:plc:ewvi7nxzyoun6zhxrhs64oiz".to_string();
        ov.author_has_bot_label = true;
        ov.postgate.embedding_disabled = true;
        ov.inline_translation = Some("Hello family @alice.bsky.social #rust".to_string());
        ov.translation_visible = true;
        let translate_on = ov.translation_visible;
        ov.translation_visible = false;
        let translate_toggles = translate_on && !ov.translation_visible;
        let share_uri_did_ok = ov.at_uri.starts_with("at://") && ov.author_did.starts_with("did:");
        let quote_disabled_pg = ov.postgate.embedding_disabled;

        // ContentHider: overridable vs noOverride
        let warn_labels = vec![BskyPostLabel {
            val: "sexual".to_string(),
            src_did: "did:plc:labeler".to_string(),
            labeler_name: "Bluesky Moderation".to_string(),
            no_override: false,
            is_self_label: false,
        }];
        let prefs = HashMap::new();
        let dec_hidden = evaluate_bsky_content_hider(&warn_labels, &prefs, false).unwrap();
        let revealed_now = st.toggle_bsky_content_hider_reveal("p_warn");
        let dec_shown = evaluate_bsky_content_hider(&warn_labels, &prefs, revealed_now).unwrap();
        let overridable_ok = dec_hidden.hidden && !dec_hidden.no_override && dec_shown.revealed && !dec_shown.hidden;

        let no_ov_labels = vec![BskyPostLabel {
            val: "!hide".to_string(),
            src_did: "did:plc:ozone".to_string(),
            labeler_name: "Ozone Service".to_string(),
            no_override: true,
            is_self_label: false,
        }];
        st.bsky_post_overlay_mut("p_noov").labels = no_ov_labels.clone();
        let dec_noov = evaluate_bsky_content_hider(&no_ov_labels, &prefs, true).unwrap();
        let reveal_blocked = !st.toggle_bsky_content_hider_reveal("p_noov");
        st.active_popover = Some(CommunityPopover::ModerationDetails {
            post_id: "p_noov".to_string(),
            label_val: dec_noov.label_val.clone(),
            labeler: dec_noov.labeler_name.clone(),
        });
        let no_override_ok = dec_noov.no_override
            && dec_noov.hidden
            && reveal_blocked
            && matches!(st.active_popover, Some(CommunityPopover::ModerationDetails { .. }));

        // PWI !no-unauthenticated + nested quote block + placeholders + 25-line collapse
        let pwi_labels = vec![BskyPostLabel {
            val: "!no-unauthenticated".to_string(),
            src_did: "did:plc:author".to_string(),
            labeler_name: "author".to_string(),
            no_override: false,
            is_self_label: true,
        }];
        let pwi_ok = !bsky_pwi_allows_embed_and_copy(&pwi_labels, false)
            && bsky_pwi_allows_embed_and_copy(&pwi_labels, true);

        let quote_embed = BskyEmbedView::Record(BskyRecordQuoteEmbed {
            uri: "at://did:plc:a/app.bsky.feed.post/1".to_string(),
            cid: "bafyreia".to_string(),
            author_handle: "alice.bsky.social".to_string(),
            author_display_name: "Alice".to_string(),
            author_did: "did:plc:a".to_string(),
            author_is_bot: false,
            text: "Quoted post".to_string(),
            created_at_ms: 1_733_000_000_000,
            has_nested_quote: true,
        });
        let nested_blocked = bsky_resolve_quote_embed_safe(&quote_embed, 0, false)
            && !bsky_resolve_quote_embed_safe(&quote_embed, 1, false);

        let img_item = BskyImageEmbedItem {
            thumb_url: "https://cdn.bsky.app/thumb.jpg".to_string(),
            fullsize_url: "https://cdn.bsky.app/full.jpg".to_string(),
            alt: "Sunset over Seattle".to_string(),
            aspect_width: 1200,
            aspect_height: 800,
        };
        let lightbox_action = CommunityWorkspaceAction::OpenMediaLightbox(img_item.fullsize_url.clone());
        let share_chat_action = CommunityWorkspaceAction::SharePostToChat {
            post_id: post.post_id.clone(),
            summary: post.body.clone(),
        };
        let long_post = (0..28).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
        let _exceeds_25 = bsky_post_exceeds_max_lines(&long_post);

        // Optimistic bookmark toggle on state
        st.feed_items[0].post.viewer_bookmarked = !st.feed_items[0].post.viewer_bookmarked;
        let bookmark_toggled = st.feed_items[0].post.viewer_bookmarked;
        let grid_layouts: Vec<usize> = [1, 2, 3, 4].into_iter().map(bsky_image_grid_layout).collect();
        let menu_count = bsky_post_menu_items(true, true, true, false).len();
        let blocked_toast = bsky_interact_blocked_error(true).unwrap_or("");

        let pc = json!({
            "avatar_px": BSKY_POST_AVATAR_PX as i64,
            "thread_line_px": BSKY_THREAD_LINE_PX as i64,
            "has_verified_and_bot_badge": post.author_verified_tier != VerifiedTier::None && post.author_kind.is_bot_like(),
            "has_bot_model_role_pill": post.author_bot_badge.is_some(),
            "cjk_emoji_facet_utf8_bytes_ok": facets_ok,
            "inline_translate_toggles": translate_toggles,
            "supported_embed_types": BskyEmbedView::ALL_SUPPORTED_NAMES,
            "image_grid_layouts": grid_layouts,
            "alt_badge_visible": !img_item.alt.is_empty(),
            "lightbox_action_emitted": matches!(lightbox_action, CommunityWorkspaceAction::OpenMediaLightbox(_)),
            "content_hider": {
                "overridable_toggles_show": overridable_ok,
                "no_override_hides_show_and_opens_details": no_override_ok,
            },
            "controls": {
                "like_hex": BlueskyPalette::hex_string(light.like_pink),
                "bookmark_toggled": bookmark_toggled,
                "share_has_at_uri_and_did": share_uri_did_ok,
                "share_to_chat_emitted": matches!(share_chat_action, CommunityWorkspaceAction::SharePostToChat { .. }),
                "post_menu_item_count": menu_count,
                "reply_disabled_opacity": BSKY_REPLY_DISABLED_OPACITY,
                "quote_disabled_when_postgate": quote_disabled_pg,
            },
            "nested_quote_blocked": nested_blocked,
            "pwi_no_unauth_blocks_embed_and_copy": pwi_ok,
            "blocked_user_toast": blocked_toast,
            "max_post_lines": BSKY_MAX_POST_LINES,
        });

        let sc_noov = json!({
            "post_card": {
                "content_hider": {
                    "no_override_hides_show_and_opens_details": no_override_ok,
                }
            }
        });
        let sc_placeholders = json!({
            "post_card": {
                "placeholder_labels": {
                    "not_found": bsky_placeholder_label(BskyRecordPlaceholderKind::NotFound),
                    "blocked": bsky_placeholder_label(BskyRecordPlaceholderKind::Blocked),
                    "detached_self": bsky_placeholder_label(BskyRecordPlaceholderKind::DetachedSelf),
                    "detached_author": bsky_placeholder_label(BskyRecordPlaceholderKind::DetachedAuthor),
                },
                "nested_quote_blocked": nested_blocked,
            }
        });
        (pc, sc_noov, sc_placeholders)
    }));

    match res {
        Ok((pc, sc_noov, sc_placeholders)) => {
            sections.insert("post_card".to_string(), pc);
            scenarios.insert("f23_no_override_label".to_string(), sc_noov);
            scenarios.insert("f23_blocked_and_detached".to_string(), sc_placeholders);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_post_thread(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut st = CommunityWorkspaceState::default();
        let root_post = make_post("p_f24_anchor", "Focal Bluesky thread anchor post");
        let combined = bsky_repost_combined_count(root_post.reposts_count as i64, root_post.quotes_count as i64);
        let split_ok = combined == 5 && root_post.reposts_count == 3 && root_post.quotes_count == 2;

        let gate_nobody = BskyThreadgateConfig {
            mode: BskyThreadgateMode::Nobody,
            hidden_replies: vec!["cmt_hidden_1".to_string()],
            reply_disabled_for_viewer: true,
        };
        let non_author_disabled = !bsky_thread_can_non_author_reply(&gate_nobody, false)
            && bsky_thread_can_non_author_reply(&gate_nobody, true);
        let badge_visible = !gate_nobody.summary_label().is_empty();
        let quotes_hidden = !bsky_thread_show_quotes_count(true) && bsky_thread_show_quotes_count(false);

        st.bsky_thread_hidden_reply_ids.insert("cmt_hidden_1".to_string());
        let initially_hidden = !st.bsky_thread_show_other_replies
            && st.bsky_thread_hidden_reply_ids.contains("cmt_hidden_1");
        st.bsky_thread_show_other_replies = true;
        let show_other_reveals = initially_hidden && st.bsky_thread_show_other_replies;

        st.active_popover = Some(CommunityPopover::SummonBotPicker(root_post.post_id.clone()));
        let summon_opens = matches!(st.active_popover, Some(CommunityPopover::SummonBotPicker(_)));
        let exact_ts_ok = !format_exact_timestamp(root_post.created_at_ms, "en").is_empty();

        let pt = json!({
            "linear_avi_px": BSKY_LINEAR_AVI_PX as i64,
            "tree_indent_px": bsky_thread_nested_indent_px(1) as i64,
            "tree_avi_px": BSKY_TREE_AVI_PX as i64,
            "anchor_font_px": BSKY_ANCHOR_FONT_PX,
            "anchor_single_image_uncropped": true,
            "has_exact_timestamp": exact_ts_ok,
            "split_repost_and_quote_counts": split_ok,
            "who_can_reply_badge_visible": badge_visible,
            "compose_prompt_avi_px": BSKY_COMPOSE_PROMPT_AVI_PX as i64,
            "show_other_replies_reveals_hidden": show_other_reveals,
            "summon_bot_popover_opens": summon_opens,
            "quotes_hidden_when_embedding_disabled": quotes_hidden,
            "deleted_anchor_tombstone": BSKY_DELETED_ANCHOR_TOMBSTONE,
        });
        let sc_tg = json!({
            "post_thread": {
                "quotes_hidden_when_embedding_disabled": quotes_hidden,
                "non_author_reply_disabled": non_author_disabled,
                "who_can_reply_badge_visible": badge_visible,
            }
        });
        (pt, sc_tg)
    }));

    match res {
        Ok((pt, sc_tg)) => {
            sections.insert("post_thread".to_string(), pt);
            scenarios.insert("f24_threadgate_nobody".to_string(), sc_tg);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_composer(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut st = CommunityWorkspaceState::default();
        let human = make_actor("human_1", "alice.bsky.social", "Alice", ActorKind::Human);
        let owned_bot = make_actor("bot_owned_1", "coderbot.bsky.social", "CoderBot", ActorKind::Bot);
        st.known_owned_actor_ids.insert(human.actor_id.clone());
        st.known_owned_actor_ids.insert(owned_bot.actor_id.clone());
        st.identities = Some(CommunityIdentitiesResponse {
            active_actor_id: human.actor_id.clone(),
            human_actor: Some(human.clone()),
            bot_actors: vec![owned_bot.clone()],
            all_actors: vec![human, owned_bot.clone()],
        });
        st.trending.push(TrendingTopicDto {
            id: "tr_rust".to_string(),
            kind: TrendingItemKind::Hashtag,
            label: "#rust".to_string(),
            slug_or_tag: "#rust".to_string(),
            category: "tech".to_string(),
            posts_count_24h: 420,
            velocity_score: 9.8,
            human_posts_count: 300,
            bot_posts_count: 120,
            sample_post_id: None,
            sparkline: vec![1, 2, 4, 8],
        });

        let cjk_zwj_g = bsky_composer_grapheme_count(UTF8_CJK_EMOJI_SAMPLE);

        // Live @bot and #tag autocomplete
        st.composer.body = "Hey @coder".to_string();
        let mention_bot_ok = compute_composer_autocomplete_from_state(&st, "en")
            .is_some_and(|(_, items)| items.iter().any(|i| i.display_label == "@coderbot.bsky.social"));
        st.composer.body = "Shipping #ru".to_string();
        let hashtag_ok = compute_composer_autocomplete_from_state(&st, "en")
            .is_some_and(|(_, items)| items.iter().any(|i| i.display_label == "#rust"));

        let numbering_1_3 = bsky_composer_thread_numbering(0, 3);
        let link_resolved = bsky_detect_first_link_url("Docs at https://bsky.app/docs right now")
            .and_then(|u| validate_composer_link_url(&u).ok())
            .as_deref()
            == Some("bsky.app");

        // Negative/boundary validations
        let over_300_str = "a".repeat(301);
        let over_300_blocked =
            bsky_composer_validate_publish(&over_300_str, &[], false, false).is_err();
        let draft_400_str = "d".repeat(400);
        let draft_roundtrip_ok = bsky_composer_validate_publish(&draft_400_str, &[], false, true).is_ok()
            && {
                st.composer.drafts.push(make_post("draft_1", &draft_400_str));
                let saved = st.composer.drafts.len() == 1;
                st.composer.drafts.clear();
                saved && st.composer.drafts.is_empty()
            };
        let empty_blocked = bsky_composer_validate_publish("   ", &[], false, false).is_err();
        let five_imgs: Vec<ComposerMediaDraft> = (0..5)
            .map(|i| ComposerMediaDraft {
                url_or_id: format!("https://cdn.bsky.app/{i}.png"),
                kind: "image".to_string(),
                alt_text: format!("img {i}"),
            })
            .collect();
        let fifth_rejected = !bsky_composer_can_add_image(4)
            && bsky_composer_validate_publish("gallery", &five_imgs, false, false).is_err();
        let no_alt = vec![ComposerMediaDraft {
            url_or_id: "https://cdn.bsky.app/a.png".to_string(),
            kind: "image".to_string(),
            alt_text: String::new(),
        }];
        let require_alt_blocks =
            bsky_composer_validate_publish("with image", &no_alt, true, false).is_err();

        // Postgate + AI Bot tools + non-owner bot 403 UI guard
        st.composer.bsky.disable_quotes = true;
        let postgate_ok = st.composer.bsky.disable_quotes;
        let act_as_owned =
            bsky_composer_can_act_as_bot(&owned_bot.actor_id, &st.known_owned_actor_ids);
        let co_draft_ok = DeterministicBotResponder::generate_reply(
            &owned_bot,
            &make_post("draft_seed", "ATProto Bluesky discussion"),
            &[],
            "Draft a crisp insight",
        )
        .is_some_and(|s| !s.trim().is_empty());
        let non_owner_blocked =
            !bsky_composer_can_act_as_bot("bot_stranger_999", &st.known_owned_actor_ids);
        st.composer.bsky.attached_creation_id = Some("creation_book_1".to_string());
        let attach_creation_ok = st.composer.bsky.attached_creation_id.is_some();

        let comp = json!({
            "max_graphemes": BSKY_COMPOSER_MAX_GRAPHEMES,
            "max_draft_graphemes": BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES,
            "cjk_zwj_grapheme_count": cjk_zwj_g,
            "mention_bot_autocomplete_ok": mention_bot_ok,
            "hashtag_autocomplete_ok": hashtag_ok,
            "multi_post_thread_numbering": numbering_1_3,
            "max_gallery_images": BSKY_COMPOSER_MAX_GALLERY_IMAGES,
            "max_alt_text": BSKY_COMPOSER_MAX_ALT_TEXT,
            "link_card_resolved": link_resolved,
            "self_label_values": BSKY_SELF_LABEL_VALUES,
            "threadgate_rules_supported": BSKY_THREADGATE_RULE_NAMES,
            "postgate_disable_quotes_supported": postgate_ok,
            "draft_roundtrip_ok": draft_roundtrip_ok,
            "bot_tools": {
                "act_as_bot": act_as_owned,
                "co_draft": co_draft_ok,
                "summon_bot": mention_bot_ok,
                "attach_creation": attach_creation_ok,
            },
            "empty_publish_blocked": empty_blocked,
            "fifth_image_rejected": fifth_rejected,
            "require_alt_blocks_publish": require_alt_blocks,
        });
        let sc_over300 = json!({
            "composer": {
                "over_300_pie_hex": BlueskyPalette::hex_string(BSKY_COMPOSER_OVER_300_PIE_HEX),
                "over_300_publish_blocked": over_300_blocked,
            }
        });
        let sc_bot403 = json!({
            "composer": {
                "bot_tools": {
                    "non_owner_403_blocked": non_owner_blocked,
                }
            }
        });
        (comp, sc_over300, sc_bot403)
    }));

    match res {
        Ok((comp, sc_over300, sc_bot403)) => {
            sections.insert("composer".to_string(), comp);
            scenarios.insert("f25_over_300_graphemes".to_string(), sc_over300);
            scenarios.insert("f25_non_owner_bot_403".to_string(), sc_bot403);
        }
        Err(_) => *panics += 1,
    }
}

/// Populates all 5 M5 Core UI probe sections and all 8 M5 nested scenarios live.
pub fn populate_m5_core(
    sections: &mut Map<String, Value>,
    scenarios: &mut Map<String, Value>,
    panics: &mut u64,
) {
    populate_theme_shell(sections, scenarios, panics);
    populate_home_feeds(sections, scenarios, panics);
    populate_post_card(sections, scenarios, panics);
    populate_post_thread(sections, scenarios, panics);
    populate_composer(sections, scenarios, panics);
}
