//! Comprehensive unit & state-machine tests verifying the Muse / Apple Messages UI refactor:
//! 1. Apple Messages / Muse dark & light bubble palette tokens,
//! 2. Top header decluttering (model picker & new-thread button removed from top header),
//! 3. Floating Side-Chats popover state, per-thread message isolation, auto-titling & chat-switch persistence,
//! 4. Inline Composer model selector & side-chat placeholder sync,
//! 5. Floating Assistant Profile Card route & decluttered 3-tab Bot Profile state,
//! 6. Right Sidebar New Tab (`+ 新标签页`), custom tabs (`Page` / `Terminal` / `Presentation`),
//!    Fullscreen View entry from New Tab, and 3-state Floating Bot Dock transitions.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use fabushi_remote_engine::terminal::pty_os::SpawnedPty;
use fabushi_ui_specs::contracts::avatar::BloubExpression;
use gpui::{App, AppContext, Application, Entity};
use fabushi_client::{ClientConfig, TelegramClient};
use fabushi_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette, TelegramAssetSource};
use fabushi_desktop::views::app_shell::openbot_shell_layout::{
    OpenBotShellFrameInput, compute_openbot_shell_frame_layout,
};
use fabushi_desktop::views::app_shell::shell_bot_fusion::{
    FullViewBotDockMode, OpenBotRightSidePanelState, PROFILE_CARD_COMPACT_HEIGHT_THRESHOLD_PX,
    PROFILE_CARD_DEFAULT_WIDTH_PX, PROFILE_CARD_EDGE_INSET_PX, PROFILE_CARD_MAX_HEIGHT_PX,
    PROFILE_CLOSE_ANIM_MS, PROFILE_COMPACT_AVATAR_PX, PROFILE_HEADER_AVATAR_PX,
    PROFILE_HEADER_AVATAR_TOP_Y, PROFILE_HERO_AVATAR_PX, PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD,
    PROFILE_OPEN_ANIM_MS, ProfileAvatarSnapshot, ProfileCardMotionPhase, ProfileCardMotionState,
    SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX,
    SidePanelWidthDragOutcome, THREE_COL_STAGE_MIN_WIDTH_PX, WorkspaceCustomTabKind,
    compute_profile_card_dimensions, resolve_local_interactive_shell, resolve_user_home_dir,
};
use fabushi_desktop::views::canonical_composer::CanonicalComposer;
use fabushi_desktop::views::chat_sidebar::OPENBOT_SIDEBAR_COMPACT_WIDTH;
use fabushi_desktop::views::context_inspector::{
    ContextInspector, ContextInspectorRenderRoute,
};
use fabushi_desktop::views::conversation_stage::{
    ConversationStage, DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};
use fabushi_desktop::views::drawer::bot_computer_inspector::{
    bot_profile_category_tab_label, compute_openbot_bot_settings_layout,
};
use fabushi_desktop::views::drawer::inspector_tabs::{
    OpenBotInspectorAction, OpenBotSettingsSubpage,
};
use fabushi_desktop::views::openbot::side_panel::{
    SETTINGS_PANEL_DEFAULT, SidePanelPaneKind,
};
use fabushi_desktop::views::remote_terminal_view::RemoteTerminalView;
use fabushi_desktop::views::shell::AppShell;
use fabushi_desktop::views::stage::stage_bars::{
    OpenBotHeaderProps, TopBarUiAction, compute_muse_side_chats_popover_top_y,
    compute_openbot_header_layout, format_muse_stage_name_pill_label,
    resolve_muse_stage_active_topic_label,
};
use fabushi_proto::miniapp_contracts::FabushiBotSummaryDto;
use tempfile::TempDir;

fn sample_text_msg(id: u64, out: bool, text: &str) -> MessageItemModel {
    MessageItemModel {
        id,
        sender_id: if out { 1 } else { 2 },
        sender_name: if out { "Me".into() } else { "Bot".into() },
        avatar_initials: if out { "ME".into() } else { "BO".into() },
        avatar_color: 0x0A84FF,
        direction: if out {
            MessageDirection::Outgoing
        } else {
            MessageDirection::Incoming
        },
        timestamp: "12:00".into(),
        delivery_status: DeliveryStatus::Sent,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Text {
            text: text.to_string(),
            is_edited: false,
        },
        bot_keyboard: None,
        is_pinned: false,
    }
}

#[test]
fn muse_apple_messages_bubble_palette_tokens() {
    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    assert_eq!(dark.msg_out_bg, 0x0A84FF);
    assert_eq!(dark.msg_out_fg, 0xFFFFFF);
    assert_eq!(dark.msg_in_bg, 0x242426);

    let light = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Day, 0, 15, 16);
    assert_eq!(light.msg_out_bg, 0x007AFF);
    assert_eq!(light.msg_out_fg, 0xFFFFFF);
    assert_eq!(light.msg_in_bg, 0xE9E9EB);
}

#[test]
fn header_removes_model_picker_and_new_thread_button() {
    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let threads = vec![("thread-1".to_string(), "旁聊 #1".to_string())];
    let props = OpenBotHeaderProps {
        chat_id: Some(101),
        title: "Muse Bot",
        subtitle: "online",
        initials: "MB",
        avatar_url: None,
        active_fabushi_bot: None,
        is_bot_chat: true,
        is_group_chat: false,
        group_member_tiles: None,
        group_member_briefs: &[],
        bot_activity_state: "idle",
        active_thread_id: None,
        thread_tabs: &threads,
        thread_tab_menu_id: None,
        active_model_label: "gpt-5.4",
        active_thinking_effort: "high",
        model_picker_open: false,
        pinned_count: 0,
        pinned_popover_open: false,
        search_open: false,
        more_menu_open: false,
        side_panel_open: false,
        right_panel_slot_open: false,
        external_hosted: true,
        available_width_px: 840.0,
        is_isolated_lock: false,
        is_archived: false,
        provider_connected: true,
        pending_model_badge: None,
        reduced_motion: false,
        window_glass: false,
        sidebar_closed: false,
        topbar_controls_right_edge_px: 0.0,
        message_ttl_seconds: 0,
    };
    let layout = compute_openbot_header_layout(&props, &dark);
    assert!(
        !layout.model_picker_visible,
        "model selector must live in composer, not top header"
    );
    assert!(
        !layout.new_thread_btn_visible,
        "new thread creation must live in floating side-chats popover"
    );
}

#[test]
fn side_chats_isolation_auto_titling_and_chat_switch_persistence() {
    let mut stage = ConversationStage::new();
    stage.set_chat(10, "Muse Bot", "online", "MB", 0x0A84FF);
    stage.add_message(sample_text_msg(1, true, "Main chat hello"));
    stage.add_message(sample_text_msg(2, false, "Main chat reply"));
    assert_eq!(stage.messages.len(), 2);
    assert!(stage.active_thread_id.is_none());

    // Create a new side chat ("旁聊 #1") -> isolates transcript from Main Chat
    stage.append_and_focus_thread_tab("旁聊 #1");
    let side_tid = stage.active_thread_id.clone().expect("active side chat id");
    assert_eq!(stage.thread_tabs.len(), 1);
    assert_eq!(stage.messages.len(), 0, "new side chat should start clean");

    // Sending first outgoing message inside side chat auto-titles it
    stage.add_message(sample_text_msg(100, true, "帮我规划东京五日游"));
    assert_eq!(stage.messages.len(), 1);
    assert_eq!(stage.active_thread_label(), Some("帮我规划东京五日游"));

    // Switching back to Main Chat restores Main Chat messages cleanly
    stage.select_thread_with_messages(None);
    assert!(stage.active_thread_id.is_none());
    assert_eq!(stage.messages.len(), 2);

    // Switching back to the side chat restores side chat messages
    stage.select_thread_with_messages(Some(side_tid.clone()));
    assert_eq!(stage.messages.len(), 1);

    // Switching to another peer chat and back preserves per-chat side chats
    stage.set_chat(20, "Other Bot", "online", "OB", 0x34C759);
    assert!(stage.thread_tabs.is_empty());
    assert!(stage.active_thread_id.is_none());

    stage.set_chat(10, "Muse Bot", "online", "MB", 0x0A84FF);
    assert_eq!(stage.thread_tabs.len(), 1);
    assert_eq!(stage.thread_tabs[0].1, "帮我规划东京五日游");

    // Deleting the side chat returns cleanly to Main Chat
    let removed = stage.remove_thread_tab(&side_tid);
    assert_eq!(
        removed.as_ref().map(|(_, l)| l.as_str()),
        Some("帮我规划东京五日游")
    );
    assert!(stage.thread_tabs.is_empty());
    assert!(stage.active_thread_id.is_none());
}

#[test]
fn lazy_draft_side_chat_only_materializes_on_first_outgoing_message() {
    let mut stage = ConversationStage::new();
    stage.set_chat(10, "Muse Bot", "online", "MB", 0x0A84FF);
    stage.add_message(sample_text_msg(1, true, "Main chat hello"));
    stage.add_message(sample_text_msg(2, false, "Main chat reply"));
    assert_eq!(stage.messages.len(), 2);

    // Clicking `+` opens a blank draft canvas WITHOUT creating a side-chat entry yet
    stage.begin_draft_side_chat();
    assert!(stage.draft_side_chat);
    assert!(stage.active_thread_id.is_none());
    assert!(
        stage.thread_tabs.is_empty(),
        "clicking + must NOT prematurely create a side chat tab"
    );
    assert!(
        stage.messages.is_empty(),
        "draft side chat must open a clean blank canvas"
    );

    // Incoming background message while in blank draft routes safely to Main Chat without polluting draft
    stage.add_message(sample_text_msg(3, false, "Background main reply"));
    assert!(stage.draft_side_chat);
    assert!(stage.messages.is_empty());
    assert!(stage.thread_tabs.is_empty());
    assert_eq!(stage.chat_histories.get(&10).map(Vec::len), Some(3));

    // Switching back to Main Chat without sending leaves ZERO empty side-chat entries
    stage.select_thread_with_messages(None);
    assert!(!stage.draft_side_chat);
    assert!(stage.thread_tabs.is_empty());
    assert_eq!(stage.messages.len(), 3);

    // Opening draft again and sending first outgoing message materializes & auto-titles the side chat
    stage.begin_draft_side_chat();
    assert!(stage.draft_side_chat);
    assert!(stage.thread_tabs.is_empty());

    stage.add_message(sample_text_msg(101, true, "重构实时终端模块"));
    assert!(!stage.draft_side_chat);
    assert_eq!(stage.thread_tabs.len(), 1);
    assert!(stage.active_thread_id.is_some());
    assert_eq!(stage.active_thread_label(), Some("重构实时终端模块"));
    assert_eq!(stage.messages.len(), 1);

    // Main Chat history remains intact with its 3 messages
    stage.select_thread_with_messages(None);
    assert_eq!(stage.messages.len(), 3);
}

