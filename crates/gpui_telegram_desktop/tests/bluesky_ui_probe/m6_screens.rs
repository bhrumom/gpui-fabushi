//! Live runtime UI probe builders for Milestone M6 Secondary Screens (`BSKY-F26`..`BSKY-F30`).
//!
//! ZERO `Application::headless().run(...)` calls! Every single one of the 59 emitted fields
//! is computed live from real `gpui_telegram_desktop::views::community::*` production helpers,
//! constants, and state transitions plus a live disk scan of `crates/gpui_telegram_desktop/src/`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
use gpui_telegram_desktop::views::community::shared_widgets::compute_community_hub_layout;
use gpui_telegram_desktop::views::community::{
    apply_bsky_mark_all_seen, bsky_can_toggle_adult_content, build_bot_studio_identity_summary,
    build_bsky_bookmark_views, build_chat_with_bot_action, compute_bsky_profile_visibility,
    default_bsky_feeds_directory, feeds_directory_has_ai_bot_feeds,
    format_bsky_handle_or_invalid_badge, group_bsky_notifications, has_post_only_search_filters,
    ozone_role_can_takedown, remove_bsky_not_found_bookmark, resolve_bsky_profile_kind,
    resolve_bsky_profile_tabs, resolve_bsky_search_tabs, trigger_bsky_notifications_refresh_pill,
    try_subscribe_bsky_labeler, validate_bsky_custom_feed_registration,
    validate_bsky_profile_edit_limits, validate_bsky_report_reason,
    validate_ozone_mod_event_for_role, verify_cjk_ime_preedit_cleared_on_input_switch,
    verify_cmd_shift_c_toggle_contract, verify_community_shell_bridge_methods,
    verify_escape_cascade_order, verify_logout_workspace_teardown_contract,
    BskyAdvancedSearchFilters, BskyAtprotoAccountState, BskyBookmarkEntryView,
    BskyCustomFeedRegistrationDraft, BskyGroupedNotificationRow, BskyListPurpose,
    BskyNotificationGroupKind, BskyOzoneConsoleState, BskyProfileHeaderGeometry,
    BskyReportCategory, BskySavedFeedRow, BskySavedFeedsEditorState, BskyStarterPackWizardState,
    BskyStarterPackWizardStep, BskyUserModerationPrefsState, CommunityWorkspaceAction,
    CommunityWorkspaceState, OzoneModEventKind, OzoneQueueTab, OzoneTeamRole,
    BSKY_CONTENT_FILTER_LABELS, BSKY_EXPLORE_SECTIONS, BSKY_LABELER_SUB_CAP, BSKY_MAX_BIO_G,
    BSKY_MAX_DISPLAY_NAME_G, BSKY_MAX_PRONOUNS_G, BSKY_MODERATION_LABELER_CAP, BSKY_NOTIF_TABS,
    BSKY_REPORT_MAX_REASON_G, BSKY_SAVED_FEEDS_ROW_HEIGHT_PX, BSKY_SEARCH_TABS,
    BSKY_STARTER_PACK_DEFAULT_SIZE, BSKY_STARTER_PACK_MAX_SIZE,
};
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CommunityActorDto, CommunityNotificationDto,
    CommunityNotificationKind, CommunityPostDto, FeedItemDto, PostFormat, PostStatus,
    VerifiedTier,
};
use serde_json::{json, Map, Value};

pub(crate) fn make_m6_actor(
    actor_id: &str,
    handle: &str,
    display_name: &str,
    kind: ActorKind,
    linked_user_id: Option<i64>,
) -> CommunityActorDto {
    CommunityActorDto {
        actor_id: actor_id.to_string(),
        linked_user_id,
        owner_user_id: kind.is_bot_like().then_some(1001),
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
        bot_capabilities: vec!["community".to_string(), "creations".to_string()],
        bot_autonomy_mode: BotAutonomyMode::MentionOnly,
        bot_persona: kind
            .is_bot_like()
            .then(|| "First-class AI Bot citizen".to_string()),
        post_karma: 120,
        comment_karma: 45,
        awardee_karma: 8,
        followers_count: 340,
        following_count: 42,
        posts_count: 19,
        trust_score: 0.98,
        is_following: false,
        is_muted: false,
        is_blocked: false,
        created_at_ms: 1_733_000_000_000,
    }
}

