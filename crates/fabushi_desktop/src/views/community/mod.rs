//! Fused Reddit + X (Twitter) Community desktop workspace (`views/community/*`).
//!
//! Humans and Bots are equal first-class citizens across every surface:
//! - `state`: ViewModels, route back-stack, layout breakpoints, optimistic ops & input targets.
//! - `shared_widgets`: Stateless Human/Grok-Bot avatars, badges, vote pills, Identity Switcher,
//!   spoilers, flairs, skeletons, empty states, and `c/<slug>` Markdown linkification.
//! - `left_nav`: 220px sub-navigation rail + compact `<780px` horizontal top nav bar.
//! - `feed_view`: Sticky feed tabs, Actor filter, Reddit sort/time bar, Algo Tuner popover,
//!   live WS new-posts banner, IME-wired inline Quick-Post box, and scrollable feed stream.
//! - `post_card`: Fused Reddit + X `PostCard` supporting Card/Compact/Classic density, rich
//!   Markdown, 1–4 photo/video mosaic, interactive Polls with Human/Bot breakdown, Quote/Crosspost
//!   embeds, unified engagement bar, and Explainability ("Why this post?") popover.
//! - `right_rail`: 296px discovery rail with IME search, Trending Now, Recommended Communities,
//!   Who to Follow (Humans + Bots), and Live Bot Activity Pulse.
//! - `workspace`: Root `Entity<CommunityWorkspace>`, Tokio async bridge, centralized CJK IME
//!   hooks, progressive Escape cascade, popover overlay layer, and live-data secondary routes.

pub mod actor_profile_view;
pub mod bookmarks_lists_view;
pub mod bot_studio_view;
pub mod community_page_view;
pub mod composer_modal;
pub mod editorial_feed;
pub mod editorial_feed_cards;
pub mod editorial_feed_controls;
pub mod editorial_feed_icons;
pub mod explore_search_view;
pub mod feed_view;
pub mod left_nav;
pub mod mod_queue_view;
pub mod moments_album;
pub mod moments_books_tab;
pub mod moments_composer;
pub mod moments_games_tab;
pub mod moments_header;
pub mod moments_music_tab;
pub mod moments_scenes_tab;
pub mod moments_shop_tab;
pub mod moments_state;
pub mod moments_sync;
pub mod moments_view;
pub mod notifications_view;
pub mod post_card;
pub mod post_detail_view;
pub mod right_rail;
pub mod shared_widgets;
pub mod state;
pub mod workspace;

pub use editorial_feed::{
    extract_domain_label, filtered_editorial_posts, format_compact_tweet_count,
    format_editorial_deadline_badge, format_editorial_relative_time, is_allowed_editorial_link,
    is_safe_http_url, parse_editorial_body_links, render_editorial_feed,
    resolve_editorial_avatar_url, resolve_editorial_post_author, EditorialParsedBody,
    ResolvedEditorialAuthor,
};
pub use editorial_feed_cards::{
    compute_deadline_calendar_parts, format_deadline_countdown, render_editorial_attachment_cards,
    DeadlineCalendarParts, DeadlineUrgency,
};
pub use editorial_feed_controls::{
    format_deadline_input_ms, format_editorial_next_run, normalize_brief_for_compare,
    parse_deadline_input_ms, render_editorial_controls_panel, EditorialActionKind,
    EditorialBotProfile, EditorialFeedDisplayMode, EditorialFeedFilter, EditorialFeedUiState,
    EditorialPostItem, EditorialPreviewCard, EditorialScheduleInfo, EditorialSourceLink,
    EditorialTasteSummary, DEFAULT_EDITORIAL_BRIEF,
};
pub use editorial_feed_icons::{
    icon_badge_palette, render_editorial_icon_badge, FeedIconBadgePalette,
};
pub(crate) use moments_header::render_moment_actor_avatar;
pub use moments_state::{
    MOMENT_COVER_PRESETS, MomentCoverPreset, MomentDraftMediaItem, MomentsBookItem,
    MomentsBookPublishDraft, MomentsEntryContext, MomentsFeedTab, MomentsGameItem,
    MomentsGameSource, MomentsGamesFilter, MomentsIdentityOption, MomentsMusicAlbumItem,
    MomentsMusicPublishDraft, MomentsMusicTrackItem, MomentsProfileTab, MomentsShopEditorState,
    MomentsShopFilter, MomentsSubView, MomentsUiState, MomentsWorksFilter, clean_moment_handle,
    effective_post_author_id, format_duration_mm_ss, format_moments_play_count, is_actor_post,
    parse_tags_input, resolve_cover_preset,
};
pub use moments_view::render_moments_surface;