#[test]
fn composer_inline_model_selector_and_side_chat_placeholder_sync() {
    let mut composer = CanonicalComposer::new();
    assert!(!composer.model_selector_visible);
    assert!(!composer.take_toggle_model_picker());
    assert!(!composer.take_open_ai_providers_settings());

    composer.sync_model_selector(true, "openai/gpt-5.4", "high", true, false);
    assert!(composer.model_selector_visible);
    assert_eq!(composer.active_model_label, "openai/gpt-5.4");
    assert_eq!(composer.active_thinking_effort, "high");
    assert!(composer.provider_connected);
    assert!(!composer.model_picker_open);

    composer.pending_toggle_model_picker = true;
    assert!(composer.take_toggle_model_picker());
    assert!(!composer.take_toggle_model_picker());

    composer.pending_open_ai_providers_settings = true;
    assert!(composer.take_open_ai_providers_settings());
    assert!(!composer.take_open_ai_providers_settings());

    composer.set_side_chat_placeholder(Some("  项目排期  ".to_string()));
    assert_eq!(
        composer.side_chat_title_placeholder.as_deref(),
        Some("项目排期")
    );
    composer.set_side_chat_placeholder(Some("   ".to_string()));
    assert!(composer.side_chat_title_placeholder.is_none());
}

#[test]
fn floating_profile_card_route_and_decluttered_tabs_reset() {
    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let mut insp = ContextInspector::new();
    insp.profile.is_bot = true;
    insp.profile.name = "Muse".to_string();
    insp.profile.username = "@muse_bot".to_string();
    insp.is_open = true;
    insp.floating_card_mode = true;
    insp.embedded_in_side_panel = false;

    assert_eq!(
        insp.resolve_context_inspector_render_route(),
        ContextInspectorRenderRoute::OpenBotBotSettingsRoot
    );
    let layout = compute_openbot_bot_settings_layout(&insp, &dark);
    assert!(layout.mounted);
    assert_eq!(layout.host, "floating_profile_card");

    insp.bot_profile_card_tab = 2;
    insp.bot_identity_editing = true;
    insp.close();
    assert!(!insp.is_open);
    assert!(!insp.floating_card_mode);
    assert!(!insp.bot_identity_editing);

    insp.bot_profile_card_tab = 1;
    insp.clear_peer_facts();
    assert_eq!(insp.bot_profile_card_tab, 0);
}

#[test]
fn right_sidebar_new_tab_custom_tabs_and_fullscreen_three_state_bot_dock() {
    let mut sp = OpenBotRightSidePanelState::default();
    assert!(!sp.state.open);

    // Opening right sidebar lands on New Tab ("+ 新标签页")
    sp.open_new_tab_page();
    assert!(sp.state.open);
    assert!(sp.is_on_new_tab());
    assert!(!sp.state.maximized);

    // Entering full view directly from New Tab works & starts with bottom-right bot avatar (MinimizedIcon)
    sp.enter_full_view();
    assert!(sp.state.maximized);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);

    // 3-state Floating Bot Dock cycle: MinimizedIcon -> ComposerBar -> ExpandedChat -> MinimizedIcon
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ComposerBar);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::ComposerBar);
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat);
    assert_eq!(
        sp.full_view_bot_dock_mode,
        FullViewBotDockMode::ExpandedChat
    );
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::MinimizedIcon);
    assert_eq!(
        sp.full_view_bot_dock_mode,
        FullViewBotDockMode::MinimizedIcon
    );

    // Launch custom Page, Terminal, and Presentation tabs — entering full view on each starts with MinimizedIcon
    let page_id = sp.open_custom_tab(WorkspaceCustomTabKind::Page, true, "/tmp".into());
    assert!(!sp.is_on_new_tab());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(page_id.as_str()));
    sp.enter_full_view();
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);

    let term_id = sp.open_custom_tab(WorkspaceCustomTabKind::Terminal, true, "/tmp".into());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(term_id.as_str()));
    sp.enter_full_view();
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);

    let deck_id = sp.open_custom_tab(WorkspaceCustomTabKind::Presentation, true, "/tmp".into());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(deck_id.as_str()));
    assert_eq!(sp.active_custom_tab().unwrap().slides.len(), 2);
    sp.enter_full_view();
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);

    // Opening built-in panes (Browser, Feed, Files, Tasks, MiniApps, Plugins, Settings) and entering full view
    // starts in MinimizedIcon across EVERY tab type.
    for pane in [
        SidePanelPaneKind::Browser,
        SidePanelPaneKind::Feed,
        SidePanelPaneKind::Files,
        SidePanelPaneKind::Tasks,
        SidePanelPaneKind::MiniApps,
        SidePanelPaneKind::Plugins,
        SidePanelPaneKind::Settings,
    ] {
        sp.open_pane(pane);
        sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ComposerBar);
        sp.enter_full_view();
        assert_eq!(
            sp.full_view_bot_dock_mode,
            FullViewBotDockMode::MinimizedIcon,
            "entering full view on {pane:?} must show bottom-right bot avatar"
        );
    }

    // Re-select Browser and verify closing Browser falls back cleanly through remaining panes/custom tabs
    sp.open_pane(SidePanelPaneKind::Browser);
    assert_eq!(sp.active_top_tab, Some(SidePanelPaneKind::Browser));
    assert!(sp.active_custom_tab_id.is_none());
    assert_eq!(sp.custom_tabs.len(), 3);

    for pane in [
        SidePanelPaneKind::Browser,
        SidePanelPaneKind::Feed,
        SidePanelPaneKind::Files,
        SidePanelPaneKind::Tasks,
        SidePanelPaneKind::MiniApps,
        SidePanelPaneKind::Plugins,
        SidePanelPaneKind::Settings,
    ] {
        assert!(sp.close_tab(pane));
    }
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(deck_id.as_str()));
    assert!(sp.close_custom_tab(&deck_id));
    assert!(sp.close_custom_tab(&term_id));
    assert!(sp.close_custom_tab(&page_id));
    assert!(sp.is_on_new_tab());

    // Exiting full view resets maximized & dock mode cleanly while keeping Split View open
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat);
    sp.exit_full_view();
    assert!(sp.state.open, "exiting full view must restore split view");
    assert!(!sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);
}

#[test]
fn fullview_minimized_bot_avatar_has_no_dark_circle_backdrop() {
    let src = include_str!("../src/views/app_shell/shell_bot_fusion.rs");
    let start = src
        .find(".id(\"fullview-bot-dock-minimized-icon\")")
        .expect("fullview-bot-dock-minimized-icon element must exist");
    let end = src[start..]
        .find(".child(fab_avatar)")
        .expect("fullview-bot-dock-minimized-icon must render fab_avatar");
    let block = &src[start..start + end];

    assert!(
        !block.contains(".bg("),
        "minimized floating bot avatar must not paint a circular background disc: {block}"
    );
    assert!(
        !block.contains(".rounded_full()"),
        "minimized floating bot avatar must not wrap the plush silhouette in a rounded_full frame: {block}"
    );
    assert!(
        !block.contains(".border_1()"),
        "minimized floating bot avatar must not paint a circular border ring: {block}"
    );
    assert!(
        !block.contains(".shadow("),
        "minimized floating bot avatar must not paint a circular box-shadow halo: {block}"
    );
    assert!(
        block.contains(".occlude()"),
        "minimized floating bot avatar must still occlude pointer events over the browser surface"
    );
}

#[test]
fn fullscreen_miniapp_and_browser_wkwebview_tabs_wire_native_bot_dock_overlay_and_occlusion() {
    use fabushi_desktop::components::bots::bot_dock_overlay::{
        BotDockOverlayVisibilityInput, should_show_native_bot_dock_overlay,
    };

    // Policy guarantees native overlay activates for live macOS WKWebView tabs in fullscreen MinimizedIcon
    let live_miniapp = BotDockOverlayVisibilityInput {
        is_macos_live: true,
        is_authenticated: true,
        in_chats_panel: true,
        side_panel_open: true,
        maximized: true,
        full_view_showing_bot: false,
        dock_mode: FullViewBotDockMode::MinimizedIcon,
        active_surface_is_live_wkwebview: true,
        occluded_by_shell: false,
    };
    assert!(should_show_native_bot_dock_overlay(live_miniapp));

    // Verify MiniApp tab occlusion for ExpandedChat and ComposerBar bottom clearance are wired
    let overlays_src = include_str!("../src/views/app_shell/shell_overlays_render.rs");
    assert!(
        overlays_src.contains("full_view_expanded_chat"),
        "docked side-panel MiniApp tabs must occlude behind fullscreen ExpandedChat"
    );
    let fusion_src = include_str!("../src/views/app_shell/shell_bot_fusion.rs");
    assert!(
        fusion_src.contains("reserve_miniapp_bottom_composer"),
        "fullscreen MiniApp WKWebView must reserve bottom clearance when ComposerBar is open"
    );
    assert!(
        fusion_src.contains("sync_native_full_view_bot_dock_overlay"),
        "fullscreen MinimizedIcon must sync the topmost native macOS bot avatar overlay over live WKWebView tabs"
    );
}