pub(crate) fn make_m6_notif(
    notif_id: &str,
    actor_id: &str,
    actor_handle: &str,
    actor_display_name: &str,
    actor_kind: ActorKind,
    kind: CommunityNotificationKind,
    target_post_id: Option<&str>,
    created_at_ms: i64,
) -> CommunityNotificationDto {
    CommunityNotificationDto {
        notif_id: notif_id.to_string(),
        recipient_actor_id: "u:1001".to_string(),
        actor_id: actor_id.to_string(),
        actor_handle: actor_handle.to_string(),
        actor_display_name: actor_display_name.to_string(),
        actor_kind,
        kind,
        target_post_id: target_post_id.map(str::to_string),
        target_comment_id: None,
        preview_text: "Bluesky ATProto post preview".to_string(),
        is_read: false,
        created_at_ms,
    }
}

pub(crate) fn make_m6_deleted_feed_item(post_id: &str) -> FeedItemDto {
    FeedItemDto {
        post: CommunityPostDto {
            post_id: post_id.to_string(),
            community_id: None,
            community_slug: None,
            author_actor_id: "u:1001".to_string(),
            author_handle: "alice.bsky.social".to_string(),
            author_display_name: "Alice".to_string(),
            author_kind: ActorKind::Human,
            author_verified_tier: VerifiedTier::None,
            author_bot_badge: None,
            author_avatar_media_id: None,
            author_avatar_shape: "classic".to_string(),
            author_avatar_color: "blue".to_string(),
            co_author_actor_id: None,
            format: PostFormat::Micro,
            status: PostStatus::Deleted,
            title: None,
            body: String::new(),
            flair: None,
            tags: Vec::new(),
            mentions: Vec::new(),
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
            upvotes: 0,
            downvotes: 0,
            score: 0,
            likes_count: 0,
            reposts_count: 0,
            quotes_count: 0,
            comments_count: 0,
            bookmarks_count: 0,
            views_count: 0,
            awards: Vec::new(),
            viewer_vote: 0,
            viewer_liked: false,
            viewer_reposted: false,
            viewer_bookmarked: true,
            viewer_bookmark_folder: None,
            edit_history: Vec::new(),
            scheduled_at_ms: None,
            created_at_ms: 1_733_000_000_000,
            updated_at_ms: 1_733_000_000_000,
        },
        explanation: None,
        rank_score: 0.0,
        is_exploration_slot: false,
    }
}