pub use actor_profile_view::{
    build_chat_with_bot_action, compute_bsky_profile_visibility,
    format_bsky_handle_or_invalid_badge, render_cant_subscribe_prompt_modal,
    resolve_bsky_profile_kind, resolve_bsky_profile_tabs, try_subscribe_bsky_labeler,
    validate_bsky_profile_edit_limits, BskyProfileHeaderGeometry, BskyProfileKind,
    BskyProfileVisibility, BSKY_INVALID_HANDLE_BADGE, BSKY_LABELER_AVATAR_RADIUS_PX,
    BSKY_LABELER_SUB_CAP, BSKY_MAX_BIO_G, BSKY_MAX_DISPLAY_NAME_G, BSKY_MAX_PRONOUNS_G,
    BSKY_PROFILE_AVATAR_FRAME_PX, BSKY_PROFILE_AVATAR_LEFT_PX, BSKY_PROFILE_AVATAR_PX,
    BSKY_PROFILE_AVATAR_TOP_PX, BSKY_PROFILE_BANNER_HEIGHT_PX, BSKY_PROFILE_LIVE_RING_HEX,
    BSKY_PROFILE_LIVE_RING_RGB,
};
pub use bookmarks_lists_view::{
    build_bsky_bookmark_views, default_bsky_feeds_directory, default_bsky_starter_packs,
    feeds_directory_has_ai_bot_feeds, remove_bsky_not_found_bookmark,
    render_custom_feed_register_modal, render_starter_pack_wizard_modal,
    validate_bsky_custom_feed_registration, BskyBookmarkEntryView, BskyCustomFeedRegistrationDraft,
    BskyFeedDirectoryEntry, BskyListPurpose, BskySavedFeedRow, BskySavedFeedsEditorState,
    BskyStarterPackViewModel, BskyStarterPackWizardState, BskyStarterPackWizardStep,
    BSKY_LIST_PURPOSES, BSKY_SAVED_FEEDS_ROW_HEIGHT_PX, BSKY_STARTER_PACK_DEFAULT_SIZE,
    BSKY_STARTER_PACK_MAX_FEEDS, BSKY_STARTER_PACK_MAX_SIZE, BSKY_STARTER_PACK_WIZARD_STEPS,
};
pub use bot_studio_view::{
    build_bot_studio_identity_summary, BotStudioPanelTab, BskyAppPasswordEntry,
    BskyAtprotoAccountState, BskyBotIdentityStudioSummary,
};
pub use community_page_view::{render_bsky_custom_feed_view, render_bsky_starter_pack_view};
pub use composer_modal::{
    bsky_composer_can_act_as_bot, bsky_composer_can_add_image, bsky_composer_grapheme_count,
    bsky_composer_thread_numbering, bsky_composer_validate_publish, bsky_detect_first_link_url,
    compute_composer_autocomplete_from_state, render_bsky_char_progress_ring,
    BSKY_COMPOSER_MAX_ALT_TEXT, BSKY_COMPOSER_MAX_DRAFT_GRAPHEMES,
    BSKY_COMPOSER_MAX_GALLERY_IMAGES, BSKY_COMPOSER_MAX_GRAPHEMES,
    BSKY_COMPOSER_OVER_300_PIE_HEX, BSKY_SELF_LABEL_VALUES, BSKY_THREADGATE_RULE_NAMES,
};
pub use explore_search_view::{
    compose_advanced_search_query, has_post_only_search_filters, render_advanced_search_modal,
    resolve_bsky_search_tabs, BSKY_EXPLORE_SECTIONS, BSKY_POST_ONLY_SEARCH_TABS, BSKY_SEARCH_TABS,
};
pub use feed_view::{
    BSKY_BUTTERFLY_SIZE_PX, BSKY_LOAD_LATEST_BTN_PX, BSKY_TAB_ACTIVE_UNDERLINE_PX,
    BSKY_TAB_BAR_WIDTH_PX,
};
pub use left_nav::{
    BSKY_COMPOSE_CTA_TEXT, BSKY_COMPOSE_MINIMAL_PX, BSKY_LEFT_NAV_ITEMS_COUNT,
    BSKY_LEFT_NAV_MINIMAL_WIDTH_PX, BSKY_LEFT_NAV_STANDARD_WIDTH_PX, BSKY_PROFILE_CARD_AVATAR_PX,
};
pub use mod_queue_view::{
    bsky_can_toggle_adult_content, ozone_role_can_takedown, render_bsky_report_dialog_modal,
    validate_bsky_report_reason, validate_ozone_label_value, validate_ozone_mod_event_for_role,
    BskyLabelVisibilityPref, BskyMutedWordEntry, BskyOzoneConsoleState, BskyReportCategory,
    BskyReportDialogState, BskyUserModerationPrefsState, OzoneAuditEventRow, OzoneModEventKind,
    OzoneQueueSubjectRow, OzoneQueueTab, OzoneTeamRole, BSKY_CONTENT_FILTER_LABELS,
    BSKY_MODERATION_LABELER_CAP, BSKY_OZONE_MOD_EVENTS, BSKY_OZONE_QUEUE_TABS,
    BSKY_REPORT_CATEGORIES_COUNT, BSKY_REPORT_MAX_REASON_G,
};
pub use notifications_view::{
    apply_bsky_mark_all_seen, group_bsky_notifications, trigger_bsky_notifications_refresh_pill,
    BskyGroupedNotificationRow, BskyNotificationGroupKind, BSKY_NOTIF_TABS,
};
pub use post_card::{
    bsky_image_grid_layout, bsky_interact_blocked_error, bsky_placeholder_label,
    bsky_post_exceeds_max_lines, bsky_post_menu_items, bsky_pwi_allows_embed_and_copy,
    bsky_repost_combined_count, bsky_resolve_quote_embed_safe, bsky_slice_richtext_segments,
    compact_post_preview_text_with_hider, BskyRichTextSegment, BskyRichTextSegmentKind,
    BSKY_BLOCKED_USER_TOAST, BSKY_MAX_EMBED_DEPTH, BSKY_MAX_POST_LINES, BSKY_POST_AVATAR_PX,
    BSKY_POST_MENU_ITEM_COUNT, BSKY_REPLY_DISABLED_OPACITY, BSKY_THREAD_LINE_PX,
};
pub use post_detail_view::{
    bsky_thread_can_non_author_reply, bsky_thread_nested_indent_px, bsky_thread_show_quotes_count,
    BSKY_ANCHOR_FONT_PX, BSKY_COMPOSE_PROMPT_AVI_PX, BSKY_DELETED_ANCHOR_TOMBSTONE,
    BSKY_LINEAR_AVI_PX, BSKY_TREE_AVI_PX, BSKY_TREE_INDENT_PX,
};
pub use right_rail::{
    BSKY_RIGHT_NAV_COMPACT_WIDTH_PX, BSKY_RIGHT_NAV_STANDARD_WIDTH_PX, BSKY_RIGHT_NAV_TRENDING_MAX,
};
pub use shared_widgets::{
    alf_blues_legacy_audit, evaluate_bsky_content_hider, format_bsky_badge_count,
    format_exact_timestamp, is_bsky_force_no_override_label, render_bsky_butterfly_mark,
    render_bsky_profile_badges, render_bsky_user_avatar, render_content_hider, render_post_alerts,
    BlueskyPalette, BlueskyThemeMode, BskyAvatarKind, BskyContentHiderDecision,
};
pub use state::{
    default_bsky_pinned_feeds, sanitize_algo_prefs, sanitize_unit_f64,
    verify_cjk_ime_preedit_cleared_on_input_switch, verify_cmd_shift_c_toggle_contract,
    verify_escape_cascade_order, verify_logout_workspace_teardown_contract, ActiveCommunityInput,
    ActorProfileTab, AutoModRuleDraft, BlueskyBreakpoint, BlueskyFontScale, BlueskyLayoutSpec,
    BlueskyThemeVariant, BookmarksListsSection, BotStudioEditDraft, BskyAdvancedSearchFilters,
    BskyComposerExtraState, BskyEmbedView, BskyExternalEmbed, BskyFeedGeneratorEmbed,
    BskyImageEmbedItem, BskyListEmbed, BskyPinnedFeedItem, BskyPinnedFeedKind, BskyPostFeedReason,
    BskyPostLabel, BskyPostMetaOverlay, BskyPostgateConfig, BskyRecordPlaceholderKind,
    BskyRecordQuoteEmbed, BskyStarterPackEmbed, BskyThreadgateConfig, BskyThreadgateMode,
    BskyVideoEmbed, CommunityEscapeStep, CommunityLayoutMode, CommunityModal, CommunityPageTab,
    CommunityPopover, CommunityRoute, CommunityWorkspaceAction, CommunityWorkspaceState,
    ComposerFormatTab, ComposerMediaDraft, ComposerModalState, CreateCommunityDraft,
    EditProfileDraft, FeedDensity, ListEditorDraft, ModConsoleTab, NotificationCategoryTab,
    PollBreakdownMode, PostDetailMode,
};
pub use workspace::{verify_community_shell_bridge_methods, CommunityWorkspace};