#[test]
fn ai_composer_uses_two_tier_card_while_human_idle_stays_compact_pill() {
    use fabushi_desktop::views::composer::composer_ui::{
        OPENBOT_COMPOSER_COMPACT_HEIGHT_PX, OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT_PX,
        OPENBOT_COMPOSER_TWO_TIER_MIN_HEIGHT_PX, compute_composer_toolbar_layout,
    };

    // Plain human / group single-line idle chat stays compact 48px pill
    let human_idle = compute_composer_toolbar_layout(false, false, true);
    assert!(!human_idle.uses_two_tier_card);
    assert!(!human_idle.model_selector_in_toolbar_row);
    assert!(!human_idle.bot_menu_inline_in_toolbar);
    assert!((human_idle.card_min_height_px - OPENBOT_COMPOSER_COMPACT_HEIGHT_PX).abs() < f32::EPSILON);

    // AI bot chat promotes to unified two-tier card so text input spans 100% width
    let bot_idle = compute_composer_toolbar_layout(true, false, true);
    assert!(bot_idle.uses_two_tier_card);
    assert!(bot_idle.text_input_full_width);
    assert!(bot_idle.model_selector_in_toolbar_row);
    assert!(bot_idle.bot_menu_inline_in_toolbar);
    assert!(
        (bot_idle.card_min_height_px - OPENBOT_COMPOSER_TWO_TIER_MIN_HEIGHT_PX).abs()
            < f32::EPSILON
    );

    // Multi-line expanded chat keeps two-tier card with expanded min height
    let expanded = compute_composer_toolbar_layout(true, true, true);
    assert!(expanded.uses_two_tier_card);
    assert!(
        (expanded.card_min_height_px - OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT_PX).abs()
            < f32::EPSILON
    );

    // Verify composer_ui mounts model selector in bottom #cmp-toolbar-row with shrink-safe bounds
    let cmp_src = include_str!("../src/views/composer/composer_ui.rs");
    assert!(
        cmp_src.contains(".id(\"cmp-toolbar-row\")"),
        "two-tier AI composer must mount controls inside #cmp-toolbar-row"
    );
    let pill_idx = cmp_src
        .find(".id(\"cmp-model-picker-btn\")")
        .expect("cmp-model-picker-btn must exist");
    let pill_block = &cmp_src[pill_idx..(pill_idx + 520).min(cmp_src.len())];
    assert!(
        pill_block.contains(".min_w(px(0.0))") && pill_block.contains(".flex_shrink()"),
        "model selector chip must allow responsive shrinking on narrow split viewports"
    );

    // Verify popover anchors left-aligned within the centered 760px composer column
    let bars_src = include_str!("../src/views/stage/stage_bars.rs");
    let pop_idx = bars_src
        .find(".id(\"openbot-model-picker-anchor-strip\")")
        .expect("openbot-model-picker-anchor-strip must exist");
    let pop_block = &bars_src[pop_idx..(pop_idx + 900).min(bars_src.len())];
    assert!(
        pop_block.contains(".max_w(px(760.0))") && pop_block.contains(".justify_start()"),
        "model picker popover must anchor directly above the bottom-left composer model chip"
    );
}

#[test]
fn all_apple_messages_reveal_hover_time_dock_and_voice_populates_timestamp() {
    use fabushi_desktop::views::stage::stage_bubble::{
        BubbleGroupLayout, compute_openbot_bubble_layout,
    };

    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let grp = BubbleGroupLayout {
        attached_to_prev: false,
        attached_to_next: false,
        show_sender_name: false,
        show_bottom_avatar: false,
        show_tail: false,
        reserve_avatar_column: false,
    };
    let msg = sample_text_msg(1, false, "Bot reply");
    let snap = compute_openbot_bubble_layout(&msg, grp, true, false, &dark, "zh-CN");
    assert!((snap.time_opacity_rest - 0.0).abs() < f32::EPSILON);
    assert!((snap.time_opacity_hover - 1.0).abs() < f32::EPSILON);

    let bubble_src = include_str!("../src/views/stage/stage_bubble.rs");
    assert!(
        bubble_src.contains("message-hover-dock-") && bubble_src.contains("message-hover-time-"),
        "stage_bubble must render unified hover dock with message-hover-time- for all Apple bubbles"
    );

    let rtc_src = include_str!("../src/views/app_shell/shell_calls_rtc.rs");
    let voice_idx = rtc_src
        .find("MessageContent::Voice {")
        .expect("voice optimistic message builder must exist");
    let voice_header = &rtc_src[voice_idx.saturating_sub(420)..voice_idx];
    assert!(
        !voice_header.contains("timestamp: String::new()"),
        "optimistic voice messages must populate authoritative timestamp instead of empty string"
    );
}

#[test]
fn bot_identity_edit_modal_name_pill_has_full_width_centered_input_and_ime_anchor() {
    let src = include_str!("../src/views/app_shell/shell_overlays_render.rs");
    let start = src
        .find(".id(\"dot-bot-edit-name-pill\")")
        .expect("dot-bot-edit-name-pill must exist");
    let end = src[start..]
        .find(".id(\"dot-bot-edit-title-input\")")
        .expect("dot-bot-edit-title-input must follow name pill");
    let block = &src[start..start + end];

    assert!(
        block.contains(".w_full()") && block.contains(".flex_1()") && block.contains(".min_w(px(0.0))"),
        "bot name pill inner wrapper must set w_full/flex_1/min_w(0) so SingleLineInputElement never collapses to 0px width: {block}"
    );
    assert!(
        block.contains("render_unified_centered_single_line_input("),
        "bot name pill must use render_unified_centered_single_line_input so the bot name displays centered at headline size: {block}"
    );
    assert!(
        block.contains("ImeAnchorKey::InspectorBot"),
        "bot name pill must use ImeAnchorKey::InspectorBot for accurate CJK IME candidate anchoring: {block}"
    );
}

#[test]
fn bot_identity_edit_modal_occludes_miniapp_and_browser_native_webviews() {
    let overlays_src = include_str!("../src/views/app_shell/shell_overlays_render.rs");
    let ctx_start = overlays_src
        .find("pub fn build_native_occlusion_context(")
        .expect("build_native_occlusion_context must exist");
    let ctx_end = overlays_src[ctx_start..]
        .find("pub fn has_miniapp_top_modal(")
        .expect("has_miniapp_top_modal must follow build_native_occlusion_context");
    let ctx_fn = &overlays_src[ctx_start..ctx_start + ctx_end];
    assert!(
        ctx_fn.contains("self.is_bot_identity_edit_modal_active(cx)"),
        "build_native_occlusion_context must include is_bot_identity_edit_modal_active so native Mini App WKWebViews yield cleanly behind the modal"
    );

    let render_start = overlays_src
        .find("pub fn render_miniapp_overlays_with_layout(")
        .expect("render_miniapp_overlays_with_layout must exist");
    let render_end = overlays_src[render_start..]
        .find("// 3. Legacy ModalSheet")
        .expect("render_miniapp_overlays_with_layout must sync docked and floating tabs");
    let miniapp_sync_block = &overlays_src[render_start..render_start + render_end];
    assert!(
        miniapp_sync_block.contains("wcx.notify()"),
        "render_miniapp_overlays_with_layout must notify child BotAttachWebView entities on occlusion transitions so freeze-frames paint immediately and live WKWebViews restore on close"
    );

    let ime_src = include_str!("../src/views/app_shell/shell_input_ime.rs");
    let browser_occ_start = ime_src
        .find("pub fn has_browser_visual_occlusion_overlay(")
        .expect("has_browser_visual_occlusion_overlay must exist");
    let browser_occ_end = ime_src[browser_occ_start..]
        .find("pub fn has_browser_shell_blocker(")
        .expect("has_browser_shell_blocker must follow");
    let browser_occ_fn = &ime_src[browser_occ_start..browser_occ_start + browser_occ_end];
    assert!(
        browser_occ_fn.contains("self.is_bot_identity_edit_modal_active(cx)"),
        "has_browser_visual_occlusion_overlay must include is_bot_identity_edit_modal_active so Browser WKWebViews hide behind the modal"
    );

    let shell_src = include_str!("../src/views/shell.rs");
    let blocking_start = shell_src
        .find("pub fn has_blocking_overlay(")
        .expect("has_blocking_overlay must exist");
    let blocking_end = shell_src[blocking_start..]
        .find("pub fn is_chat_visible_for_toast(")
        .expect("is_chat_visible_for_toast must follow");
    let blocking_fn = &shell_src[blocking_start..blocking_start + blocking_end];
    assert!(
        blocking_fn.contains("self.is_bot_identity_edit_modal_active(cx)"),
        "has_blocking_overlay must include is_bot_identity_edit_modal_active"
    );
}

#[test]
fn bot_identity_edit_modal_bounds_fit_full_content_and_clamp_responsively() {
    use fabushi_desktop::views::AppShell;

    // Standard desktop windows give >= 680px so all 3 shape rows, 2 expression rows,
    // 2 color swatch rows, and the Save footer fit cleanly with zero cut-off.
    let (w_desk, h_desk) = AppShell::compute_bot_identity_modal_max_bounds(1440.0, 900.0);
    assert_eq!(w_desk, 444.0);
    assert_eq!(h_desk, 720.0);

    let (w_laptop, h_laptop) = AppShell::compute_bot_identity_modal_max_bounds(1280.0, 800.0);
    assert_eq!(w_laptop, 444.0);
    assert_eq!(h_laptop, 720.0);

    // Compact windows clamp strictly within viewport margins.
    let (w_small, h_small) = AppShell::compute_bot_identity_modal_max_bounds(420.0, 600.0);
    assert_eq!(w_small, 388.0);
    assert_eq!(h_small, 560.0);

    // Invalid/zero viewport sizes fall back safely.
    let (w_zero, h_zero) = AppShell::compute_bot_identity_modal_max_bounds(0.0, f32::NAN);
    assert_eq!(w_zero, 444.0);
    assert_eq!(h_zero, 720.0);
}

#[test]
fn centered_single_line_input_layout_centers_bot_name_and_scrolls_overflow() {
    use fabushi_desktop::components::ui::{
        compute_empty_single_line_positions, compute_single_line_horizontal_layout,
    };

    // Short CJK bot name centers cleanly inside 236px pill inner width.
    let (origin_x, scroll_x) =
        compute_single_line_horizontal_layout(100.0, 236.0, 116.0, true, true);
    assert!((origin_x - 160.0).abs() < 0.01);
    assert!((scroll_x - 0.0).abs() < 0.01);

    // Long bot name tail-scrolls when focused so typed characters remain visible.
    let (overflow_x, overflow_scroll) =
        compute_single_line_horizontal_layout(100.0, 236.0, 280.0, true, true);
    assert!((overflow_scroll - 47.0).abs() < 0.01);
    assert!((overflow_x - 53.0).abs() < 0.01);

    // Empty focused pill centers caret + placeholder together.
    let (caret_x, ph_x) = compute_empty_single_line_positions(100.0, 236.0, 96.0, true, true);
    assert!((caret_x - 168.25).abs() < 0.01);
    assert!((ph_x - 171.75).abs() < 0.01);
}