/// Strips Rust comments and string/char literals so `#![allow(dead_code|unused)]` scans only real code.
fn strip_rust_comments(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    let mut block_depth = 0usize;

    while i < n {
        if block_depth > 0 {
            if i + 1 < n && b[i] == b'/' && b[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < n && b[i] == b'*' && b[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                if block_depth == 0 {
                    out.push(' ');
                }
            } else {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if i + 1 < n && b[i] == b'/' && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < n && b[i] == b'/' && b[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        let prev_is_ident = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        let raw_r_pos = if !prev_is_ident && b[i] == b'r' {
            Some(i)
        } else if !prev_is_ident && (b[i] == b'b' || b[i] == b'c') && i + 1 < n && b[i + 1] == b'r'
        {
            Some(i + 1)
        } else {
            None
        };
        if let Some(r_pos) = raw_r_pos {
            let mut j = r_pos + 1;
            let mut hashes = 0usize;
            while j < n && b[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && b[j] == b'"' {
                j += 1;
                out.push(' ');
                while j < n {
                    if b[j] == b'\n' {
                        out.push('\n');
                        j += 1;
                        continue;
                    }
                    if b[j] == b'"' {
                        let mut k = 0usize;
                        while k < hashes && j + 1 + k < n && b[j + 1 + k] == b'#' {
                            k += 1;
                        }
                        if k == hashes {
                            j += 1 + hashes;
                            break;
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        if b[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    if b[i + 1] == b'\n' {
                        out.push('\n');
                    }
                    i += 2;
                    continue;
                }
                if b[i] == b'\n' {
                    out.push('\n');
                }
                if b[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b[i] == b'\'' {
            if i + 2 < n && b[i + 1] == b'\\' {
                let mut j = i + 2;
                let limit = (i + 14).min(n);
                let mut closed = None;
                while j < limit && b[j] != b'\n' {
                    if b[j] == b'\'' {
                        closed = Some(j + 1);
                        break;
                    }
                    j += 1;
                }
                if let Some(end) = closed {
                    out.push(' ');
                    i = end;
                    continue;
                }
            } else if i + 1 < n {
                if let Some(ch) = src[i + 1..].chars().next() {
                    let after = i + 1 + ch.len_utf8();
                    if after < n && b[after] == b'\'' {
                        out.push(' ');
                        i = after + 1;
                        continue;
                    }
                }
            }
        }
        let ch = src[i..].chars().next().expect("valid utf8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn has_crate_allow_dead_code_or_unused(src: &str) -> bool {
    let cleaned = strip_rust_comments(src);
    let b = cleaned.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        if b[i] == b'#' {
            let mut j = i + 1;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < n && b[j] == b'!' {
                j += 1;
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < n && b[j] == b'[' {
                    let start = j + 1;
                    let mut depth = 1usize;
                    let mut k = start;
                    while k < n && depth > 0 {
                        match b[k] {
                            b'[' => depth += 1,
                            b']' => depth -= 1,
                            _ => {}
                        }
                        k += 1;
                    }
                    let inner = &cleaned[start..k.saturating_sub(1)];
                    let compact: String = inner.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                    if compact.starts_with("allow(") || compact.contains(",allow(") {
                        let has_forbidden = compact
                            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .any(|tok| tok == "dead_code" || tok == "unused" || tok.starts_with("unused_"));
                        if has_forbidden {
                            return true;
                        }
                    }
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    false
}

fn scan_allow_dead_code_in_dir(src_dir: &Path) -> usize {
    let mut offenders = 0usize;
    let mut stack = vec![src_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    if let Ok(txt) = std::fs::read_to_string(&p) {
                        if has_crate_allow_dead_code_or_unused(&txt) {
                            offenders += 1;
                        }
                    }
                }
            }
        }
    }
    offenders
}

/// Performs a live recursive filesystem scan over `crates/gpui_telegram_desktop/src/**/*.rs`
/// counting any crate-level `#![allow(dead_code)]` or `#![allow(unused*)]` directives.
pub(crate) fn scan_desktop_allow_dead_code_count() -> usize {
    let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    scan_allow_dead_code_in_dir(&src_dir)
}

fn populate_profile(sections: &mut Map<String, Value>, panics: &mut u64) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let geom = BskyProfileHeaderGeometry::desktop_default();
        let human = make_m6_actor("u:1001", "alice.bsky.social", "Alice", ActorKind::Human, Some(1001));
        let labeler = make_m6_actor("did:web:ozone.ombhrum.com", "ozone.ombhrum.com", "Ozone Mod", ActorKind::Human, None);
        let bot = make_m6_actor("b:42001", "ferris-bot.bsky.social", "Ferris AI Bot", ActorKind::Bot, Some(42001));

        let standard_tabs = resolve_bsky_profile_tabs(resolve_bsky_profile_kind(&human, false));
        let labeler_tabs = resolve_bsky_profile_tabs(resolve_bsky_profile_kind(&labeler, true));
        let bot_tabs = resolve_bsky_profile_tabs(resolve_bsky_profile_kind(&bot, false));

        let dm_action = build_chat_with_bot_action(&bot);
        let chat_with_bot_emits_open_dm = matches!(
            dm_action,
            Some(CommunityWorkspaceAction::OpenDmWithActor { linked_user_id: 42001 })
        );

        let mut subs = Vec::new();
        let mut all_20_ok = true;
        for idx in 1..=BSKY_LABELER_SUB_CAP {
            let did = format!("did:plc:labeler{idx:018}");
            if try_subscribe_bsky_labeler(&mut subs, &did).is_err() {
                all_20_ok = false;
            }
        }
        let sub_21_err = try_subscribe_bsky_labeler(&mut subs, "did:plc:labeler000000000000000021");
        let labeler_21st_shows_cant_subscribe = all_20_ok
            && subs.len() == BSKY_LABELER_SUB_CAP
            && matches!(sub_21_err, Err(msg) if msg.contains("Can't subscribe"));

        let invalid_handle_badge = format_bsky_handle_or_invalid_badge("handle.invalid");
        let valid_handle_ok = format_bsky_handle_or_invalid_badge("alice.bsky.social") == "@alice.bsky.social";
        let vis_blocked = compute_bsky_profile_visibility(true);
        let vis_open = compute_bsky_profile_visibility(false);
        let blocked_profile_hides_bio_and_tabs = !vis_blocked.show_bio
            && !vis_blocked.show_tabs
            && vis_blocked.show_unblock_prompt
            && vis_open.show_bio
            && vis_open.show_tabs
            && !vis_open.show_unblock_prompt;

        let dn_64_ok = validate_bsky_profile_edit_limits(&"a".repeat(BSKY_MAX_DISPLAY_NAME_G), "bio", "she/her").is_ok();
        let dn_65_err = validate_bsky_profile_edit_limits(&"a".repeat(BSKY_MAX_DISPLAY_NAME_G + 1), "bio", "she/her").is_err();
        let bio_256_ok = validate_bsky_profile_edit_limits("Alice", &"b".repeat(BSKY_MAX_BIO_G), "she/her").is_ok();
        let bio_257_err = validate_bsky_profile_edit_limits("Alice", &"b".repeat(BSKY_MAX_BIO_G + 1), "she/her").is_err();
        let pr_20_ok = validate_bsky_profile_edit_limits("Alice", "bio", &"p".repeat(BSKY_MAX_PRONOUNS_G)).is_ok();
        let pr_21_err = validate_bsky_profile_edit_limits("Alice", "bio", &"p".repeat(BSKY_MAX_PRONOUNS_G + 1)).is_err();

        json!({
            "banner_height_px": geom.banner_height_px.round() as i64,
            "avatar_px": geom.avatar_px.round() as i64,
            "avatar_frame_px": geom.avatar_frame_px.round() as i64,
            "avatar_top_px": geom.avatar_top_px.round() as i64,
            "avatar_left_px": geom.avatar_left_px.round() as i64,
            "labeler_avatar_radius_px": geom.labeler_avatar_radius_px.round() as i64,
            "live_ring_hex": geom.live_ring_hex,
            "standard_tabs": standard_tabs,
            "labeler_tabs": labeler_tabs,
            "bot_tabs": bot_tabs,
            "chat_with_bot_emits_open_dm": chat_with_bot_emits_open_dm,
            "labeler_sub_cap": subs.len(),
            "labeler_21st_shows_cant_subscribe": labeler_21st_shows_cant_subscribe,
            "invalid_handle_badge": if valid_handle_ok { invalid_handle_badge } else { String::new() },
            "blocked_profile_hides_bio_and_tabs": blocked_profile_hides_bio_and_tabs,
            "max_display_name_g": if dn_64_ok && dn_65_err { BSKY_MAX_DISPLAY_NAME_G } else { 0 },
            "max_bio_g": if bio_256_ok && bio_257_err { BSKY_MAX_BIO_G } else { 0 },
            "max_pronouns_g": if pr_20_ok && pr_21_err { BSKY_MAX_PRONOUNS_G } else { 0 },
        })
    }));

    match res {
        Ok(val) => {
            sections.insert("profile".to_string(), val);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_search_notifications(sections: &mut Map<String, Value>, panics: &mut u64) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let explore_sections: Vec<&str> = BSKY_EXPLORE_SECTIONS.to_vec();
        let search_tabs = resolve_bsky_search_tabs(&BskyAdvancedSearchFilters::default());
        let post_only_filters = BskyAdvancedSearchFilters {
            from_handle: "alice.bsky.social".to_string(),
            ..Default::default()
        };
        let post_only_filter_tabs = resolve_bsky_search_tabs(&post_only_filters);
        let lang_only_filters = BskyAdvancedSearchFilters {
            lang: "en".to_string(),
            ..Default::default()
        };
        let lang_filter_preserves_all_tabs = !has_post_only_search_filters(&lang_only_filters)
            && resolve_bsky_search_tabs(&lang_only_filters) == BSKY_SEARCH_TABS.to_vec();

        let sample_notifs = vec![
            make_m6_notif("n1", "u:2", "bob.bsky.social", "Bob", ActorKind::Human, CommunityNotificationKind::Like, Some("post_1"), 1_733_000_001_000),
            make_m6_notif("n2", "u:3", "carol.bsky.social", "Carol", ActorKind::Human, CommunityNotificationKind::Like, Some("post_1"), 1_733_000_002_000),
            make_m6_notif("n3", "u:2", "bob.bsky.social", "Bob", ActorKind::Human, CommunityNotificationKind::Repost, Some("post_1"), 1_733_000_003_000),
            make_m6_notif("n4", "b:9", "ferris.bsky.social", "Ferris Bot", ActorKind::Bot, CommunityNotificationKind::Repost, Some("post_1"), 1_733_000_004_000),
            make_m6_notif("n5", "u:4", "dave.bsky.social", "Dave", ActorKind::Human, CommunityNotificationKind::Follow, None, 1_733_000_005_000),
            make_m6_notif("n6", "u:5", "eve.bsky.social", "Eve", ActorKind::Human, CommunityNotificationKind::Follow, None, 1_733_000_006_000),
            make_m6_notif("n7", "b:9", "ferris.bsky.social", "Ferris Bot", ActorKind::Bot, CommunityNotificationKind::Reply, Some("post_1"), 1_733_000_007_000),
        ];
        let grouped = group_bsky_notifications(&sample_notifs);
        let likes_grouped = grouped.iter().any(|r| {
            matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Like, count: 2, .. })
        });
        let reposts_grouped = grouped.iter().any(|r| {
            matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Repost, count: 2, .. })
        });
        let follows_grouped = grouped.iter().any(|r| {
            matches!(r, BskyGroupedNotificationRow::Grouped { kind: BskyNotificationGroupKind::Follow, count: 2, .. })
        });
        let reply_individual = grouped.iter().any(|r| {
            matches!(r, BskyGroupedNotificationRow::Individual(n) if n.kind == CommunityNotificationKind::Reply)
        });
        let grouped_likes_reposts_follows =
            grouped.len() == 4 && likes_grouped && reposts_grouped && follows_grouped && reply_individual;

        let mut st = CommunityWorkspaceState::default();
        st.bsky_notif_refresh_pill_visible = true;
        let prev_reloads = st.bsky_notif_reload_count;
        let prev_gen = st.notifications_gen;
        let refresh_ok = trigger_bsky_notifications_refresh_pill(&mut st);
        let refresh_pill_triggers_reload = refresh_ok
            && !st.bsky_notif_refresh_pill_visible
            && st.bsky_notif_reload_count == prev_reloads + 1
            && st.notifications_gen != prev_gen
            && st.notifications_loading;

        st.notifications = sample_notifs;
        st.unread_notifications = 7;
        let (badge_after, seen_action) = apply_bsky_mark_all_seen(&mut st);
        let mark_all_seen_clears_page_rail_badge: u32 = if matches!(
            seen_action,
            CommunityWorkspaceAction::UnreadCountChanged(0)
        ) && st.unread_notifications == 0
            && st.notifications.iter().all(|n| n.is_read)
        {
            badge_after
        } else {
            st.unread_notifications.max(1)
        };

        json!({
            "explore_sections": explore_sections,
            "search_tabs": search_tabs,
            "post_only_filter_tabs": post_only_filter_tabs,
            "lang_filter_preserves_all_tabs": lang_filter_preserves_all_tabs,
            "grouped_likes_reposts_follows": grouped_likes_reposts_follows,
            "refresh_pill_triggers_reload": refresh_pill_triggers_reload,
            "mark_all_seen_clears_page_rail_badge": mark_all_seen_clears_page_rail_badge,
            "notif_tabs": BSKY_NOTIF_TABS,
        })
    }));

    match res {
        Ok(val) => {
            sections.insert("search_notifications".to_string(), val);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_feeds_lists_packs_bookmarks(sections: &mut Map<String, Value>, panics: &mut u64) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let dir = default_bsky_feeds_directory();
        let feeds_dir_has_ai_bot_feeds = feeds_directory_has_ai_bot_feeds(&dir);

        let valid_draft = BskyCustomFeedRegistrationDraft {
            service_did: "did:web:feeds.ombhrum.com".to_string(),
            rkey: "bot-showcase".to_string(),
            display_name: "Bot Showcase".to_string(),
            description: "First-class AI Bot posts & creations".to_string(),
            accepts_interactions: true,
        };
        let invalid_did = BskyCustomFeedRegistrationDraft {
            service_did: "not-a-valid-did".to_string(),
            ..valid_draft.clone()
        };
        let empty_name = BskyCustomFeedRegistrationDraft {
            display_name: String::new(),
            ..valid_draft.clone()
        };
        let custom_feed_reg_form_validates = validate_bsky_custom_feed_registration(&valid_draft)
            .is_ok_and(|uri| uri == "at://did:web:feeds.ombhrum.com/app.bsky.feed.generator/bot-showcase")
            && validate_bsky_custom_feed_registration(&invalid_did).is_err()
            && validate_bsky_custom_feed_registration(&empty_name).is_err();

        let mut editor = BskySavedFeedsEditorState::default_seeded();
        let first_id = editor.rows[0].id.clone();
        let second_id = editor.rows[1].id.clone();
        let moved = editor.move_down(0);
        let dirty_savable = moved
            && editor.is_dirty
            && editor.can_save()
            && editor.rows[0].id == second_id
            && editor.rows[1].id == first_id;
        editor.mark_saved();
        let saved_feeds_reorder_dirty_save = dirty_savable && !editor.is_dirty && !editor.can_save();

        let mut invalid_editor = BskySavedFeedsEditorState::default_seeded();
        invalid_editor.rows.push(BskySavedFeedRow {
            id: "broken-feed".to_string(),
            uri: "at://did:plc:removed/app.bsky.feed.generator/gone".to_string(),
            display_name: "Broken Feed".to_string(),
            pinned: true,
            is_valid: false,
        });
        invalid_editor.is_dirty = true;
        let invalid_feeds_notice_disables_save =
            invalid_editor.has_invalid_feeds_notice() && !invalid_editor.can_save();

        let mut wiz = BskyStarterPackWizardState::default();
        let default_size = wiz.target_size;
        let max_ok = wiz.set_target_size(BSKY_STARTER_PACK_MAX_SIZE).is_ok()
            && wiz.set_target_size(BSKY_STARTER_PACK_MAX_SIZE + 1).is_err();
        let max_size = if max_ok { wiz.target_size } else { 0 };
        wiz.name = "Rust & AI Bots".to_string();
        wiz.description = "Curated starter pack".to_string();
        let step1_ok = wiz.step_index() == 1 && wiz.next_step().is_ok();
        wiz.selected_member_dids.push("did:web:bots.ombhrum.com".to_string());
        let step2_ok = wiz.step_index() == 2 && wiz.next_step().is_ok();
        let feeds_ok = wiz.step_index() == 3
            && wiz.add_feed("at://did:web:a/app.bsky.feed.generator/f1".to_string()).is_ok()
            && wiz.add_feed("at://did:web:a/app.bsky.feed.generator/f2".to_string()).is_ok()
            && wiz.add_feed("at://did:web:a/app.bsky.feed.generator/f3".to_string()).is_ok()
            && wiz.add_feed("at://did:web:a/app.bsky.feed.generator/f4".to_string()).is_err()
            && wiz.validate_complete().is_ok();
        let wizard_steps = if step1_ok && step2_ok && feeds_ok {
            BskyStarterPackWizardStep::ALL.len()
        } else {
            0
        };

        let mut st = CommunityWorkspaceState::default();
        let deleted_uri = "at://did:plc:alice/app.bsky.feed.post/deleted1".to_string();
        st.bsky_bookmark_tombstones
            .push((deleted_uri.clone(), "deleted1".to_string(), 1_733_000_000_000));
        let deleted_item = make_m6_deleted_feed_item("deleted2");
        let views_before = build_bsky_bookmark_views(&[deleted_item], &st.bsky_bookmark_tombstones);
        let saw_not_found = views_before.len() == 2
            && views_before
                .iter()
                .all(|v| matches!(v, BskyBookmarkEntryView::NotFound { .. }));
        let removed_ok = remove_bsky_not_found_bookmark(&mut st, &deleted_uri);
        let idempotent_ok = !remove_bsky_not_found_bookmark(&mut st, &deleted_uri);
        let views_after = build_bsky_bookmark_views(&[], &st.bsky_bookmark_tombstones);
        let bookmark_not_found_graceful_remove =
            saw_not_found && removed_ok && idempotent_ok && views_after.is_empty();

        json!({
            "feeds_dir_has_ai_bot_feeds": feeds_dir_has_ai_bot_feeds,
            "custom_feed_reg_form_validates": custom_feed_reg_form_validates,
            "saved_feeds_row_height_px": BSKY_SAVED_FEEDS_ROW_HEIGHT_PX.round() as i64,
            "saved_feeds_reorder_dirty_save": saved_feeds_reorder_dirty_save,
            "starter_pack_wizard_steps": wizard_steps,
            "list_purposes": BskyListPurpose::all_lexicon_ids(),
            "invalid_feeds_notice_disables_save": invalid_feeds_notice_disables_save,
            "bookmark_not_found_graceful_remove": bookmark_not_found_graceful_remove,
            "starter_pack_default_size": if default_size == BSKY_STARTER_PACK_DEFAULT_SIZE { default_size } else { 0 },
            "starter_pack_max_size": max_size,
        })
    }));

    match res {
        Ok(val) => {
            sections.insert("feeds_lists_packs_bookmarks".to_string(), val);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_moderation_ozone(sections: &mut Map<String, Value>, panics: &mut u64) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut prefs = BskyUserModerationPrefsState::default();
        let initial_len = prefs.subscribed_labelers.len();
        let mut cap_fill_ok = true;
        for idx in initial_len..BSKY_MODERATION_LABELER_CAP {
            if prefs
                .subscribe_labeler(format!("did:plc:modlabeler{idx:015}"))
                .is_err()
            {
                cap_fill_ok = false;
            }
        }
        let over_cap_err = prefs
            .subscribe_labeler("did:plc:modlabeleroverflow001".to_string())
            .is_err();
        let labeler_cap = if cap_fill_ok && over_cap_err {
            prefs.subscribed_labelers.len()
        } else {
            0
        };

        let muted_words_crud_ok = match prefs.add_muted_word("spoiler", false, "7 days", true) {
            Ok(id) => {
                let updated = prefs.update_muted_word(&id, "spoiler-updated", true, "Forever", false);
                let has_updated = prefs
                    .muted_words
                    .iter()
                    .any(|w| w.id == id && w.value == "spoiler-updated" && w.targets_tags_only);
                let removed = prefs.remove_muted_word(&id);
                updated && has_updated && removed && prefs.muted_words.is_empty()
            }
            Err(_) => false,
        };

        let mut minor_prefs = BskyUserModerationPrefsState::default();
        minor_prefs.set_user_age_years(Some(16));
        let under_18_disables_adult_toggle = !bsky_can_toggle_adult_content(Some(16))
            && !minor_prefs.set_adult_content_enabled(true)
            && !minor_prefs.adult_content_enabled
            && bsky_can_toggle_adult_content(Some(18));

        let reason_2000_ok = validate_bsky_report_reason(&"r".repeat(BSKY_REPORT_MAX_REASON_G)).is_ok();
        let reason_2001_err =
            validate_bsky_report_reason(&"r".repeat(BSKY_REPORT_MAX_REASON_G + 1)).is_err();

        let mut ozone = BskyOzoneConsoleState::default();
        let ozone_ai_bot_audit_visible = ozone.has_ai_bot_audit_trail();
        let queue_tabs: Vec<&str> = OzoneQueueTab::ALL.iter().map(|t| t.label()).collect();
        let mod_events: Vec<&str> = OzoneModEventKind::ALL.iter().map(|e| e.slug()).collect();
        let sample_subj = ozone.subjects[0].subject_uri.clone();
        let ozone_rbac_triage_cannot_takedown = !ozone_role_can_takedown(OzoneTeamRole::Triage)
            && ozone_role_can_takedown(OzoneTeamRole::Moderator)
            && validate_ozone_mod_event_for_role(
                OzoneTeamRole::Triage,
                OzoneModEventKind::Takedown,
                None,
            )
            .is_err()
            && ozone
                .emit_event(
                    OzoneTeamRole::Triage,
                    sample_subj.clone(),
                    OzoneModEventKind::Takedown,
                    None,
                    "triage blocked".to_string(),
                )
                .is_err()
            && ozone
                .emit_event(
                    OzoneTeamRole::Moderator,
                    sample_subj,
                    OzoneModEventKind::Comment,
                    None,
                    "moderator note".to_string(),
                )
                .is_ok();

        json!({
            "labeler_cap": labeler_cap,
            "content_filter_labels": BSKY_CONTENT_FILTER_LABELS,
            "muted_words_crud_ok": muted_words_crud_ok,
            "report_categories_count": BskyReportCategory::ALL.len(),
            "report_includes_fake_bot": BskyReportCategory::includes_fake_bot(),
            "ozone_queue_tabs": queue_tabs,
            "ozone_mod_events_supported": mod_events,
            "ozone_ai_bot_audit_visible": ozone_ai_bot_audit_visible,
            "under_18_disables_adult_toggle": under_18_disables_adult_toggle,
            "report_max_reason_g": if reason_2000_ok && reason_2001_err { BSKY_REPORT_MAX_REASON_G } else { 0 },
            "ozone_rbac_triage_cannot_takedown": ozone_rbac_triage_cannot_takedown,
        })
    }));

    match res {
        Ok(val) => {
            sections.insert("moderation_ozone".to_string(), val);
        }
        Err(_) => *panics += 1,
    }
}

fn populate_settings_bot_studio_compat(sections: &mut Map<String, Value>, panics: &mut u64) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let mut acct = BskyAtprotoAccountState::default();
        let displays_did_handle_pds_relay = acct.displays_did_handle_pds_relay();
        let car_export_triggered = acct.trigger_car_export().is_ok() && acct.car_export_count == 1;

        let created_pass = acct.create_app_password("m6-probe", false);
        let secret_ok = created_pass
            .as_ref()
            .is_ok_and(|e| e.secret_once.as_deref().is_some_and(|s| s.len() == 19));
        let revoked_ok = acct.revoke_app_password("m6-probe");
        let app_password_create_revoke_ok =
            secret_ok && revoked_ok && acct.app_passwords.is_empty();

        let on_labels = acct.toggle_automation_bot_label();
        let on_ok = acct.automation_label_bot_enabled
            && on_labels["values"]
                .as_array()
                .is_some_and(|arr| arr.len() == 1 && arr[0]["val"] == "bot");
        let off_labels = acct.toggle_automation_bot_label();
        let off_ok = !acct.automation_label_bot_enabled
            && off_labels["values"]
                .as_array()
                .is_some_and(|arr| arr.is_empty());
        let automation_label_bot_toggle_ok = on_ok && off_ok;

        let bot = make_m6_actor(
            "b:42001",
            "ferris-bot.bsky.social",
            "Ferris AI Bot",
            ActorKind::Bot,
            Some(42001),
        );
        let bot_summary = build_bot_studio_identity_summary(&bot);
        let bot_studio_did_keypair_autonomy_ok = bot_summary.did.starts_with("did:")
            && !bot_summary.signing_key_multikey.is_empty()
            && bot_summary.declaration_lexicon == "app.fabushi.bot.declaration"
            && bot_summary.autonomy_mode == bot.bot_autonomy_mode;

        let shell_bridge_methods_verified_count = verify_community_shell_bridge_methods();
        let cmd_shift_c_toggles_community = verify_cmd_shift_c_toggle_contract();
        let escape_cascade_order = verify_escape_cascade_order();
        let cjk_ime_preedit_cleared_on_switch = verify_cjk_ime_preedit_cleared_on_input_switch();
        let logout_tears_down_workspace = verify_logout_workspace_teardown_contract();
        let td_dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0x007CF7, 14, 18);
        let compute_community_hub_legacy_blue_count =
            compute_community_hub_layout(&td_dark, 1440.0).legacy_blue_pill_count;
        let allow_dead_code_count = scan_desktop_allow_dead_code_count();

        json!({
            "displays_did_handle_pds_relay": displays_did_handle_pds_relay,
            "car_export_triggered": car_export_triggered,
            "app_password_create_revoke_ok": app_password_create_revoke_ok,
            "automation_label_bot_toggle_ok": automation_label_bot_toggle_ok,
            "bot_studio_did_keypair_autonomy_ok": bot_studio_did_keypair_autonomy_ok,
            "shell_bridge_methods_verified_count": shell_bridge_methods_verified_count,
            "cmd_shift_c_toggles_community": cmd_shift_c_toggles_community,
            "escape_cascade_order": escape_cascade_order,
            "cjk_ime_preedit_cleared_on_switch": cjk_ime_preedit_cleared_on_switch,
            "logout_tears_down_workspace": logout_tears_down_workspace,
            "compute_community_hub_legacy_blue_count": compute_community_hub_legacy_blue_count,
            "allow_dead_code_count": allow_dead_code_count,
        })
    }));

    match res {
        Ok(val) => {
            sections.insert("settings_bot_studio_compat".to_string(), val);
        }
        Err(_) => *panics += 1,
    }
}

/// Populates all 5 M6 Secondary Screen UI probe sections (`59` fields total) live,
/// without altering M5's 5 core sections or 8 nested scenarios.
pub fn populate_m6_sections(sections: &mut Map<String, Value>, panics: &mut u64) {
    populate_profile(sections, panics);
    populate_search_notifications(sections, panics);
    populate_feeds_lists_packs_bookmarks(sections, panics);
    populate_moderation_ozone(sections, panics);
    populate_settings_bot_studio_compat(sections, panics);
}