#[test]
fn side_chats_popover_geometry_respects_hud_and_uses_non_occluding_card_inside_hover_zone() {
    use gpui::{Bounds, Pixels, Point, Size, px};
    use fabushi_desktop::views::stage::stage_bars::{
        compute_muse_side_chats_popover_top_y_with_hud, resolve_muse_side_chats_popover_top_y,
    };

    // Session HUD sits above the scrolling transcript, so HUD-aware fallback shifts down >= 30px
    // and never drops the popover card on top of the bot name pill.
    let without_hud = compute_muse_side_chats_popover_top_y_with_hud(true, false, false, false, false);
    let with_hud = compute_muse_side_chats_popover_top_y_with_hud(true, false, false, false, true);
    assert!(
        with_hud >= without_hud + 30.0,
        "HUD-aware fallback must shift down by at least 30px (without={without_hud}, with={with_hud})"
    );

    // Measured trigger pill bounds take precedence: hover-zone top aligns flush with pill bottom
    // (zero gap to drop hover, zero overlap on the pill to cause flicker).
    let stage_bounds = Bounds::<Pixels>::new(Point::new(px(100.0), px(40.0)), Size::new(px(800.0), px(700.0)));
    let transcript_bounds = Bounds::<Pixels>::new(Point::new(px(100.0), px(72.0)), Size::new(px(800.0), px(668.0)));
    let trigger_bounds = Bounds::<Pixels>::new(Point::new(px(440.0), px(136.0)), Size::new(px(120.0), px(24.0)));
    let resolved_measured = resolve_muse_side_chats_popover_top_y(
        Some(stage_bounds),
        Some(transcript_bounds),
        Some(trigger_bounds),
        true,
        false,
        false,
        false,
        true,
    );
    let expected_pill_bottom_rel = 136.0 + 24.0 - 40.0;
    assert!(
        (resolved_measured - expected_pill_bottom_rel).abs() < 0.01,
        "measured top_y must equal pill_bottom - stage_top ({expected_pill_bottom_rel}), got {resolved_measured}"
    );

    // Without trigger bounds, transcript bounds offset is still honored accurately.
    let resolved_from_transcript = resolve_muse_side_chats_popover_top_y(
        Some(stage_bounds),
        Some(transcript_bounds),
        None,
        true,
        false,
        false,
        false,
        true,
    );
    assert!(
        resolved_from_transcript >= without_hud + 32.0 - 0.01,
        "transcript-offset top_y must include the 32px HUD strip (got {resolved_from_transcript})"
    );

    // GPUI 0.2.2 HitboxBehavior::BlockMouse (`.occlude()`) halts reverse hit-testing BEFORE reaching
    // parent elements. Therefore the outer hover wrapper MUST own `.occlude()` + `.on_hover(...)`,
    // and the inner popover card MUST NOT call `.occlude()`, otherwise moving the mouse from the
    // name pill onto the popover card immediately triggers Hover(false) and closes/flickers the menu.
    let stage_bars_src = include_str!("../src/views/stage/stage_bars.rs");
    let fn_start = stage_bars_src
        .find("pub fn render_side_chats_popover<V: 'static>")
        .expect("render_side_chats_popover must exist");
    let fn_end = stage_bars_src[fn_start..]
        .find("/// Pure layout descriptor")
        .or_else(|| stage_bars_src[fn_start..].find("pub struct "))
        .unwrap_or(stage_bars_src.len() - fn_start);
    let popover_fn = &stage_bars_src[fn_start..fn_start + fn_end];
    let hz_idx = popover_fn
        .find("\"muse-side-chats-popover-hover-zone\"")
        .expect("hover zone id must exist");
    let card_section = &popover_fn[..hz_idx];
    let hover_zone_section = &popover_fn[hz_idx..];
    let card_code_has_occlude = card_section
        .lines()
        .any(|line| !line.trim_start().starts_with("//") && line.contains(".occlude()"));
    assert!(
        !card_code_has_occlude,
        "inner #muse-side-chats-popover card must NOT call .occlude() (blocks parent hover-zone hitbox in GPUI 0.2.2)"
    );
    assert!(
        hover_zone_section
            .lines()
            .any(|line| !line.trim_start().starts_with("//") && line.contains(".occlude()")),
        "outer #muse-side-chats-popover-hover-zone must call .occlude() on the same element as .on_hover()"
    );
    assert!(
        hover_zone_section.contains(".on_hover("),
        "outer #muse-side-chats-popover-hover-zone must own .on_hover()"
    );

    // Same GPUI .occlude() hitbox invariant on the Session HUD execution-location popover.
    let hud_src = include_str!("../src/views/stage/session_hud.rs");
    let hud_fn_start = hud_src
        .find("pub fn render_execution_location_popover<V: 'static>")
        .expect("render_execution_location_popover must exist");
    let hud_fn = &hud_src[hud_fn_start..];
    let hud_hz_idx = hud_fn
        .find("\"hud-execution-popover-hover-zone\"")
        .expect("hud-execution-popover-hover-zone must exist");
    assert!(
        !hud_fn[..hud_hz_idx]
            .lines()
            .any(|line| !line.trim_start().starts_with("//") && line.contains(".occlude()")),
        "inner hud-execution-popover card must NOT call .occlude()"
    );
    assert!(
        hud_fn[hud_hz_idx..]
            .lines()
            .any(|line| !line.trim_start().starts_with("//") && line.contains(".occlude()")),
        "outer hud-execution-popover-hover-zone must call .occlude() alongside .on_hover()"
    );
}

#[test]
fn side_chat_restores_active_thread_on_reenter_and_strictly_isolates_from_main_chat() {
    use fabushi_desktop::views::app_shell::shell_bot_browser::{
        extract_thread_id_from_local_session_id, local_fabushi_session_id,
    };
    use fabushi_desktop::views::app_shell::shell_truth::apply_authoritative_chat_history_with_locals;

    // 1. Canonical Hermes session IDs strictly separate Main Chat vs each Side Chat.
    let main_sid = local_fabushi_session_id(42, 777_000, None);
    let side_sid = local_fabushi_session_id(42, 777_000, Some("thread-1"));
    assert_eq!(main_sid, "local_chat_42_bot_777000");
    assert_eq!(side_sid, "local_chat_42_bot_777000_thread_thread-1");
    assert_eq!(extract_thread_id_from_local_session_id(&main_sid), None);
    assert_eq!(
        extract_thread_id_from_local_session_id(&side_sid).as_deref(),
        Some("thread-1")
    );

    // 2. Enter bot chat `x运营` with an existing Main Chat message (e.g. error card).
    let mut stage = ConversationStage::new();
    stage.set_chat(42, "x运营", "online", "X", 0x0A84FF);
    stage.add_message(sample_text_msg(1, false, "主聊天历史消息"));
    assert_eq!(stage.messages.len(), 1);
    assert!(stage.is_viewing_main_chat(42));

    // 3. Create a draft Side Chat (`+`), send first message -> materializes & auto-titles.
    stage.begin_draft_side_chat();
    stage.add_message(sample_text_msg(100, true, "你可以操控电脑吗"));
    let tid = stage
        .active_thread_id
        .clone()
        .expect("draft side chat must materialize");
    assert_eq!(stage.active_thread_label(), Some("你可以操控电脑吗"));
    assert!(stage.is_viewing_thread(42, Some(&tid)));
    assert!(!stage.is_viewing_main_chat(42));

    // Bot streams & finalizes reply strictly into this Side Chat.
    stage.upsert_streaming_bot_message_in_thread(
        42,
        Some(&tid),
        101,
        777_000,
        "x运营",
        "X",
        0x0A84FF,
        "12:01",
        "可以，我可以操控".to_string(),
    );
    stage.finalize_streaming_bot_message_in_thread(
        42,
        Some(&tid),
        101,
        777_000,
        "x运营",
        "X",
        0x0A84FF,
        "12:01",
        "可以，我可以操控你的电脑。".to_string(),
    );
    stage.add_message(sample_text_msg(102, true, "你打开微信帮回复高的消息"));

    // Main Chat must still have ONLY message 1; Side Chat must have ONLY [100, 101, 102].
    assert_eq!(
        stage
            .chat_histories
            .get(&42)
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![1]
    );
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![100, 101, 102]
    );

    // 4. Re-calling set_chat for the SAME chat (e.g. dialog list refresh) must NOT overwrite
    //    the open Side Chat with Main Chat history!
    stage.set_chat(42, "x运营", "online", "X", 0x0A84FF);
    assert_eq!(stage.active_thread_id.as_deref(), Some(tid.as_str()));
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![100, 101, 102]
    );

    // 5. Switching to another chat and re-entering `x运营` must restore the last active Side Chat
    //    (NOT dump the user back into Main Chat!).
    stage.set_chat(99, "其他联系人", "online", "O", 0x34C759);
    assert!(stage.active_thread_id.is_none());
    stage.set_chat(42, "x运营", "online", "X", 0x0A84FF);
    assert_eq!(stage.active_thread_id.as_deref(), Some(tid.as_str()));
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![100, 101, 102]
    );

    // 6. While viewing Side Chat, an authoritative Main Chat history fetch (including a tagged
    //    side-chat server message ID 555) must update ONLY Main Chat and filter out 555.
    stage
        .side_chat_server_msg_owners
        .insert((42, 555), tid.clone());
    apply_authoritative_chat_history_with_locals(
        &mut stage,
        42,
        vec![
            sample_text_msg(1, false, "主聊天历史消息"),
            sample_text_msg(2, false, "主聊天新消息"),
            sample_text_msg(555, true, "归属旁聊的服务端消息"),
        ],
        &std::collections::HashSet::new(),
        &[],
    );
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![100, 101, 102],
        "Main Chat history fetch must never overwrite open Side Chat"
    );
    assert_eq!(
        stage
            .chat_histories
            .get(&42)
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![1, 2],
        "Main Chat history must exclude side-chat-owned server message IDs"
    );

    // 7. Switching to Main Chat shows ONLY [1, 2]; meanwhile a background reply & error card
    //    targeting the Side Chat must NOT bleed into Main Chat!
    stage.select_thread_with_messages(None);
    assert!(stage.is_viewing_main_chat(42));
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    stage.finalize_streaming_bot_message_in_thread(
        42,
        Some(&tid),
        103,
        777_000,
        "x运营",
        "X",
        0x0A84FF,
        "12:02",
        "已在旁聊后台完成微信回复。".to_string(),
    );
    stage.insert_local_message_in_thread(
        42,
        Some(&tid),
        sample_text_msg(900_000_000_123, false, "旁聊局部错误卡片"),
    );
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![1, 2],
        "background Side Chat replies/errors must never bleed into visible Main Chat"
    );

    // Clicking back into Side Chat displays the complete Side Chat timeline [100, 101, 102, 103, 900_000_000_123].
    stage.select_thread_with_messages(Some(tid.clone()));
    assert_eq!(
        stage.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![100, 101, 102, 103, 900_000_000_123]
    );

    // 8. Regression guard: Side Panel Threads pane in shell_bot_fusion.rs must use
    //    `select_thread_with_messages` rather than mutating `st.active_thread_id =` directly.
    let fusion_src = include_str!("../src/views/app_shell/shell_bot_fusion.rs");
    let sp_main_idx = fusion_src
        .find("\"openbot-sp-thread-main\"")
        .expect("openbot-sp-thread-main must exist");
    let sp_del_idx = fusion_src[sp_main_idx..]
        .find("\"openbot-sp-thread-delete\"")
        .expect("openbot-sp-thread-delete must exist");
    let sp_threads_slice = &fusion_src[sp_main_idx..sp_main_idx + sp_del_idx];
    assert!(
        !sp_threads_slice.contains("st.active_thread_id ="),
        "Side Panel Threads pane must never assign st.active_thread_id directly without swapping messages"
    );
    assert!(
        sp_threads_slice.contains("st.select_thread_with_messages(None)")
            && sp_threads_slice.contains("st.select_thread_with_messages(Some("),
        "Side Panel Threads pane must use st.select_thread_with_messages for both Main Chat and Side Chats"
    );
}

#[test]
fn update_restart_active_side_chat_never_clobbered_by_refresh_chats_or_set_chat() {
    use fabushi_client::cache::{
        LocalStore, PersistedSideChatMessage, PersistedSideChatThread,
    };
    use fabushi_desktop::views::app_shell::shell_bot_browser::hydrate_persisted_side_chats_from_store;

    let dir = tempfile::tempdir().expect("tempdir");
    let store = LocalStore::open_with_dir(dir.path()).expect("open sqlite store");

    let user_prompt = sample_text_msg(
        1_733_555_000_501,
        true,
        "去排查为什么小程序会加载出错、会崩溃的问题",
    );
    let bot_reply = sample_text_msg(
        1_733_555_000_502,
        false,
        "我查到了小程序崩溃原因：入口脚本在冷启动时读取未初始化配置。",
    );

    store.replace_side_chat_threads(
        42,
        vec![PersistedSideChatThread {
            chat_id: 42,
            thread_id: "thread-1".to_string(),
            title: "下载金光明最胜王经全速循环发送".to_string(),
            sort_order: 0,
            is_active: true,
            created_at_ms: 1000,
            updated_at_ms: 2000,
        }],
    );
    store.replace_side_chat_messages(
        42,
        "thread-1",
        vec![
            PersistedSideChatMessage {
                chat_id: 42,
                thread_id: "thread-1".to_string(),
                msg_id: user_prompt.id,
                sort_seq: 0,
                created_at_ms: 1001,
                updated_at_ms: 1001,
                payload_json: serde_json::to_string(&user_prompt).expect("serialize user prompt"),
            },
            PersistedSideChatMessage {
                chat_id: 42,
                thread_id: "thread-1".to_string(),
                msg_id: bot_reply.id,
                sort_seq: 1,
                created_at_ms: 1002,
                updated_at_ms: 1002,
                payload_json: serde_json::to_string(&bot_reply).expect("serialize bot reply"),
            },
        ],
    );
    store.flush_and_checkpoint();
    drop(store);

    // Reopen fresh SQLite store simulating post-update relaunch.
    let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen sqlite store");

    // Scenario A: Late hydration while chat 42 is already open on Main Chat (reproduces the exact
    // `refresh_chats` -> `sync_selected_chat_inspector_and_stage` -> `select_authoritative_dialog`
    // -> `set_chat(42, ...)` sequence that previously overwrote `thread_messages` with Main Chat!).
    let mut stage_late = ConversationStage::new();
    stage_late.set_chat(42, "全球法布施", "online", "全", 0x0A84FF);
    stage_late.add_message(sample_text_msg(1, false, "主聊天历史消息"));
    assert!(stage_late.is_viewing_main_chat(42));

    let hydrated_models = hydrate_persisted_side_chats_from_store(&reopened, 42, &mut stage_late);
    assert_eq!(hydrated_models.len(), 2);
    // Immediately following `set_chat(42, ...)` must NOT clobber the active Side Chat!
    stage_late.set_chat(42, "全球法布施", "online", "全", 0x0A84FF);

    assert_eq!(stage_late.active_thread_id.as_deref(), Some("thread-1"));
    assert_eq!(
        stage_late.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![user_prompt.id, bot_reply.id],
        "active Side Chat messages must survive late hydration + set_chat without being clobbered by Main Chat"
    );
    assert_eq!(
        stage_late
            .thread_messages
            .get(&(42, "thread-1".to_string()))
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![user_prompt.id, bot_reply.id]
    );
    assert_eq!(
        stage_late
            .chat_histories
            .get(&42)
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![1],
        "Main Chat messages must remain safely preserved in chat_histories"
    );

    // Sending follow-up "继续" appends after the restored messages instead of a wiped timeline.
    stage_late.add_message(sample_text_msg(1_733_555_000_503, true, "继续"));
    assert_eq!(
        stage_late.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![user_prompt.id, bot_reply.id, 1_733_555_000_503]
    );

    // Scenario B: Frame-0 startup hydration BEFORE `set_chat(42, ...)` opens the chat directly
    // into the active Side Chat with all persisted messages visible immediately.
    let mut stage_frame0 = ConversationStage::new();
    stage_frame0
        .chat_histories
        .insert(42, vec![sample_text_msg(1, false, "主聊天历史消息")]);
    let hydrated_frame0 =
        hydrate_persisted_side_chats_from_store(&reopened, 42, &mut stage_frame0);
    assert_eq!(hydrated_frame0.len(), 2);
    stage_frame0.set_chat(42, "全球法布施", "online", "全", 0x0A84FF);
    assert_eq!(stage_frame0.active_thread_id.as_deref(), Some("thread-1"));
    assert_eq!(
        stage_frame0
            .messages
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![user_prompt.id, bot_reply.id]
    );
    assert_eq!(
        stage_frame0
            .chat_histories
            .get(&42)
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![1]
    );

    // Regression guard: update relaunch & app exit hooks must flush & WAL-checkpoint chat state.
    let updater_src = include_str!("../src/views/app_shell/shell_updater.rs");
    assert!(
        updater_src.contains("flush_persisted_chat_state_before_exit"),
        "self-update relaunch must call flush_persisted_chat_state_before_exit before restarting"
    );
    let launcher_src = include_str!("../src/app/launcher.rs");
    assert!(
        launcher_src.contains("flush_persisted_chat_state_before_exit"),
        "app quit / window close hooks must call flush_persisted_chat_state_before_exit"
    );
}

#[test]
fn per_bot_soul_and_memory_cards_open_right_sidebar_markdown_tabs_edit_persist_and_sync() {
    use fabushi_harness::BotMarkdownDocKind;
    use fabushi_desktop::views::app_shell::side_panel_markdown_editor::{
        MarkdownToolbarCmd, SidePanelDocEditorRuntime,
    };
    use fabushi_desktop::views::app_shell::tab_session_store::{
        PersistedCustomTabKind, WORKSPACE_TAB_SESSION_FILE, load_workspace_tab_session,
        save_workspace_tab_session,
    };

    // 1. Static GPUI anti-truncation & Muse card contract verification on `bot_computer_inspector.rs`:
    //    both Persona (`人设` -> `Soul`) and Memory (`记忆` -> `Memory`) cards must enforce `.w_full().min_w(px(0.0))`
    //    around truncated labels (eliminating `...` collapse), show `请谨慎访问` + `HeartFilled`, and emit
    //    `OpenBotInspectorAction::OpenBotMarkdownDoc` without closing the Bot Profile Card.
    let inspector_src = include_str!("../src/views/drawer/bot_computer_inspector.rs");
    assert!(
        inspector_src.contains("doc_kind: fabushi_harness::BotMarkdownDocKind::Soul")
            && inspector_src.contains("doc_kind: fabushi_harness::BotMarkdownDocKind::Memory"),
        "both Persona and Memory cards in Bot Profile Card must dispatch OpenBotMarkdownDoc"
    );
    assert!(
        inspector_src.contains("请谨慎访问") && inspector_src.contains("OpenBotStageIcon::HeartFilled"),
        "Persona and Memory cards must render Muse-aligned subtitle and HeartFilled footer icon"
    );

    // 2. Multi-line Markdown editor runtime: smart list Enter, Bold/Italic/H2/Bullet/Numbered formatting,
    //    CJK selection, and 100-step Undo/Redo.
    let mut md_buf = String::from("# MEMORY.md\n\n## Preferences\n- 偏好精炼技术总结");
    let mut ed = SidePanelDocEditorRuntime::new(md_buf.len());
    assert!(ed.insert_smart_newline(&mut md_buf));
    assert!(md_buf.ends_with("\n- "));
    assert!(ed.insert_text(&mut md_buf, "使用 Fabushi 右侧标签页直接维护记忆"));
    let target_pos = md_buf.find("Fabushi").expect("Fabushi in buffer");
    ed.selection_anchor = Some(target_pos);
    ed.cursor_index = target_pos + "Fabushi".len();
    ed.toggle_bold(&mut md_buf);
    assert!(md_buf.contains("**Fabushi**"));
    assert!(ed.undo(&mut md_buf));
    assert!(!md_buf.contains("**Fabushi**"));
    assert!(ed.redo(&mut md_buf));
    assert!(md_buf.contains("**Fabushi**"));

    // 3. Headless GPUI `AppShell` E2E: clicking `人设` / `记忆` opens per-bot `SOUL.md` & `MEMORY.md`
    //    tabs in the right sidebar while keeping the Bot Profile Card open side-by-side, disambiguates
    //    tab titles across multiple bots, edits & tidies Markdown, persists to isolated per-bot files on
    //    disk, updates `BotFusionSnapshot` card states, and round-trips through `WorkspaceTabSessionV1`.
    const CHILD_ENV: &str = "GPUI_BOT_MARKDOWN_DOCS_HEADLESS_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        run_bot_markdown_docs_headless_child();
    }
    if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
        let tmp_home = TempDir::new().expect("temp home");
        let exe = std::env::current_exe().expect("current test binary");
        let status = std::process::Command::new(exe)
            .arg("--exact")
            .arg("per_bot_soul_and_memory_cards_open_right_sidebar_markdown_tabs_edit_persist_and_sync")
            .arg("--nocapture")
            .env(CHILD_ENV, "1")
            .env("GPUI_OFFLINE_TEST", "1")
            .env("GPUI_TELEGRAM_CONFIG_DIR", tmp_home.path())
            .env("HOME", tmp_home.path())
            .env("FABUSHI_HOME", tmp_home.path().join(".fabushi"))
            .env("FABUSHI_CONFIG_DIR", tmp_home.path().join(".fabushi"))
            .status()
            .expect("spawn headless GPUI child");
        assert!(status.success(), "headless GPUI child failed: {status}");
        return;
    }
}

const BOT_MARKDOWN_DOCS_HEADLESS_CHILD_ENV: &str = "GPUI_BOT_MARKDOWN_DOCS_HEADLESS_CHILD";

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_BOT_MARKDOWN_DOCS_HEADLESS_ENTRY: extern "C" fn() =
    macos_bot_markdown_docs_headless_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_bot_markdown_docs_headless_entry() {
    if std::env::var(BOT_MARKDOWN_DOCS_HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        run_bot_markdown_docs_headless_child();
    }
}

fn run_bot_markdown_docs_headless_child() {
    use fabushi_harness::BotMarkdownDocKind;
    use fabushi_desktop::views::app_shell::side_panel_markdown_editor::{
        MarkdownToolbarCmd, SidePanelDocEditorRuntime,
    };
    use fabushi_desktop::views::app_shell::tab_session_store::{
        PersistedCustomTabKind, WORKSPACE_TAB_SESSION_FILE, load_workspace_tab_session,
        save_workspace_tab_session,
    };

    let tmp_dir = TempDir::new().expect("isolated app data");
    Application::headless()
        .with_assets(TelegramAssetSource::new())
        .run(move |cx: &mut App| {
            use fabushi_agent::fabushi_bot::{FabushiBotHost, FabushiBotProvisionSpec};
            use fabushi_agent::hermes::{HermesEngine, HermesEngineConfig};

            let mut cfg = ClientConfig::default();
            cfg.server_url = "http://127.0.0.1:9".to_string();
            cfg.max_reconnect_attempts = 0;
            let client = Arc::new(TelegramClient::new(cfg));
            let _rt_guard = client.runtime().enter();

            let core_cfg = HermesEngineConfig {
                data_dir: Some(tmp_dir.path().join("core_data")),
                workspace_root: tmp_dir.path().join("core_ws"),
                ..HermesEngineConfig::default()
            };
            let core_engine = Arc::new(HermesEngine::new(core_cfg).expect("core engine"));
            let host =
                Arc::new(FabushiBotHost::new_ephemeral(core_engine).expect("ephemeral host"));

            let inst_1 = host
                .provision_or_sync_bot(FabushiBotProvisionSpec {
                    bot_user_id: 910_001,
                    owner_user_id: 1001,
                    username: "baodian_bot".into(),
                    display_name: "宝典".into(),
                    description: "古籍文献整理专家".into(),
                    title: "Fabushi Agent".into(),
                    agent_id: Some("baodian-doc-bot".into()),
                    avatar_shape: Some("lotus".into()),
                    avatar_color: Some("crimson".into()),
                    preferred_model: Some("gpt-5.4".into()),
                    thinking_level: Some("high".into()),
                    approval_mode: Some("prompt".into()),
                    toolset_preset: Some("full".into()),
                    commands: Vec::new(),
                    inline_mode_enabled: false,
                })
                .expect("provision bot_1");
            let inst_2 = host
                .provision_or_sync_bot(FabushiBotProvisionSpec {
                    bot_user_id: 910_002,
                    owner_user_id: 1001,
                    username: "guanyin_bot".into(),
                    display_name: "观音".into(),
                    description: "日常写作与日程伙伴".into(),
                    title: "Fabushi Agent".into(),
                    agent_id: Some("guanyin-doc-bot".into()),
                    avatar_shape: Some("circle".into()),
                    avatar_color: Some("sapphire".into()),
                    preferred_model: Some("gpt-5.4".into()),
                    thinking_level: Some("medium".into()),
                    approval_mode: Some("prompt".into()),
                    toolset_preset: Some("full".into()),
                    commands: Vec::new(),
                    inline_mode_enabled: false,
                })
                .expect("provision bot_2");

            let shell: Entity<AppShell> = cx.new(|cx| {
                AppShell::new_with_app_dir(
                    tmp_dir.path().join("desktop_accounts"),
                    client.clone(),
                    cx,
                )
            });

            shell.update(cx, |s, cx| {
                s.is_authenticated = true;
                s.session_sync.user_id = Some(1001);
                s.attach_local_fabushi_host(Arc::clone(&host));
                let bot_1 = FabushiBotSummaryDto {
                    bot_user_id: 910_001,
                    owner_user_id: 1001,
                    agent_id: "baodian-doc-bot".into(),
                    username: "baodian_bot".into(),
                    display_name: "宝典".into(),
                    description: "古籍文献整理专家".into(),
                    title: "Fabushi Agent".into(),
                    preferred_model: "gpt-5.4".into(),
                    thinking_level: "high".into(),
                    approval_mode: "prompt".into(),
                    toolset_preset: "full".into(),
                    ..FabushiBotSummaryDto::default()
                };
                let bot_2 = FabushiBotSummaryDto {
                    bot_user_id: 910_002,
                    owner_user_id: 1001,
                    agent_id: "guanyin-doc-bot".into(),
                    username: "guanyin_bot".into(),
                    display_name: "观音".into(),
                    description: "日常写作与日程伙伴".into(),
                    title: "Fabushi Agent".into(),
                    preferred_model: "gpt-5.4".into(),
                    thinking_level: "medium".into(),
                    approval_mode: "prompt".into(),
                    toolset_preset: "full".into(),
                    ..FabushiBotSummaryDto::default()
                };
                s.miniapps.fabushi_bots = vec![bot_1.clone(), bot_2.clone()];

                // Open Bot 1's floating Profile Card
                s.inspector.update(cx, |insp, icx| {
                    insp.is_open = true;
                    insp.floating_card_mode = true;
                    insp.profile.is_bot = true;
                    insp.profile.bot_id = 910_001;
                    insp.profile.name = "宝典".into();
                    insp.profile.username = "@baodian_bot".into();
                    insp.active_fabushi_bot = Some(bot_1.clone());
                    insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                        bot_user_id: 910_001,
                        doc_kind: BotMarkdownDocKind::Soul,
                    });
                    icx.notify();
                });

                // Click `人设` (`Soul`) card -> opens `SOUL.md` tab in right sidebar while Profile Card stays open!
                s.drain_and_handle_openbot_inspector_action(cx);
                assert!(
                    s.inspector.read(cx).is_open && s.inspector.read(cx).floating_card_mode,
                    "Bot Profile Card must stay open side-by-side when opening SOUL.md"
                );
                assert!(s.bot_fusion.side_panel.state.open);
                assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 1);
                let soul_tab_id = s.bot_fusion.side_panel.custom_tabs[0].id.clone();
                assert_eq!(s.bot_fusion.side_panel.custom_tabs[0].title, "SOUL.md");
                assert!(s.bot_fusion.side_panel.custom_tabs[0].body.starts_with("# SOUL.md"));

                // Clicking `人设` again reuses & focuses the same `SOUL.md` tab without duplicating
                s.inspector.update(cx, |insp, _| {
                    insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                        bot_user_id: 910_001,
                        doc_kind: BotMarkdownDocKind::Soul,
                    });
                });
                s.drain_and_handle_openbot_inspector_action(cx);
                assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 1);

                // Click `记忆` (`Memory`) card -> opens `MEMORY.md` tab alongside `SOUL.md`
                s.inspector.update(cx, |insp, _| {
                    insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                        bot_user_id: 910_001,
                        doc_kind: BotMarkdownDocKind::Memory,
                    });
                });
                s.drain_and_handle_openbot_inspector_action(cx);
                assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 2);
                let mem_tab_id = s.bot_fusion.side_panel.custom_tabs[1].id.clone();
                assert_eq!(s.bot_fusion.side_panel.custom_tabs[1].title, "MEMORY.md");
                assert!(s.bot_fusion.side_panel.custom_tabs[1].body.starts_with("# MEMORY.md"));

                // Opening Bot 2's `SOUL.md` disambiguates tab titles (`SOUL.md · 宝典` vs `SOUL.md · 观音`)
                s.inspector.update(cx, |insp, _| {
                    insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                        bot_user_id: 910_002,
                        doc_kind: BotMarkdownDocKind::Soul,
                    });
                });
                s.drain_and_handle_openbot_inspector_action(cx);
                assert_eq!(s.bot_fusion.side_panel.custom_tabs.len(), 3);
                assert_eq!(
                    s.bot_fusion.side_panel.custom_tabs[0].title,
                    "SOUL.md · 宝典"
                );
                assert_eq!(
                    s.bot_fusion.side_panel.custom_tabs[2].title,
                    "SOUL.md · 观音"
                );

                // Edit Bot 1's `SOUL.md` and `MEMORY.md` via toolbar + tidy, and verify isolated disk persistence
                {
                    let tab = s
                        .bot_fusion
                        .side_panel
                        .custom_tabs
                        .iter_mut()
                        .find(|t| t.id == soul_tab_id)
                        .unwrap();
                    tab.doc_editor.cursor_index = tab.body.len();
                    tab.doc_editor.insert_text(
                        &mut tab.body,
                        "\n- 校勘古籍时优先核对大正藏与嘉兴藏异文\n",
                    );
                    if let Some(ref mut d) = tab.bot_doc {
                        d.dirty = true;
                    }
                }
                s.apply_side_doc_toolbar_cmd(&soul_tab_id, MarkdownToolbarCmd::Bold, cx);
                s.save_custom_tab_if_bot_doc(&soul_tab_id, false, cx);

                {
                    let tab = s
                        .bot_fusion
                        .side_panel
                        .custom_tabs
                        .iter_mut()
                        .find(|t| t.id == mem_tab_id)
                        .unwrap();
                    tab.body.push_str(
                        "\n- 用户偏好简洁校勘报告\n• 用户偏好简洁校勘报告\n- 2026-12-11: 每晚归档当日校勘笔记\n",
                    );
                    if let Some(ref mut d) = tab.bot_doc {
                        d.dirty = true;
                    }
                }
                s.tidy_bot_memory_doc_tab(&mem_tab_id, cx);

                let eng_1 = inst_1.engine();
                let eng_2 = inst_2.engine();
                assert!(
                    eng_1
                        .memory()
                        .read_soul_raw()
                        .unwrap()
                        .contains("大正藏与嘉兴藏异文"),
                    "edited SOUL.md must persist to bot_1's isolated disk file"
                );
                assert!(
                    !eng_2
                        .memory()
                        .read_soul_raw()
                        .unwrap()
                        .contains("大正藏与嘉兴藏异文"),
                    "bot_2's SOUL.md must remain isolated from bot_1 edits"
                );
                let eng_1_mem = eng_1
                    .memory()
                    .read(fabushi_agent::hermes::memory::MemoryTarget::Memory)
                    .unwrap();
                assert_eq!(
                    eng_1_mem.entries.len(),
                    2,
                    "tidy_bot_memory_doc_tab must deduplicate duplicate bullets and persist 2 clean entries"
                );

                // Select Bot 1's `MEMORY.md` tab -> `BotFusionSnapshot` reflects `memory_tab_active == true` & valid `MM.DD.YY` card dates
                s.bot_fusion.side_panel.select_custom_tab(&mem_tab_id);
                s.refresh_active_bot_fusion_snapshot(cx);
                let snap = &s.inspector.read(cx).bot_fusion;
                assert!(snap.memory_tab_active);
                assert!(!snap.soul_tab_active);
                assert_eq!(snap.soul_card_date.len(), 8);
                assert_eq!(snap.memory_card_date.len(), 8);

                // Workspace tab session round-trip preserves `PersistedCustomTabKind::BotMarkdownDoc`
                let session = s.capture_workspace_tab_session(cx);
                let session_path = tmp_dir.path().join(WORKSPACE_TAB_SESSION_FILE);
                save_workspace_tab_session(&session_path, &session).expect("save tab session");
                let loaded =
                    load_workspace_tab_session(&session_path).expect("load tab session");
                let persisted_panel = loaded
                    .side_panels_by_chat
                    .values()
                    .next()
                    .or(loaded.unscoped_side_panel.as_ref())
                    .expect("persisted right side panel");
                let bot_doc_count = persisted_panel
                    .custom_tabs
                    .iter()
                    .filter(|t| matches!(t.kind, PersistedCustomTabKind::BotMarkdownDoc { .. }))
                    .count();
                assert_eq!(
                    bot_doc_count, 3,
                    "all 3 per-bot SOUL.md / MEMORY.md tabs must persist cleanly across restarts"
                );
            });

            std::process::exit(0);
        });
}

#[test]
fn dot_style_stage_removes_top_session_hud_and_enlarges_frameless_bot_avatar() {
    use fabushi_desktop::views::stage::stage_bars::{
        MUSE_STAGE_BOT_AVATAR_PX, MUSE_STAGE_BOT_HEADER_HEIGHT_PX,
        MUSE_STAGE_BOT_HEADER_TOP_PAD_PX, MUSE_STAGE_BOT_PILL_OVERLAP_PX,
    };

    // 1. Enlarged floating bot avatar geometry (80px container -> ~59px visible 3D silhouette
    //    after PRISM_SAFE_MARGIN + 88% sprite framing), cleanly aligned with profile card flight.
    assert!((MUSE_STAGE_BOT_AVATAR_PX - 80.0).abs() < f32::EPSILON);
    assert!((MUSE_STAGE_BOT_HEADER_TOP_PAD_PX - 4.0).abs() < f32::EPSILON);
    assert!((MUSE_STAGE_BOT_PILL_OVERLAP_PX - 10.0).abs() < f32::EPSILON);
    assert!((MUSE_STAGE_BOT_HEADER_HEIGHT_PX - 128.0).abs() < f32::EPSILON);
    assert!((PROFILE_HEADER_AVATAR_PX - MUSE_STAGE_BOT_AVATAR_PX).abs() < f32::EPSILON);
    assert!((PROFILE_HEADER_AVATAR_TOP_Y - MUSE_STAGE_BOT_HEADER_TOP_PAD_PX).abs() < f32::EPSILON);
    assert!(
        PROFILE_HERO_AVATAR_PX > PROFILE_HEADER_AVATAR_PX,
        "Profile card hero avatar ({PROFILE_HERO_AVATAR_PX}) must expand smoothly from stage header avatar ({PROFILE_HEADER_AVATAR_PX})"
    );

    // 2. Popover anchor geometry matches enlarged bot avatar without HUD offset.
    let bot_idle_top_y = compute_muse_side_chats_popover_top_y(true, false, false, false);
    assert!(
        (bot_idle_top_y - (4.0 + 80.0 - 10.0 + 28.0)).abs() < 0.01,
        "expected bot popover top_y = 102.0, got {bot_idle_top_y}"
    );
    let human_idle_top_y = compute_muse_side_chats_popover_top_y(false, false, false, false);
    assert!(
        (human_idle_top_y - (8.0 + 46.0 - 6.0 + 28.0)).abs() < 0.01,
        "human DM popover top_y must remain 76.0, got {human_idle_top_y}"
    );

    // 3. Shared-element ProfileCardMotionState flight starts flush at (4.0, 80.0) for bots
    //    and (8.0, 46.0) for human DMs, expanding to PROFILE_HERO_AVATAR_PX (92.0) on open.
    let now = Instant::now();
    let bot_snap = ProfileAvatarSnapshot {
        chat_id: 77,
        title: "Fabushi".into(),
        initials: "F".into(),
        avatar_url: None,
        active_fabushi_bot: None,
        is_bot: true,
        is_group: false,
        group_member_tiles: Vec::new(),
        group_member_briefs: Vec::new(),
        bot_activity_state: "idle".into(),
        custom_photo: None,
        style_flat: false,
        expression: BloubExpression::Neutre,
        avatar_color: 0x0A84FF,
    };
    let mut bot_motion = ProfileCardMotionState::default();
    bot_motion.begin_open(bot_snap, now);
    let frame_start = bot_motion.compute_frame_for_viewport(840.0, 800.0, true, now);
    assert!((frame_start.avatar_size_px - 80.0).abs() < 0.01);
    assert!((frame_start.avatar_top_y - 4.0).abs() < 0.01);
    let frame_end = bot_motion.compute_frame_for_viewport(
        840.0,
        800.0,
        true,
        now + Duration::from_millis(PROFILE_OPEN_ANIM_MS + 20),
    );
    assert!((frame_end.avatar_size_px - PROFILE_HERO_AVATAR_PX).abs() < 0.01);

    let dm_snap = ProfileAvatarSnapshot {
        chat_id: 88,
        title: "Alice".into(),
        initials: "A".into(),
        avatar_url: None,
        active_fabushi_bot: None,
        is_bot: false,
        is_group: false,
        group_member_tiles: Vec::new(),
        group_member_briefs: Vec::new(),
        bot_activity_state: String::new(),
        custom_photo: None,
        style_flat: false,
        expression: BloubExpression::Neutre,
        avatar_color: 0x34C759,
    };
    let mut dm_motion = ProfileCardMotionState::default();
    dm_motion.begin_open(dm_snap, now);
    let dm_start = dm_motion.compute_frame_for_viewport(840.0, 800.0, true, now);
    assert!((dm_start.avatar_size_px - 46.0).abs() < 0.01);
    assert!((dm_start.avatar_top_y - 8.0).abs() < 0.01);

    // 4. ConversationStage::render must not mount the top Session HUD strip or clarity banner,
    //    keeping the Dot-style full-bleed top fade cleanly above messages.
    let stage_src = include_str!("../src/views/conversation_stage.rs");
    assert!(
        !stage_src.contains("render_session_hud("),
        "ConversationStage::render must not mount top Session HUD bar"
    );
    assert!(
        !stage_src.contains("\"stage-execution-surface-clarity-strip\""),
        "ConversationStage::render must not mount execution clarity strip above transcript"
    );
    assert!(
        stage_src.contains("MUSE_STAGE_BOT_HEADER_HEIGHT_PX"),
        "ConversationStage scroll viewport must reserve MUSE_STAGE_BOT_HEADER_HEIGHT_PX for bot chats"
    );

    // 5. Floating Muse stage bot avatar must render framelessly at MUSE_STAGE_BOT_AVATAR_PX
    //    without a circular dark box-shadow halo behind the 3D silhouette.
    let bars_src = include_str!("../src/views/stage/stage_bars.rs");
    let bot_arm_start = bars_src
        .find("format!(\"muse-stage-bot:{chat_id_val}\")")
        .expect("muse-stage-bot branch must exist in render_muse_apple_stage_header");
    let bot_arm_end = bars_src[bot_arm_start..]
        .find(".into_any_element()")
        .expect("muse-stage-bot branch must terminate with into_any_element()");
    let bot_arm = &bars_src[bot_arm_start..bot_arm_start + bot_arm_end];
    assert!(
        bot_arm.contains("MUSE_STAGE_BOT_AVATAR_PX"),
        "muse-stage-bot branch must use MUSE_STAGE_BOT_AVATAR_PX"
    );
    assert!(
        !bot_arm.contains(".rounded_full()") && !bot_arm.contains(".shadow("),
        "muse-stage-bot wrapper must stay frameless without circular disc shadow: {bot_arm}"
    );
}

#[test]
fn top_chrome_avatar_and_decluttered_chrome_invariants() {
    use fabushi_desktop::views::stage::stage_bars::{
        MUSE_STAGE_TOP_CHROME_BOT_SCRIM_HEIGHT_PX, MUSE_STAGE_TOP_CHROME_BOT_TOP_OFFSET_PX,
        MUSE_STAGE_TOP_CHROME_PEER_SCRIM_HEIGHT_PX, MUSE_STAGE_TOP_CHROME_PEER_TOP_OFFSET_PX,
        OPENBOT_HEADER_HEIGHT, compute_muse_top_chrome_popover_top_y,
    };

    // 1. Top-chrome anchored floating avatar geometry sits flush at window top over the 38px chrome strip.
    assert!(MUSE_STAGE_TOP_CHROME_BOT_TOP_OFFSET_PX <= 0.0);
    assert!(MUSE_STAGE_TOP_CHROME_PEER_TOP_OFFSET_PX <= 6.0);
    assert!(MUSE_STAGE_TOP_CHROME_BOT_SCRIM_HEIGHT_PX < 100.0);
    assert!(MUSE_STAGE_TOP_CHROME_PEER_SCRIM_HEIGHT_PX < 72.0);
    let bot_idle = compute_muse_top_chrome_popover_top_y(true, false, false, OPENBOT_HEADER_HEIGHT);
    assert!(
        (bot_idle - 56.0).abs() < 0.01,
        "expected top-chrome bot idle popover anchor = 56.0px, got {bot_idle}"
    );
    let bot_thinking =
        compute_muse_top_chrome_popover_top_y(true, false, true, OPENBOT_HEADER_HEIGHT);
    assert!(
        (bot_thinking - 72.0).abs() < 0.01,
        "expected top-chrome bot thinking popover anchor = 72.0px, got {bot_thinking}"
    );
    let dm_idle =
        compute_muse_top_chrome_popover_top_y(false, false, false, OPENBOT_HEADER_HEIGHT);
    assert!(
        (dm_idle - 34.0).abs() < 0.01,
        "expected top-chrome human DM popover anchor = 34.0px, got {dm_idle}"
    );

    // 2. Main shell top chrome strip must NOT show persistent Point & Chat or Feed buttons,
    //    and must host the centered floating chat avatar inside #app-shell-workspace-frame.
    let shell_src = include_str!("../src/views/shell.rs");
    assert!(
        !shell_src.contains("\"hdr-trigger-point-and-chat\""),
        "Point and Chat trigger button must live in Settings + global hotkey, not main top bar"
    );
    assert!(
        !shell_src.contains("\"hdr-open-feed-side-panel\""),
        "Feed quick button must not persist in main top chrome strip"
    );
    assert!(
        shell_src.contains("render_muse_top_chrome_floating_avatar("),
        "AppShell must mount centered floating chat avatar flush at top of workspace frame"
    );

    // 3. Right side-panel header and standalone Browser Full View must follow Google Chrome's
    //    single-row TabStrip design: ZERO overflow chevron/menu hiding tabs, instant MouseDown
    //    tab switching (never swallowed by GPUI's 2px drag threshold), and smooth shrinking.
    let fusion_src = include_str!("../src/views/app_shell/shell_bot_fusion.rs");
    assert!(
        !fusion_src.contains("\"openbot-sp-hdr-feed-quick\""),
        "Side panel header must not render persistent ✦ 动态 quick button"
    );
    assert!(
        !fusion_src.contains("\"openbot-sp-hdr-overflow-chevron\"")
            && !fusion_src.contains("\"openbot-sp-overflow-menu\""),
        "Side panel header must keep all tabs on one Chrome row with zero overflow dropdown"
    );
    assert!(
        fusion_src.contains("compute_chrome_tab_strip_layout(")
            && fusion_src.contains("\"openbot-sp-chrome-tab\"")
            && fusion_src.contains("\"openbot-sp-chrome-tab-context-menu\""),
        "Side panel header must render Chrome-aligned single-row tabs with context menu"
    );

    let full_view_src = include_str!("../../fabushi_desktop_browser/src/openbot_full_view.rs");
    assert!(
        full_view_src.contains("compute_chrome_tab_strip_layout(")
            && full_view_src.contains("\"browser-chrome-tab\"")
            && full_view_src.contains("render_tab_concave_fillet("),
        "Standalone Browser Full View must use the shared Chrome TabStrip layout and concave fillets"
    );
    // Ensure `browser-full-tab-strip` no longer scrolls tabs off-screen horizontally.
    let strip_pos = full_view_src
        .find("\"browser-full-tab-strip\"")
        .expect("browser-full-tab-strip must exist");
    let strip_slice = &full_view_src[strip_pos..strip_pos.saturating_add(450).min(full_view_src.len())];
    assert!(
        !strip_slice.contains("overflow_x_scroll"),
        "browser-full-tab-strip must shrink all tabs on one row instead of scrolling off-screen"
    );

    // Verify Chrome layout engine keeps 3 tabs and 12 tabs all visible in a 440px side panel.
    let three_tabs = fabushi_desktop::views::browser::compute_chrome_tab_strip_layout(
        fabushi_desktop::views::browser::ChromeTabStripParams::for_side_panel(
            3,
            Some(0),
            286.0,
            false,
            None,
        ),
    );
    assert_eq!(three_tabs.tab_widths_px.len(), 3);
    assert!(three_tabs.total_tabs_width_px <= 286.0);
    assert!(three_tabs.active_width_px >= 90.0);

    let twelve_tabs = fabushi_desktop::views::browser::compute_chrome_tab_strip_layout(
        fabushi_desktop::views::browser::ChromeTabStripParams::for_side_panel(
            12,
            Some(5),
            286.0,
            false,
            None,
        ),
    );
    assert_eq!(twelve_tabs.tab_widths_px.len(), 12);
    assert!(twelve_tabs.total_tabs_width_px <= 286.0);
    assert!(twelve_tabs.active_width_px >= twelve_tabs.inactive_width_px);

    // 4. Empty stories row in left chat sidebar stays hidden when no stories exist.
    let dialogs_src = include_str!("../src/views/sidebar/dialogs_renderer.rs");
    assert!(
        dialogs_src.contains("if is_apple && stories.elements.is_empty()"),
        "Apple/Fabushi sidebar stories strip must stay hidden when 0 stories are active"
    );
}

#[test]
fn group_header_overlapping_avatar_row_centering_and_alignment_invariants() {
    use fabushi_desktop::components::bloub_avatar::compute_overlapping_avatar_row_layout;

    // 1. Empty strip -> zero width, zero slots.
    let empty = compute_overlapping_avatar_row_layout(&[], &[]);
    assert!(empty.slot_lefts_px.is_empty());
    assert!((empty.total_width_px - 0.0).abs() < 0.01);

    // 2. Single 46px group avatar -> exact 46px box centered at 23px.
    let one = compute_overlapping_avatar_row_layout(&[46.0], &[0.0]);
    assert_eq!(one.slot_lefts_px, vec![0.0]);
    assert!((one.total_width_px - 46.0).abs() < 0.01);

    // 3. Three 46px 3D figurine avatars with -7px overlap -> exact 124px box with
    //    middle avatar centered at 39 + 23 = 62px == total_width_px / 2.
    let three_3d = compute_overlapping_avatar_row_layout(&[46.0, 46.0, 46.0], &[0.0, -7.0, -7.0]);
    assert_eq!(three_3d.slot_lefts_px, vec![0.0, 39.0, 78.0]);
    assert!((three_3d.total_width_px - 124.0).abs() < 0.01);
    let mid_avatar_center = three_3d.slot_lefts_px[1] + 46.0 * 0.5;
    assert!(
        (mid_avatar_center - three_3d.total_width_px * 0.5).abs() < 0.01,
        "middle avatar must align with strip midpoint so 3-avatar header centers over group name pill"
    );

    // 4. Three 46px custom photo avatars with -10px overlap -> exact 118px box.
    let three_photo =
        compute_overlapping_avatar_row_layout(&[46.0, 46.0, 46.0], &[0.0, -10.0, -10.0]);
    assert_eq!(three_photo.slot_lefts_px, vec![0.0, 36.0, 72.0]);
    assert!((three_photo.total_width_px - 118.0).abs() < 0.01);

    // 5. Four 46px avatars -> symmetric 163px strip; mixed custom photo + 3D figurine;
    //    and non-finite/oversized overlap clamping guards.
    let four_3d =
        compute_overlapping_avatar_row_layout(&[46.0; 4], &[0.0, -7.0, -7.0, -7.0]);
    assert_eq!(four_3d.slot_lefts_px, vec![0.0, 39.0, 78.0, 117.0]);
    assert!((four_3d.total_width_px - 163.0).abs() < 0.01);

    let mixed = compute_overlapping_avatar_row_layout(&[46.0, 46.0, 46.0], &[0.0, -10.0, -7.0]);
    assert_eq!(mixed.slot_lefts_px, vec![0.0, 36.0, 75.0]);
    assert!((mixed.total_width_px - 121.0).abs() < 0.01);

    let extreme = compute_overlapping_avatar_row_layout(
        &[f32::NAN, 46.0, f32::INFINITY],
        &[f32::NAN, -999.0, -10.0],
    );
    assert!(extreme.total_width_px.is_finite());
    assert!(extreme.slot_lefts_px.iter().all(|x| x.is_finite() && *x >= 0.0));

    // 6. Structural Taffy 0.9.0 regression guard: floating group header avatars,
    //    ChannelAvatarLayout::Row, and ChannelActivityIndicatorState::render must use
    //    explicit-width relative containers with absolute left offsets instead of negative
    //    margin-left on flex_shrink_0 items (which collapses intrinsic container width to 0px
    //    and shifts centered group avatars right by half their width off the group name pill).
    let bars_src = include_str!("../src/views/stage/stage_bars.rs");
    let group_start = bars_src
        .find("if img_url.is_none() && !props.group_header_members.is_empty()")
        .expect("group header members branch must exist in render_muse_avatar_and_pill_column");
    let group_end = bars_src[group_start..]
        .find("} else if is_bot {")
        .expect("group branch must precede is_bot branch");
    let group_branch = &bars_src[group_start..group_start + group_end];
    assert!(
        group_branch.contains("compute_overlapping_avatar_row_layout("),
        "floating group header must compute explicit strip width via compute_overlapping_avatar_row_layout"
    );
    assert!(
        group_branch.contains(".w(px(row_layout.total_width_px))"),
        "floating group header strip must carry explicit width so flex_col().items_center() centers it over the group name pill"
    );
    assert!(
        !group_branch.contains(".ml(px(overlap_px))") && !group_branch.contains(".ml(px(-4.0))"),
        "floating group header must not use negative margin-left inside auto-width flex rows"
    );

    let cluster_src = include_str!("../../fabushi_desktop_ui/src/components/bloub_avatar/clusters_and_editor.rs");
    let row_start = cluster_src
        .find("ChannelAvatarLayout::Row => {")
        .and_then(|first| {
            cluster_src[first + 1..]
                .find("ChannelAvatarLayout::Row => {")
                .map(|off| first + 1 + off)
        })
        .expect("render_channel_avatar_with_hover Row match arm must exist");
    let row_end = cluster_src[row_start..]
        .find("ChannelAvatarLayout::Cluster => {")
        .expect("Row arm must precede Cluster arm");
    let row_arm = &cluster_src[row_start..row_start + row_end];
    assert!(
        row_arm.contains("compute_overlapping_avatar_row_layout(")
            && row_arm.contains(".w(px(row_layout.total_width_px))"),
        "ChannelAvatarLayout::Row must compute and apply explicit strip width"
    );
    assert!(
        !row_arm.contains(".ml(px(visual_overlap))"),
        "ChannelAvatarLayout::Row must not apply negative margin-left on flex_shrink_0 items"
    );
}
