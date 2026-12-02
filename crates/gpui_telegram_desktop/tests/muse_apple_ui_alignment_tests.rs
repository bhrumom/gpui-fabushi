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
use gpui::{App, AppContext, Application, Entity};
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette, TelegramAssetSource};
use gpui_telegram_desktop::views::app_shell::openbot_shell_layout::{
    OpenBotShellFrameInput, compute_openbot_shell_frame_layout,
};
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::{
    FullViewBotDockMode, OpenBotRightSidePanelState, PROFILE_CARD_COMPACT_HEIGHT_THRESHOLD_PX,
    PROFILE_CARD_DEFAULT_WIDTH_PX, PROFILE_CARD_EDGE_INSET_PX, PROFILE_CARD_MAX_HEIGHT_PX,
    PROFILE_CLOSE_ANIM_MS, PROFILE_COMPACT_AVATAR_PX, PROFILE_HEADER_AVATAR_PX,
    PROFILE_HEADER_AVATAR_TOP_Y, PROFILE_HERO_AVATAR_PX, PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD,
    PROFILE_OPEN_ANIM_MS, ProfileAvatarSnapshot, ProfileCardMotionPhase, ProfileCardMotionState,
    SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX,
    SidePanelWidthDragOutcome, THREE_COL_STAGE_MIN_WIDTH_PX, WorkspaceCustomTabKind,
    compute_profile_card_dimensions, resolve_local_interactive_shell, resolve_user_home_dir,
};
use gpui_telegram_desktop::views::canonical_composer::CanonicalComposer;
use gpui_telegram_desktop::views::chat_sidebar::OPENBOT_SIDEBAR_COMPACT_WIDTH;
use gpui_telegram_desktop::views::context_inspector::{
    ContextInspector, ContextInspectorRenderRoute,
};
use gpui_telegram_desktop::views::conversation_stage::{
    ConversationStage, DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};
use gpui_telegram_desktop::views::drawer::bot_computer_inspector::{
    bot_profile_category_tab_label, compute_openbot_bot_settings_layout,
};
use gpui_telegram_desktop::views::drawer::inspector_tabs::{
    OpenBotInspectorAction, OpenBotSettingsSubpage,
};
use gpui_telegram_desktop::views::openbot::side_panel::{
    SETTINGS_PANEL_DEFAULT, SidePanelPaneKind,
};
use gpui_telegram_desktop::views::remote_terminal_view::RemoteTerminalView;
use gpui_telegram_desktop::views::shell::AppShell;
use gpui_telegram_desktop::views::stage::stage_bars::{
    OpenBotHeaderProps, TopBarUiAction, compute_muse_side_chats_popover_top_y,
    compute_openbot_header_layout, format_muse_stage_name_pill_label,
    resolve_muse_stage_active_topic_label,
};
use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;
use openbot_contracts::avatar::BloubExpression;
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
    assert!(!layout.model_picker_visible, "model selector must live in composer, not top header");
    assert!(!layout.new_thread_btn_visible, "new thread creation must live in floating side-chats popover");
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
    assert!(stage.messages.is_empty(), "draft side chat must open a clean blank canvas");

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
    assert_eq!(composer.side_chat_title_placeholder.as_deref(), Some("项目排期"));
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

    // Entering full view directly from New Tab works & starts with ComposerBar
    sp.enter_full_view();
    assert!(sp.state.maximized);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::ComposerBar);

    // 3-state Floating Bot Dock cycle: ComposerBar -> ExpandedChat -> MinimizedIcon -> ComposerBar
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::ExpandedChat);
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::MinimizedIcon);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::ComposerBar);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::ComposerBar);

    // Launch custom Page, Terminal, and Presentation tabs
    let page_id = sp.open_custom_tab(WorkspaceCustomTabKind::Page, true, "/tmp".into());
    assert!(!sp.is_on_new_tab());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(page_id.as_str()));

    let term_id = sp.open_custom_tab(WorkspaceCustomTabKind::Terminal, true, "/tmp".into());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(term_id.as_str()));

    let deck_id = sp.open_custom_tab(WorkspaceCustomTabKind::Presentation, true, "/tmp".into());
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(deck_id.as_str()));
    assert_eq!(sp.active_custom_tab().unwrap().slides.len(), 2);

    // Opening a built-in pane (Browser) deactivates custom tab while preserving custom_tabs
    sp.open_pane(SidePanelPaneKind::Browser);
    assert_eq!(sp.active_top_tab, Some(SidePanelPaneKind::Browser));
    assert!(sp.active_custom_tab_id.is_none());
    assert_eq!(sp.custom_tabs.len(), 3);

    // Closing Browser falls back to last custom tab; closing all custom tabs returns to New Tab
    assert!(sp.close_tab(SidePanelPaneKind::Browser));
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(deck_id.as_str()));
    assert!(sp.close_custom_tab(&deck_id));
    assert!(sp.close_custom_tab(&term_id));
    assert!(sp.close_custom_tab(&page_id));
    assert!(sp.is_on_new_tab());

    // Exiting full view resets maximized & dock mode cleanly while keeping Split View open
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::MinimizedIcon);
    sp.exit_full_view();
    assert!(sp.state.open, "exiting full view must restore split view");
    assert!(!sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::ComposerBar);
}

#[test]
fn hover_action_bar_persists_when_moving_mouse_from_bubble_to_action_row() {
    use gpui_telegram_desktop::views::stage::stage_bars::TopBarUiAction;
    use gpui_telegram_desktop::views::stage::stage_bubble::BubbleUiAction;
    use gpui_telegram_desktop::views::stage::stage_context_menu::ReactionOverlayMode;

    let mut stage = ConversationStage::new();
    stage.set_chat(10, "Muse Bot", "online", "MB", 0x0A84FF);
    stage.add_message(sample_text_msg(101, false, "First reply"));
    stage.add_message(sample_text_msg(102, true, "Second msg"));

    // Hovering bubble also hovers its enclosing stack (#bubble-stack-101).
    stage.apply_reaction_ui_action(&BubbleUiAction::SetActionRowHover(101, true));
    stage.apply_reaction_ui_action(&BubbleUiAction::SetBubbleHover(101, true));
    assert!(stage.is_message_row_hovered(101));
    assert!(!stage.is_message_row_hovered(102));

    // Moving cursor down off the bubble onto the Reply/Copy action bar leaves the bubble
    // while remaining inside #bubble-stack-101: action row MUST stay visible!
    stage.apply_reaction_ui_action(&BubbleUiAction::SetBubbleHover(101, false));
    assert_eq!(stage.hovered_message_id, None);
    assert_eq!(stage.hovered_action_row_id, Some(101));
    assert!(
        stage.is_message_row_hovered(101),
        "moving cursor down onto action row must not hide reply/copy buttons"
    );
    assert!(stage.is_reaction_overlay_visible(101));

    // Remapping local optimistic message ID preserves action-row hover cleanly.
    stage.remap_message_id(101, 501);
    assert_eq!(stage.hovered_action_row_id, Some(501));
    assert!(stage.is_message_row_hovered(501));

    // Leaving stack clears direct hover; grace period still keeps hover alive until cleared.
    stage.apply_reaction_ui_action(&BubbleUiAction::SetActionRowHover(501, false));
    assert!(!stage.is_message_row_hovered(501));
    stage.hover_grace = Some((501, ReactionOverlayMode::CornerButton));
    assert!(stage.is_message_row_hovered(501));

    // Moving to another message immediately transfers hover and cancels old grace.
    stage.apply_reaction_ui_action(&BubbleUiAction::SetActionRowHover(102, true));
    stage.apply_reaction_ui_action(&BubbleUiAction::SetBubbleHover(102, true));
    assert!(!stage.is_message_row_hovered(501));
    assert!(stage.is_message_row_hovered(102));

    // Entering multi-select mode hides hover action rows cleanly.
    stage.apply_topbar_action(TopBarUiAction::EnterSelectMode);
    assert!(!stage.is_message_row_hovered(102));

    // Deleting the hovered message cleans up hovered_action_row_id.
    stage.apply_topbar_action(TopBarUiAction::ClearSelection);
    stage.delete_message(102);
    assert_eq!(stage.hovered_action_row_id, None);
}

#[test]
fn partial_message_text_selection_lifecycle_multiblock_remap_and_cleanup() {
    use gpui_telegram_desktop::views::stage::selectable_text::{
        MessageTextCursor, MessageTextSelection, SelectableTextRunSnapshot,
    };
    use gpui_telegram_desktop::views::stage::stage_bars::TopBarUiAction;

    let mut stage = ConversationStage::new();
    stage.set_chat(10, "Muse Bot", "online", "MB", 0x0A84FF);
    stage.add_message(sample_text_msg(
        10,
        false,
        "操作执行步骤：\n1. 内置浏览器导航：https://mp.weixin.qq.com/\n2. 自动化交互",
    ));
    stage.add_message(sample_text_msg(11, true, "好的"));

    let runs = vec![
        SelectableTextRunSnapshot {
            run_index: 0,
            text: "操作执行步骤：".to_string(),
            prefix_sep: "",
        },
        SelectableTextRunSnapshot {
            run_index: 1,
            text: "内置浏览器导航：https://mp.weixin.qq.com/".to_string(),
            prefix_sep: "\n",
        },
        SelectableTextRunSnapshot {
            run_index: 2,
            text: "自动化交互".to_string(),
            prefix_sep: "\n",
        },
    ];
    let url_start = runs[1].text.find("https://").unwrap();
    let url_end = runs[1].text.len();

    // Partial selection of just the URL within run 1
    stage.text_selection = Some(MessageTextSelection {
        msg_id: 10,
        anchor: MessageTextCursor {
            run_index: 1,
            byte_offset: url_start,
        },
        head: MessageTextCursor {
            run_index: 1,
            byte_offset: url_end,
        },
        is_dragging: false,
        runs: runs.clone(),
    });
    assert!(stage.has_text_selection());
    assert_eq!(
        stage.selected_text_for_copy().as_deref(),
        Some("https://mp.weixin.qq.com/")
    );
    assert_eq!(
        stage.selected_text_for_message(10).as_deref(),
        Some("https://mp.weixin.qq.com/")
    );
    assert_eq!(stage.selected_text_for_message(11), None);

    // Multi-block backward selection from run 2 up into run 0
    stage.text_selection = Some(MessageTextSelection {
        msg_id: 10,
        anchor: MessageTextCursor {
            run_index: 2,
            byte_offset: "自动化".len(),
        },
        head: MessageTextCursor {
            run_index: 0,
            byte_offset: "操作".len(),
        },
        is_dragging: false,
        runs: runs.clone(),
    });
    assert_eq!(
        stage.selected_text_for_message(10).as_deref(),
        Some("执行步骤：\n内置浏览器导航：https://mp.weixin.qq.com/\n自动化")
    );

    // Server ID promotion preserves active selection cleanly
    stage.remap_message_id(10, 910);
    assert_eq!(stage.selected_text_for_message(10), None);
    assert_eq!(
        stage.selected_text_for_message(910).as_deref(),
        Some("执行步骤：\n内置浏览器导航：https://mp.weixin.qq.com/\n自动化")
    );

    // Entering multi-message select mode clears partial text selection
    stage.apply_topbar_action(TopBarUiAction::EnterSelectMode);
    assert!(!stage.has_text_selection());
    stage.apply_topbar_action(TopBarUiAction::ClearSelection);

    // Switching side-chat thread clears partial text selection
    stage.text_selection = Some(MessageTextSelection {
        msg_id: 910,
        anchor: MessageTextCursor {
            run_index: 0,
            byte_offset: 0,
        },
        head: MessageTextCursor {
            run_index: 0,
            byte_offset: "操作".len(),
        },
        is_dragging: false,
        runs: runs.clone(),
    });
    assert!(stage.has_text_selection());
    stage.append_and_focus_thread_tab("旁聊 #1");
    assert!(!stage.has_text_selection());

    // Deleting the selected message clears partial text selection
    stage.select_thread_with_messages(None);
    stage.text_selection = Some(MessageTextSelection {
        msg_id: 11,
        anchor: MessageTextCursor {
            run_index: 0,
            byte_offset: 0,
        },
        head: MessageTextCursor {
            run_index: 0,
            byte_offset: "好".len(),
        },
        is_dragging: false,
        runs: vec![SelectableTextRunSnapshot {
            run_index: 0,
            text: "好的".to_string(),
            prefix_sep: "",
        }],
    });
    assert_eq!(stage.selected_text_for_message(11).as_deref(), Some("好"));
    stage.delete_message(11);
    assert!(!stage.has_text_selection());
}

#[test]
fn selectable_text_word_ranges_and_non_overlapping_highlight_merging() {
    use gpui::{FontWeight, HighlightStyle, Hsla, rgba};
    use gpui_telegram_desktop::views::stage::selectable_text::{
        merge_selection_highlight, word_range_at,
    };

    let text = "已全程使用 (Fabushi) 完成!";
    let ob_pos = text.find("Fabushi").unwrap() + 2;
    assert_eq!(&text[word_range_at(text, ob_pos)], "Fabushi");

    let cjk_pos = "已全".len();
    assert_eq!(&text[word_range_at(text, cjk_pos)], "已全程使用");

    let r = word_range_at(text, 1);
    assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
    assert_eq!(&text[r], "已全程使用");

    let sample = "Hello bold world!";
    let mut bold = HighlightStyle::default();
    bold.font_weight = Some(FontWeight::BOLD);
    let sel_bg = Hsla::from(rgba(0x0A84FF48));

    let merged = merge_selection_highlight(sample, vec![(6..10, bold)], Some(3..13), sel_bg);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0].0, 3..6);
    assert_eq!(merged[0].1.font_weight, None);
    assert_eq!(merged[0].1.background_color, Some(sel_bg));
    assert_eq!(merged[1].0, 6..10);
    assert_eq!(merged[1].1.font_weight, Some(FontWeight::BOLD));
    assert_eq!(merged[1].1.background_color, Some(sel_bg));
    assert_eq!(merged[2].0, 10..13);
    assert_eq!(merged[2].1.font_weight, None);
    assert_eq!(merged[2].1.background_color, Some(sel_bg));
    for pair in merged.windows(2) {
        assert!(pair[0].0.end <= pair[1].0.start);
    }
}

#[test]
fn fullscreen_view_switches_between_bot_and_tabs_and_exits_to_split_view() {
    let mut sp = OpenBotRightSidePanelState::default();
    sp.open_new_tab_page();
    let term_id = sp.open_custom_tab(WorkspaceCustomTabKind::Terminal, true, resolve_user_home_dir());
    sp.enter_full_view();
    assert!(sp.state.open);
    assert!(sp.state.maximized);
    assert!(!sp.full_view_showing_bot);

    // Clicking Bot tab in Full View switches to full-width Bot chat while staying maximized
    sp.switch_full_view_to_bot();
    assert!(sp.state.open);
    assert!(sp.state.maximized);
    assert!(sp.full_view_showing_bot);

    // Clicking active tab switches back to workspace tab while staying maximized
    sp.switch_full_view_to_tabs();
    assert!(sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(term_id.as_str()));

    // From Bot tab in Full View, opening New Tab switches back to New Tab in Full View
    sp.switch_full_view_to_bot();
    assert!(sp.full_view_showing_bot);
    sp.open_new_tab_page();
    assert!(sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert!(sp.is_on_new_tab());

    // From Bot tab in Full View, clicking Terminal tab activates Terminal in Full View
    sp.switch_full_view_to_bot();
    assert!(sp.full_view_showing_bot);
    assert!(sp.select_custom_tab(&term_id));
    assert!(sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(term_id.as_str()));

    // Clicking "退出全屏视图" restores Split View (side panel stays open with the Terminal tab)
    sp.switch_full_view_to_bot();
    sp.exit_full_view();
    assert!(sp.state.open, "Split View must stay open after exiting Full View");
    assert!(!sp.state.maximized);
    assert!(!sp.full_view_showing_bot);
    assert_eq!(sp.active_custom_tab_id.as_deref(), Some(term_id.as_str()));
}

#[test]
fn real_os_pty_terminal_executes_interactive_shell_commands() {
    let home = resolve_user_home_dir();
    assert!(!home.is_empty());
    let shell = resolve_local_interactive_shell();
    assert!(!shell.is_empty());

    let output_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let exited = Arc::new(AtomicBool::new(false));
    let buf_cb = Arc::clone(&output_buf);
    let exited_cb = Arc::clone(&exited);

    let test_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let pty = SpawnedPty::spawn(
        test_shell,
        80,
        24,
        Some(&home),
        Arc::new(move |chunk: &[u8]| {
            if let Ok(mut b) = buf_cb.lock() {
                b.extend_from_slice(chunk);
            }
        }),
        Arc::new(move |_code| {
            exited_cb.store(true, Ordering::Release);
        }),
    )
    .expect("spawn genuine local OS PTY");

    assert!(pty.is_alive(), "OS PTY child shell should be running");
    pty.write_all(b"echo REAL_MUSE_PTY_OK\r")
        .expect("write command into OS PTY");

    let pal = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let mut view = RemoteTerminalView::new_local_pty(
        pal,
        "zh-CN",
        "test-pty-1".to_string(),
        "终端",
        test_shell.to_string(),
        home,
        80,
        24,
    );
    assert!(view.embedded_single_tab);
    assert!(view.is_focused);

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut found = false;
    while Instant::now() < deadline {
        let bytes = {
            let mut b = output_buf.lock().unwrap();
            std::mem::take(&mut *b)
        };
        if !bytes.is_empty() {
            view.feed_session_output("test-pty-1", &bytes);
            if view.extract_recent_screen_text(20).contains("REAL_MUSE_PTY_OK") {
                found = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let _ = pty.kill();
    assert!(
        found,
        "expected genuine OS PTY stdout in RemoteTerminalView, got:\n{}",
        view.extract_recent_screen_text(24)
    );
}

const MUSE_HEADLESS_CHILD_ENV: &str = "MUSE_UI_ALIGN_HEADLESS_CHILD";
const MUSE_HEADLESS_TARGET_ENV: &str = "MUSE_UI_ALIGN_HEADLESS_TARGET";

fn dispatch_muse_headless_target(target: &str) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match target_owned.as_str() {
                        "headless_appshell_floating_profile_card_lazy_sidechat_and_fullview_pty" => {
                            body_headless_muse_v2018_end_to_end(cx);
                        }
                        "test_v2024_bot_profile_muse_categories_openbot_logic_and_no_browser_layout" => {
                            body_v2024_bot_profile_muse_openbot_layout(cx);
                        }
                        "test_v2024_app_shell_profile_flight_hover_edit_modal_and_optimistic_sync_e2e" => {
                            body_v2024_app_shell_profile_flight_e2e(cx);
                        }
                        "test_v2027_headless_reply_button_composer_flow_and_beside_actions_e2e" => {
                            body_v2027_headless_reply_and_beside_actions_e2e(cx);
                        }
                        "test_v2030_headless_bot_profile_tabs_compact_and_drag_fullscreen_e2e" => {
                            body_v2030_headless_bot_profile_tabs_compact_and_drag_fullscreen_e2e(cx);
                        }
                        "test_v218_bot_avatar_modal_draft_only_cancel_and_atomic_save_e2e" => {
                            body_v218_bot_avatar_modal_draft_only_cancel_and_atomic_save_e2e(cx);
                        }
                        "test_v218_bot_avatar_legacy_server_shape_override_persistence_e2e" => {
                            body_v218_bot_avatar_legacy_server_shape_override_persistence_e2e(cx);
                        }
                        other => panic!("unknown muse headless target: {other}"),
                    }
                }));
                match inner {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("panic");
                        eprintln!("[muse headless panic] {target_owned}: {msg}");
                        std::process::exit(101);
                    }
                }
            });
    }));
    if let Err(payload) = outer {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("panic");
        eprintln!("[muse headless outer panic] {target}: {msg}");
        std::process::exit(101);
    }
    std::process::exit(0);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_MUSE_ALIGN_HEADLESS_ENTRY: extern "C" fn() = macos_muse_align_headless_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_muse_align_headless_entry() {
    if std::env::var(MUSE_HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        if let Ok(target) = std::env::var(MUSE_HEADLESS_TARGET_ENV) {
            dispatch_muse_headless_target(&target);
        }
    }
}

fn run_muse_headless_subprocess(test_fn_name: &str) {
    if std::env::var(MUSE_HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        dispatch_muse_headless_target(test_fn_name);
    }
    let cfg_dir = TempDir::new().expect("muse headless config tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let output = std::process::Command::new(exe)
        .env(MUSE_HEADLESS_CHILD_ENV, "1")
        .env(MUSE_HEADLESS_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact")
        .arg(test_fn_name)
        .arg("--nocapture")
        .output()
        .expect("spawn muse headless gpui child");
    assert!(
        output.status.success(),
        "muse headless gpui child failed for {test_fn_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn headless_appshell_floating_profile_card_lazy_sidechat_and_fullview_pty() {
    run_muse_headless_subprocess(
        "headless_appshell_floating_profile_card_lazy_sidechat_and_fullview_pty",
    );
}

fn body_headless_muse_v2018_end_to_end(cx: &mut App) {
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // Seed a Bot conversation on stage + inspector
    let stage_ent = shell.read(cx).stage.clone();
    let insp_ent = shell.read(cx).inspector.clone();
    stage_ent.update(cx, |st, scx| {
        st.set_chat(777, "Muse", "online", "MU", 0x0A84FF);
        st.is_bot_chat = true;
        st.add_message(sample_text_msg(1, true, "Main message"));
        scx.notify();
    });
    insp_ent.update(cx, |insp, icx| {
        insp.profile.is_bot = true;
        insp.profile.name = "Muse".to_string();
        insp.profile.username = "@muse_bot".to_string();
        icx.notify();
    });

    // 1. Clicking centered Muse avatar (`ToggleProfilePopover`) MUST open & keep floating profile card open
    //    even after `observe(&self.stage)` runs (regression guard for v2.0.17 observer clobber bug).
    stage_ent.update(cx, |st, scx| {
        st.handle_topbar_action(TopBarUiAction::ToggleProfilePopover, scx);
    });
    assert!(
        stage_ent.read(cx).profile_popover_open,
        "stage.profile_popover_open must remain true after stage observer runs"
    );
    assert!(
        insp_ent.read(cx).floating_card_mode,
        "inspector.floating_card_mode must remain true"
    );
    assert!(
        insp_ent.read(cx).is_open,
        "inspector.is_open must NOT be clobbered to false by stage observer"
    );
    assert!(
        !shell.read(cx).is_unified_side_panel_open(),
        "floating profile card must not hijack right sidebar"
    );

    // Clicking avatar again closes floating profile card cleanly
    stage_ent.update(cx, |st, scx| {
        st.handle_topbar_action(TopBarUiAction::ToggleProfilePopover, scx);
    });
    assert!(!stage_ent.read(cx).profile_popover_open);
    assert!(!insp_ent.read(cx).is_open);
    assert!(!insp_ent.read(cx).floating_card_mode);

    // 2. Clicking `+` in 旁聊 (`TopBarUiAction::NewThread`) opens blank lazy draft without creating a tab
    stage_ent.update(cx, |st, scx| {
        st.handle_topbar_action(TopBarUiAction::NewThread, scx);
    });
    assert!(stage_ent.read(cx).draft_side_chat);
    assert!(stage_ent.read(cx).thread_tabs.is_empty());
    assert!(stage_ent.read(cx).messages.is_empty());

    // First outgoing message materializes the side chat automatically
    stage_ent.update(cx, |st, scx| {
        st.add_message(sample_text_msg(2, true, "新话题第一条消息"));
        scx.notify();
    });
    assert!(!stage_ent.read(cx).draft_side_chat);
    assert_eq!(stage_ent.read(cx).thread_tabs.len(), 1);
    assert_eq!(
        stage_ent.read(cx).active_thread_label(),
        Some("新话题第一条消息")
    );

    // 3. Real OS PTY Terminal tab + Fullscreen Bot <-> Tabs switching + Exit -> Split View
    shell.update(cx, |s, cx| {
        s.open_side_panel_custom_tab(WorkspaceCustomTabKind::Terminal, cx);
        assert_eq!(s.bot_fusion.side_terminal_sessions.len(), 1);
        assert!(s.active_focused_side_terminal_id(cx).is_some());

        // Enter Full View -> switch to Bot -> switch back to Terminal tab -> Exit to Split View
        s.toggle_unified_side_panel_maximize(cx);
        assert!(s.bot_fusion.side_panel.state.maximized);
        assert!(!s.bot_fusion.side_panel.full_view_showing_bot);

        s.switch_full_view_to_bot(cx);
        assert!(s.bot_fusion.side_panel.state.maximized);
        assert!(s.bot_fusion.side_panel.full_view_showing_bot);
        assert!(
            s.active_focused_side_terminal_id(cx).is_none(),
            "terminal must blur when switching to Bot in Full View"
        );

        s.switch_full_view_to_tabs(cx);
        assert!(s.bot_fusion.side_panel.state.maximized);
        assert!(!s.bot_fusion.side_panel.full_view_showing_bot);
        assert!(
            s.active_focused_side_terminal_id(cx).is_some(),
            "terminal must refocus when switching back to Terminal tab in Full View"
        );

        s.exit_unified_side_panel_full_view(cx);
        assert!(
            s.is_unified_side_panel_open(),
            "exiting Full View must restore Split View with right sidebar open"
        );
        assert!(!s.bot_fusion.side_panel.state.maximized);
        assert!(!s.bot_fusion.side_panel.full_view_showing_bot);

        // Clean up spawned PTY before process exit
        s.bot_fusion.kill_all_side_terminals();
    });
}

fn sample_bot_snapshot(chat_id: u64, title: &str) -> ProfileAvatarSnapshot {
    ProfileAvatarSnapshot {
        chat_id,
        title: title.to_string(),
        initials: "MU".to_string(),
        avatar_url: None,
        active_fabushi_bot: None,
        is_bot: true,
        is_group: false,
        group_member_tiles: Vec::new(),
        group_member_briefs: Vec::new(),
        bot_activity_state: "idle".to_string(),
        custom_photo: None,
        style_flat: false,
        expression: BloubExpression::ALL[0],
        avatar_color: 0x0A84FF,
    }
}

#[test]
fn test_v2024_edge_docked_profile_avatar_flight_geometry_and_reversal() {
    let mut motion = ProfileCardMotionState::default();
    let t0 = Instant::now();
    let stage_w = 960.0_f32;

    // 1. Initial closed frame: header avatar visible, no flying overlay, resting at center.
    let closed_frame = motion.compute_frame(stage_w, t0);
    assert_eq!(closed_frame.phase, ProfileCardMotionPhase::Closed);
    assert!(!closed_frame.show_flying_avatar);
    assert!(!closed_frame.hide_stage_header_avatar);
    assert!(!closed_frame.hide_card_hero_avatar);
    assert!((closed_frame.avatar_center_x - stage_w * 0.5).abs() < 0.01);
    assert!((closed_frame.avatar_size_px - PROFILE_HEADER_AVATAR_PX).abs() < 0.01);

    // 2. Begin open: avatar launches from exact stage center (50px) toward right-edge panel hero (76px).
    let gen1 = motion.begin_open(sample_bot_snapshot(777, "Muse"), t0);
    assert!(gen1 >= 1);
    assert_eq!(motion.phase, ProfileCardMotionPhase::Opening);

    let start_f = motion.compute_frame(stage_w, t0);
    assert!(start_f.show_flying_avatar);
    assert!(start_f.hide_stage_header_avatar);
    assert!(start_f.hide_card_hero_avatar);
    assert!((start_f.avatar_center_x - stage_w * 0.5).abs() < 0.01);
    assert!((start_f.avatar_top_y - PROFILE_HEADER_AVATAR_TOP_Y).abs() < 0.01);
    assert!((start_f.avatar_size_px - PROFILE_HEADER_AVATAR_PX).abs() < 0.01);
    assert!((start_f.edge_inset_px - PROFILE_CARD_EDGE_INSET_PX).abs() < 0.01);

    // 3. Mid-flight: avatar moves strictly rightward, scales up smoothly, card slides in from right edge.
    let t_mid = t0 + Duration::from_millis(PROFILE_OPEN_ANIM_MS / 2);
    let mid_f = motion.compute_frame(stage_w, t_mid);
    let expected_end_x = stage_w - PROFILE_CARD_EDGE_INSET_PX - PROFILE_CARD_DEFAULT_WIDTH_PX * 0.5;
    assert!(mid_f.avatar_center_x > stage_w * 0.5 + 10.0);
    assert!(mid_f.avatar_center_x < expected_end_x);
    assert!(mid_f.avatar_size_px > PROFILE_HEADER_AVATAR_PX);
    assert!(mid_f.avatar_size_px < PROFILE_HERO_AVATAR_PX);
    assert!(mid_f.card_opacity > 0.5 && mid_f.card_opacity < 1.0);
    assert!(mid_f.card_slide_x > 0.0 && mid_f.card_slide_x < 38.0);

    // 4. Mid-flight reversal (click outside halfway through Opening): smoothly returns without teleporting.
    let gen_rev = motion.begin_close(None, t_mid).expect("must enter Closing");
    assert!(gen_rev > gen1);
    assert_eq!(motion.phase, ProfileCardMotionPhase::Closing);
    let rev_start_f = motion.compute_frame(stage_w, t_mid);
    assert!(
        (rev_start_f.avatar_center_x - mid_f.avatar_center_x).abs() < 0.5,
        "reversing mid-flight must start from current position without snapping"
    );
    let t_rev_done = t_mid + Duration::from_millis(PROFILE_CLOSE_ANIM_MS + 10);
    assert!(motion.finish_if_due(t_rev_done));
    assert_eq!(motion.phase, ProfileCardMotionPhase::Closed);
    assert!(motion.avatar_snapshot.is_none());

    // 5. Full open -> settle into Open -> full close -> settle back to center Closed.
    let t1 = t_rev_done;
    motion.begin_open(sample_bot_snapshot(777, "Muse"), t1);
    let t1_done = t1 + Duration::from_millis(PROFILE_OPEN_ANIM_MS + 5);
    assert!(motion.finish_if_due(t1_done));
    assert_eq!(motion.phase, ProfileCardMotionPhase::Open);
    let open_f = motion.compute_frame(stage_w, t1_done);
    assert!(!open_f.show_flying_avatar);
    assert!(open_f.hide_stage_header_avatar);
    assert!(!open_f.hide_card_hero_avatar);
    assert!((open_f.avatar_center_x - expected_end_x).abs() < 0.01);
    assert!(
        (open_f.avatar_top_y
            - (PROFILE_CARD_EDGE_INSET_PX + PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD))
            .abs()
            < 0.01
    );
    assert!((open_f.avatar_size_px - PROFILE_HERO_AVATAR_PX).abs() < 0.01);
    assert!((open_f.card_slide_x - 0.0).abs() < 0.01);
    assert!((open_f.card_opacity - 1.0).abs() < 0.01);

    // Close from Open: flies back to center topbar position.
    motion.begin_close(Some(sample_bot_snapshot(777, "Muse")), t1_done);
    assert_eq!(motion.phase, ProfileCardMotionPhase::Closing);
    let close_mid = motion.compute_frame(
        stage_w,
        t1_done + Duration::from_millis(PROFILE_CLOSE_ANIM_MS / 2),
    );
    assert!(close_mid.show_flying_avatar);
    assert!(close_mid.hide_stage_header_avatar);
    assert!(close_mid.avatar_center_x > stage_w * 0.5);
    assert!(close_mid.avatar_center_x < expected_end_x);

    // Cancel immediately (chat switch / side panel open) snaps cleanly to Closed.
    motion.cancel();
    assert_eq!(motion.phase, ProfileCardMotionPhase::Closed);
    assert!(motion.avatar_snapshot.is_none());
}

#[test]
fn test_v2024_bot_profile_muse_categories_openbot_logic_and_no_browser_layout() {
    run_muse_headless_subprocess(
        "test_v2024_bot_profile_muse_categories_openbot_logic_and_no_browser_layout",
    );
}

fn body_v2024_bot_profile_muse_openbot_layout(cx: &mut App) {
    let pal = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let insp = cx.new(|_| ContextInspector::new());
    let sample_bot = FabushiBotSummaryDto {
        bot_user_id: 9001,
        owner_user_id: 42,
        agent_id: "muse-agent".to_string(),
        username: "muse_bot".to_string(),
        display_name: "Muse".to_string(),
        title: "Personal AI Partner".to_string(),
        description: "Helps plan schedules and research".to_string(),
        avatar_shape: "bloub".to_string(),
        avatar_color: "#22C55E".to_string(),
        preferred_model: "claude-opus-4-6".to_string(),
        companion_chat_id: Some(777),
        ..Default::default()
    };

    insp.update(cx, |i, icx| {
        i.is_open = true;
        i.floating_card_mode = true;
        i.embedded_in_side_panel = false;
        i.profile.is_bot = true;
        i.profile.is_viewer_owner = true;
        i.profile.bot_id = 9001;
        i.profile.name = "Muse".to_string();
        i.profile.username = "@muse_bot".to_string();
        i.set_active_fabushi_bot(Some(sample_bot.clone()));

        // Layout metrics: floating edge-docked profile card uses 76px hero, embedded uses 62px.
        let floating_layout = compute_openbot_bot_settings_layout(i, &pal);
        assert!(floating_layout.mounted);
        assert_eq!(floating_layout.hero_avatar_px, PROFILE_HERO_AVATAR_PX);
        assert_eq!(floating_layout.host, "floating_profile_card");

        i.floating_card_mode = false;
        i.embedded_in_side_panel = true;
        let embedded_layout = compute_openbot_bot_settings_layout(i, &pal);
        assert_eq!(embedded_layout.hero_avatar_px, 62.0);
        assert_eq!(embedded_layout.host, "side_panel_assistant_settings");
        i.embedded_in_side_panel = false;
        i.floating_card_mode = true;

        // Hover-only edit pencil flag defaults to false and resets on close().
        assert!(!i.hero_avatar_hovered);
        i.hero_avatar_hovered = true;
        assert!(i.hero_avatar_hovered);

        // Clicking edit pencil opens Dot-style Bot Identity & Avatar edit modal with seeded drafts.
        assert!(!i.avatar_editor_open);
        i.open_bot_identity_avatar_editor(icx);
        assert!(i.avatar_editor_open);
        assert_eq!(i.bot_draft_name, "Muse");
        assert_eq!(i.bot_draft_title, "Personal AI Partner");
        assert_eq!(i.bot_draft_description, "Helps plan schedules and research");
        i.close_bot_identity_avatar_editor();
        assert!(!i.avatar_editor_open);

        // Muse 3-tab categorization (0=ListTasks, 1=ShieldCheck, 2=Fingerprint) + OpenBot logic.
        i.bot_profile_card_tab = 1;
        i.bot_access_level = "workspace".to_string();
        i.request_bot_access_level_change("full");
        assert_eq!(
            i.bot_pending_access_level.as_deref(),
            Some("full"),
            "widening permission from workspace to full must trigger OpenBot confirmation guard"
        );
        assert_eq!(i.bot_access_level, "workspace");
        i.confirm_pending_access_level_change();
        assert_eq!(i.bot_access_level, "full");
        assert!(i.bot_pending_access_level.is_none());

        // All OpenBot settings subpages open and navigate back cleanly.
        for subpage in [
            OpenBotSettingsSubpage::Routines,
            OpenBotSettingsSubpage::Workflows,
            OpenBotSettingsSubpage::Usage,
            OpenBotSettingsSubpage::BackupModels,
            OpenBotSettingsSubpage::Folders,
            OpenBotSettingsSubpage::Advanced,
            OpenBotSettingsSubpage::Instructions,
            OpenBotSettingsSubpage::Memories,
            OpenBotSettingsSubpage::Skills,
            OpenBotSettingsSubpage::DataTables,
            OpenBotSettingsSubpage::SharedMedia,
        ] {
            let _ = i.open_bot_subpage(subpage);
            assert_eq!(i.openbot_subpage, Some(subpage));
            assert!(i.navigate_back_subpage());
            assert!(i.openbot_subpage.is_none());
        }

        // Closing resets hover, hidden hero, and modal states cleanly.
        i.hero_avatar_hovered = true;
        i.floating_hero_avatar_hidden = true;
        i.open_bot_identity_avatar_editor(icx);
        i.close();
        assert!(!i.hero_avatar_hovered);
        assert!(!i.floating_hero_avatar_hidden);
        assert!(!i.avatar_editor_open);
    });
}

#[test]
fn test_v2024_app_shell_profile_flight_hover_edit_modal_and_optimistic_sync_e2e() {
    run_muse_headless_subprocess(
        "test_v2024_app_shell_profile_flight_hover_edit_modal_and_optimistic_sync_e2e",
    );
}

fn body_v2024_app_shell_profile_flight_e2e(cx: &mut App) {
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    let stage_ent = shell.read(cx).stage.clone();
    let insp_ent = shell.read(cx).inspector.clone();
    let sidebar_ent = shell.read(cx).sidebar.clone();

    let bot_dto = FabushiBotSummaryDto {
        bot_user_id: 9002,
        owner_user_id: 42,
        agent_id: "dot-bot".to_string(),
        username: "dot_bot".to_string(),
        display_name: "Dot".to_string(),
        title: "AI Friend".to_string(),
        description: "Remembers what matters".to_string(),
        avatar_shape: "circle".to_string(),
        avatar_color: "#22C55E".to_string(),
        companion_chat_id: Some(888),
        ..Default::default()
    };

    shell.update(cx, |s, scx| {
        s.miniapps.fabushi_bots.push(bot_dto.clone());
        s.sidebar.update(scx, |sb, sbcx| {
            sb.append_plush_bot_dialog(888, "Dot", "dot-bot", "circle", "#22C55E");
            sb.active_chat_id = Some(888);
            sbcx.notify();
        });
        s.stage.update(scx, |st, stcx| {
            st.set_chat(888, "Dot", "online", "DO", 0x22C55E);
            st.is_bot_chat = true;
            st.set_active_fabushi_bot(Some(bot_dto.clone()));
            stcx.notify();
        });
        s.inspector.update(scx, |insp, icx| {
            insp.profile.is_bot = true;
            insp.profile.is_viewer_owner = true;
            insp.profile.bot_id = 9002;
            insp.profile.name = "Dot".to_string();
            insp.profile.username = "@dot_bot".to_string();
            insp.set_active_fabushi_bot(Some(bot_dto.clone()));
            icx.notify();
        });
    });

    // 1. Clicking centered bot avatar starts Opening flight & hides topbar avatar (no duplicate).
    stage_ent.update(cx, |st, scx| {
        st.handle_topbar_action(TopBarUiAction::ToggleProfilePopover, scx);
    });
    assert!(stage_ent.read(cx).profile_popover_open);
    assert!(stage_ent.read(cx).profile_avatar_transition_hidden);
    assert!(insp_ent.read(cx).is_open);
    assert!(insp_ent.read(cx).floating_card_mode);
    assert_eq!(
        shell.read(cx).bot_fusion.profile_card_motion.phase,
        ProfileCardMotionPhase::Opening
    );

    // 2. Open Dot-style edit modal & optimistically update bot name/avatar across all views.
    insp_ent.update(cx, |insp, icx| {
        insp.open_bot_identity_avatar_editor(icx);
    });
    assert!(insp_ent.read(cx).avatar_editor_open);

    let mut updated_bot = bot_dto.clone();
    updated_bot.display_name = "Nova".to_string();
    updated_bot.avatar_shape = "star".to_string();
    updated_bot.avatar_color = "#FF6B6B".to_string();
    shell.update(cx, |s, scx| {
        if let Some(slot) = s
            .miniapps
            .fabushi_bots
            .iter_mut()
            .find(|b| b.bot_user_id == 9002)
        {
            *slot = updated_bot.clone();
        }
        s.apply_fabushi_bot_identity_to_views(&updated_bot, scx);
    });
    assert_eq!(stage_ent.read(cx).chat_title, "Nova");
    assert_eq!(
        sidebar_ent
            .read(cx)
            .dialogs
            .iter()
            .find(|d| d.id == 888)
            .map(|d| d.peer_name.as_str()),
        Some("Nova")
    );
    assert_eq!(
        insp_ent
            .read(cx)
            .active_fabushi_bot
            .as_ref()
            .map(|b| b.display_name.as_str()),
        Some("Nova")
    );

    // 3. Close button inside floating profile card emits CloseFloatingProfileCard -> Closing return flight.
    insp_ent.update(cx, |insp, icx| {
        insp.close_bot_identity_avatar_editor();
        insp.pending_openbot_action = Some(OpenBotInspectorAction::CloseFloatingProfileCard);
        icx.notify();
    });
    shell.update(cx, |s, scx| {
        s.drain_and_handle_openbot_inspector_action(scx);
    });
    assert!(!stage_ent.read(cx).profile_popover_open);
    assert!(!insp_ent.read(cx).is_open);
    assert_eq!(
        shell.read(cx).bot_fusion.profile_card_motion.phase,
        ProfileCardMotionPhase::Closing
    );
    assert!(
        stage_ent.read(cx).profile_avatar_transition_hidden,
        "header avatar must stay hidden during Closing return flight until avatar lands"
    );
    assert_eq!(
        shell
            .read(cx)
            .bot_fusion
            .profile_card_motion
            .avatar_snapshot
            .as_ref()
            .map(|snap| snap.title.as_str()),
        Some("Nova"),
        "closing flight snapshot must carry the newly saved bot name & avatar"
    );

    // 4. Immediate cancellation (chat switch / side panel open) snaps cleanly to Closed.
    shell.update(cx, |s, scx| {
        s.cancel_floating_profile_card_immediately(scx);
    });
    assert_eq!(
        shell.read(cx).bot_fusion.profile_card_motion.phase,
        ProfileCardMotionPhase::Closed
    );
    assert!(!stage_ent.read(cx).profile_avatar_transition_hidden);
}

#[test]
fn test_v2027_beside_message_actions_layout_and_openbot_typography() {
    use gpui_telegram_desktop::app::preferences::{AppPreferences, OPENBOT_DEFAULT_FONT_SIZE_PX};
    use gpui_telegram_desktop::views::stage::stage_bubble::{
        BubbleGroupLayout, OPENBOT_BESIDE_ACTIONS_RESERVE_PX, compute_openbot_bubble_layout,
    };

    assert_eq!(OPENBOT_DEFAULT_FONT_SIZE_PX, 15);
    assert_eq!(AppPreferences::default().appearance.font_size, 15);
    assert!(AppPreferences::default().appearance.openbot_typography_migrated);
    assert_eq!(TdesktopThemePalette::default().font_size_px, 15);
    assert!(OPENBOT_BESIDE_ACTIONS_RESERVE_PX >= 88.0);

    let ob_dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let ob_light = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Day, 0, 15, 16);
    let classic = TdesktopThemePalette::build(TdesktopThemeMode::Classic, 0, 15, 16);
    let grp = BubbleGroupLayout {
        attached_to_prev: false,
        attached_to_next: false,
        show_sender_name: false,
        show_bottom_avatar: true,
        show_tail: false,
        reserve_avatar_column: false,
    };
    let incoming = sample_text_msg(101, false, "测试消息");
    let outgoing = sample_text_msg(102, true, "收到");
    assert!(compute_openbot_bubble_layout(&incoming, grp, true, false, &ob_dark, "zh-CN").actions_beside);
    assert!(compute_openbot_bubble_layout(&outgoing, grp, true, false, &ob_light, "zh-CN").actions_beside);
    assert!(!compute_openbot_bubble_layout(&incoming, grp, true, false, &classic, "zh-CN").actions_beside);

    // Legacy untouched font_size=13 JSON migrates automatically to OpenBot 15px,
    // while custom user sizes (e.g., 17px) and post-migration explicit 13px stay untouched.
    let tmp = TempDir::new().expect("prefs temp dir");
    let legacy_json = r#"{
        "theme_mode": "dark",
        "notifications": {
            "enabled": true, "sound_enabled": true, "private_chats": true,
            "groups": true, "channels": false, "flash_taskbar": true,
            "badge_count_messages": true, "include_muted_in_badge": false
        },
        "auto_download": { "photos": true, "videos": true, "files": false, "max_file_size_mb": 10 },
        "appearance": {
            "theme_mode": "dark", "chat_preset": "Day", "font_size": 13,
            "animations_enabled": true, "send_on_enter": true,
            "suggest_stickers_by_emoji": true, "loop_animated_stickers": true,
            "blur_wallpaper": false
        },
        "localization": { "language_code": "zh-CN" },
        "interface_scale_pct": 100,
        "power_saving_enabled": false
    }"#;
    std::fs::write(tmp.path().join("preferences.json"), legacy_json).unwrap();
    let migrated = AppPreferences::load_from_dir(tmp.path()).expect("load legacy prefs");
    assert_eq!(migrated.appearance.font_size, 15);
    assert!(migrated.appearance.openbot_typography_migrated);

    let custom_json = legacy_json.replace("\"font_size\": 13", "\"font_size\": 17");
    std::fs::write(tmp.path().join("preferences.json"), custom_json).unwrap();
    let custom = AppPreferences::load_from_dir(tmp.path()).expect("load custom prefs");
    assert_eq!(custom.appearance.font_size, 17);
    assert!(custom.appearance.openbot_typography_migrated);

    let mut explicit_small = AppPreferences::default();
    explicit_small.appearance.font_size = 13;
    explicit_small.save_to_dir(tmp.path()).unwrap();
    let reloaded = AppPreferences::load_from_dir(tmp.path()).expect("reload explicit 13");
    assert_eq!(reloaded.appearance.font_size, 13);
    assert!(reloaded.appearance.openbot_typography_migrated);
}

#[test]
fn test_v2027_composer_multiline_wrap_scroll_navigation_and_highlights() {
    use gpui_telegram_desktop::views::composer::composer_ui::build_composer_text_highlights;

    let mut composer = CanonicalComposer::new();
    composer.measured_editor_width.set(360.0);

    // Long Chinese + URL paragraph wraps to multiple visual lines and activates OpenBot scroll
    let long_input = "晨间简报 | 11月28日，过去一天重点报道\n\n\
        1. 英伟达据报暂停向东南亚四国交付 AI 服务器，新出口合规要求令区域算力项目承压。[TNGlobal](https://technode.global/2026/11/27/nvidia-said-to-halt-server-shipments-to-four-se-asian-countries-amid-tighter-us-export-controls-report/)\n\
        2. 智谱与月之暗面模型开发面临算力和蒸馏限制，旗舰模型发布节奏可能放缓。\n\
        3. 铠侠与英伟达测试用 SSD 扩展 GPU 可访问的数据容量，探索缓解 AI 内存瓶颈。";
    composer.set_text(long_input);
    assert!(
        composer.estimate_wrapped_visual_lines() >= 7,
        "expected >= 7 wrapped visual lines for long Chinese+URL text, got {}",
        composer.estimate_wrapped_visual_lines()
    );
    assert!(
        composer.is_openbot_editor_scrollable(),
        "long multi-line input must activate OpenBot 136px vertical scrolling"
    );

    // Multiline up/down & click byte positioning across UTF-8/CJK lines
    composer.set_text("第一行内容\n第二行测试\n第三行");
    assert_eq!(composer.ime_machine.cursor_index, composer.text().len());
    composer.editor.move_up(&mut composer.ime_machine, false);
    assert_eq!(
        &composer.text()[..composer.ime_machine.cursor_index],
        "第一行内容\n第二行"
    );
    composer.editor.move_up(&mut composer.ime_machine, false);
    assert_eq!(
        &composer.text()[..composer.ime_machine.cursor_index],
        "第一行"
    );
    composer.editor.move_down(&mut composer.ime_machine, false);
    assert_eq!(
        &composer.text()[..composer.ime_machine.cursor_index],
        "第一行内容\n第二行"
    );
    let click_target = "第一行".len();
    composer
        .editor
        .set_cursor_byte(&mut composer.ime_machine, click_target, false);
    assert_eq!(composer.ime_machine.cursor_index, click_target);

    // Non-overlapping highlight merging across inline chips + IME preedit + selection
    let pal = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);
    let before = "Hello @[Alice](agent:1) ";
    let preedit = "nihao";
    let after = " $skill:weather end";
    let display = format!("{before}{preedit}{after}");
    let highlights = build_composer_text_highlights(
        &display,
        before.len(),
        preedit.len(),
        Some((4, before.len() + 8)),
        true,
        &pal,
    );
    assert!(!highlights.is_empty());
    for (range, _) in &highlights {
        assert!(range.start < range.end);
        assert!(display.is_char_boundary(range.start));
        assert!(display.is_char_boundary(range.end));
    }
    for pair in highlights.windows(2) {
        assert!(pair[0].0.end <= pair[1].0.start);
    }

    // Clear resets sticky expansion and measured height
    composer.wrapped_expanded_sticky = true;
    composer.measured_editor_height.set(160.0);
    composer.clear();
    assert!(!composer.wrapped_expanded_sticky);
    assert_eq!(composer.measured_editor_height.get(), 0.0);
    assert_eq!(composer.estimate_wrapped_visual_lines(), 1);
    assert!(!composer.is_openbot_editor_scrollable());
}

#[test]
fn test_v2027_headless_reply_button_composer_flow_and_beside_actions_e2e() {
    run_muse_headless_subprocess(
        "test_v2027_headless_reply_button_composer_flow_and_beside_actions_e2e",
    );
}

fn body_v2027_headless_reply_and_beside_actions_e2e(cx: &mut App) {
    use gpui_telegram_desktop::views::stage::stage_bubble::BubbleUiAction;
    use gpui_telegram_desktop::views::stage::stage_context_menu::ContextMenuAction;

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    let stage_ent = shell.read(cx).stage.clone();
    let composer_ent = shell.read(cx).composer.clone();

    shell.update(cx, |s, scx| {
        s.sidebar.update(scx, |sb, sbcx| {
            sb.append_plush_bot_dialog(777, "Muse", "muse-bot", "circle", "#7C3AED");
            sb.active_chat_id = Some(777);
            sbcx.notify();
        });
        s.stage.update(scx, |st, stcx| {
            st.set_chat(777, "Muse", "online", "MU", 0x7C3AED);
            st.lang_id = "zh-CN".to_string();
            st.is_bot_chat = true;
            st.add_message(MessageItemModel {
                id: 5001,
                sender_id: 777,
                sender_name: "Muse".to_string(),
                avatar_initials: "MU".to_string(),
                avatar_color: 0x7C3AED,
                direction: MessageDirection::Incoming,
                timestamp: "21:08".to_string(),
                delivery_status: DeliveryStatus::Read,
                reply_to: None,
                reactions: vec![],
                content: MessageContent::Text {
                    text: "第一行摘要内容\n第二行详细补充".to_string(),
                    is_edited: false,
                },
                bot_keyboard: None,
                is_pinned: false,
            });
            stcx.notify();
        });
        s.composer.update(scx, |c, ccx| {
            c.is_input_focused = false;
            ccx.notify();
        });
    });

    // 1. Clicking Reply button on message 5001 notifies stage, and AppShell's live observer
    // immediately drains stage.pending_reply into composer.replying_to and focuses the composer.
    stage_ent.update(cx, |st, stcx| {
        st.handle_bubble_action(
            BubbleUiAction::Context(ContextMenuAction::Reply(5001)),
            stcx,
        );
    });
    assert!(
        stage_ent.read(cx).pending_reply.is_none(),
        "AppShell's live observer must drain stage.pending_reply into composer immediately"
    );
    let replying = composer_ent
        .read(cx)
        .replying_to
        .clone()
        .expect("composer.replying_to must be populated after clicking Reply");
    assert_eq!(replying.0, 5001);
    assert_eq!(replying.1, "Muse");
    assert_eq!(replying.2, "第一行摘要内容");
    assert!(
        composer_ent.read(cx).is_input_focused,
        "clicking Reply must immediately focus the composer input"
    );

    // 2. Opening More context menu keeps hover actions visible on that row.
    stage_ent.update(cx, |st, stcx| {
        st.handle_bubble_action(
            BubbleUiAction::OpenContextMenu(5001, gpui::point(gpui::px(220.0), gpui::px(180.0))),
            stcx,
        );
    });
    assert!(
        stage_ent.read(cx).is_message_row_hovered(5001),
        "opening More menu must keep beside action row visible"
    );

    // 3. First Escape dismisses the open context menu; second Escape cancels the active reply banner.
    shell.update(cx, |s, scx| {
        assert!(s.handle_non_char_key("escape", false, scx));
    });
    assert!(
        stage_ent.read(cx).active_context_menu.is_none(),
        "first Escape must close the open context menu"
    );
    assert!(
        composer_ent.read(cx).replying_to.is_some(),
        "closing the context menu must preserve active reply banner"
    );
    shell.update(cx, |s, scx| {
        assert!(s.handle_non_char_key("escape", false, scx));
    });
    assert!(
        composer_ent.read(cx).replying_to.is_none(),
        "second Escape must cancel active reply banner"
    );

    // 4. Re-clicking Reply and sending attaches reply_to to the outgoing message and clears replying_to.
    stage_ent.update(cx, |st, stcx| {
        st.handle_bubble_action(
            BubbleUiAction::Context(ContextMenuAction::Reply(5001)),
            stcx,
        );
    });
    shell.update(cx, |s, scx| {
        s.session_sync.session_token = Some("test-session-token".to_string());
        s.session_sync.user_id = Some(42);
        s.handle_stage_pending_actions(scx);
        s.composer.update(scx, |c, ccx| {
            c.set_text("好的，继续处理");
            c.submit_primary();
            ccx.notify();
        });
        s.handle_composer_pending_actions(scx);
    });
    assert!(
        composer_ent.read(cx).replying_to.is_none(),
        "sending must clear composer.replying_to"
    );
    let sent_msg = stage_ent
        .read(cx)
        .messages
        .last()
        .cloned()
        .expect("optimistic outgoing reply message must be added to stage");
    assert_eq!(sent_msg.direction, MessageDirection::Outgoing);
    let attached_reply = sent_msg
        .reply_to
        .expect("outgoing message must carry reply_to reference");
    assert_eq!(attached_reply.message_id, 5001);
    assert_eq!(attached_reply.sender_name, "Muse");
    assert_eq!(attached_reply.snippet, "第一行摘要内容");
}

#[test]
fn test_v2030_bot_profile_dot_sizing_compact_transform_and_category_tooltips() {
    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);

    // 1. Tall desktop viewport (`image_2.png`): 304 x 612px floating card sitting cleanly above composer.
    let (w_tall, h_tall, compact_tall) = compute_profile_card_dimensions(720.0, 780.0, true);
    assert_eq!(w_tall, PROFILE_CARD_DEFAULT_WIDTH_PX);
    assert_eq!(w_tall, 304.0);
    assert_eq!(h_tall, PROFILE_CARD_MAX_HEIGHT_PX);
    assert_eq!(h_tall, 612.0);
    assert!(!compact_tall, "tall card must use normal pinned-hero layout");

    // 2. Shorter window (`image_7.png`, `image_9.png`): card height shrinks cleanly above composer & switches to compact mode.
    let (w_short, h_short, compact_short) = compute_profile_card_dimensions(420.0, 540.0, true);
    assert_eq!(w_short, PROFILE_CARD_DEFAULT_WIDTH_PX);
    assert!(
        h_short < PROFILE_CARD_COMPACT_HEIGHT_THRESHOLD_PX,
        "shorter window must reduce card height below compact threshold, got {h_short}"
    );
    assert!(
        h_short <= 540.0 - 86.0,
        "floating card must preserve bottom composer clearance"
    );
    assert!(compact_short, "short card must transform into compact shrunk-avatar scrollable mode");

    // 3. Avatar flight target adapts smoothly between normal hero (72px centered) and compact header (34px left).
    let mut motion = ProfileCardMotionState::default();
    let t0 = Instant::now();
    motion.begin_open(sample_bot_snapshot(888, "Dot"), t0);
    let t_done = t0 + Duration::from_millis(PROFILE_OPEN_ANIM_MS + 10);
    assert!(motion.finish_if_due(t_done));

    let f_normal = motion.compute_frame_for_viewport(720.0, 780.0, true, t_done);
    assert!(!f_normal.compact_card);
    assert!((f_normal.avatar_size_px - PROFILE_HERO_AVATAR_PX).abs() < 0.01);
    assert!((f_normal.card_height_px - PROFILE_CARD_MAX_HEIGHT_PX).abs() < 0.01);

    let f_compact = motion.compute_frame_for_viewport(420.0, 520.0, true, t_done);
    assert!(f_compact.compact_card);
    assert!(
        (f_compact.avatar_size_px - PROFILE_COMPACT_AVATAR_PX).abs() < 0.01,
        "compact card must shrink avatar to PROFILE_COMPACT_AVATAR_PX"
    );
    assert!(
        f_compact.avatar_center_x < f_normal.avatar_center_x,
        "compact shrunk avatar docks on left side of compact header"
    );

    // 4. ContextInspector layout snapshot reflects shrunk avatar in compact mode and resets hover tooltip cleanly.
    let mut insp = ContextInspector::new();
    insp.is_open = true;
    insp.floating_card_mode = true;
    insp.profile.is_bot = true;
    insp.profile.name = "Dot".to_string();
    assert_eq!(
        compute_openbot_bot_settings_layout(&insp, &dark).hero_avatar_px,
        PROFILE_HERO_AVATAR_PX
    );
    insp.floating_card_compact = true;
    assert_eq!(
        compute_openbot_bot_settings_layout(&insp, &dark).hero_avatar_px,
        PROFILE_COMPACT_AVATAR_PX
    );

    // 5. Category button hover tooltip labels (zh-CN & en) match Muse spec (`image_4.png`).
    assert_eq!(bot_profile_category_tab_label(0, "zh-CN"), "动态");
    assert_eq!(bot_profile_category_tab_label(1, "zh-CN"), "权限与设置");
    assert_eq!(bot_profile_category_tab_label(2, "zh-CN"), "身份与记忆");
    assert_eq!(bot_profile_category_tab_label(0, "en"), "Activity");
    assert_eq!(bot_profile_category_tab_label(1, "en"), "Permissions");
    assert_eq!(bot_profile_category_tab_label(2, "en"), "Identity");

    insp.hovered_bot_profile_tab = Some(1);
    insp.close();
    assert_eq!(insp.hovered_bot_profile_tab, None);
    insp.hovered_bot_profile_tab = Some(2);
    insp.clear_peer_facts();
    assert_eq!(insp.hovered_bot_profile_tab, None);
}

#[test]
fn test_v2030_three_column_adaptive_layout_and_drag_left_to_fullscreen() {
    let dark = TdesktopThemePalette::build_openbot(TdesktopThemeMode::Night, 0, 15, 16);

    // Exact 3-col middle column minimum width = Bot Profile card (304px) + 2 * 10px edge insets = 324px (`image_5.png`).
    assert_eq!(
        THREE_COL_STAGE_MIN_WIDTH_PX,
        PROFILE_CARD_DEFAULT_WIDTH_PX + PROFILE_CARD_EDGE_INSET_PX * 2.0
    );
    assert_eq!(THREE_COL_STAGE_MIN_WIDTH_PX, 324.0);

    // 1. Across all 3-column window widths (`1440`, `1040`, `960`, `860`, `780`, `700`), middle pane NEVER crushes below 324px (`image_8.png` fixed!).
    for vw in [1440.0_f32, 1040.0, 960.0, 860.0, 780.0, 700.0] {
        let mut inp = OpenBotShellFrameInput::desktop_default(vw, 800.0, dark);
        inp.unified_side_panel_open = true;
        inp.unified_side_panel_width_px = SETTINGS_PANEL_DEFAULT;
        let f = compute_openbot_shell_frame_layout(&inp);
        assert!(!f.right_drawer.unified_maximized, "vw={vw} should remain in split view");
        assert!(
            f.stage_column_rect.width >= THREE_COL_STAGE_MIN_WIDTH_PX - 0.01,
            "vw={vw}: middle stage width {} must be >= Bot Profile card minimum {}",
            f.stage_column_rect.width,
            THREE_COL_STAGE_MIN_WIDTH_PX
        );
        assert!(
            f.side_panel_rect.width >= SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX - 0.01,
            "vw={vw}: right side panel width {} must stay >= {}",
            f.side_panel_rect.width,
            SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX
        );
    }

    // 2. At `780px` (`image_8.png` width), sidebar automatically compacts to 88px rail instead of crushing chat.
    let mut inp_780 = OpenBotShellFrameInput::desktop_default(780.0, 800.0, dark);
    inp_780.unified_side_panel_open = true;
    inp_780.unified_side_panel_width_px = SETTINGS_PANEL_DEFAULT;
    let f_780 = compute_openbot_shell_frame_layout(&inp_780);
    assert!(f_780.sidebar_auto_compact);
    assert_eq!(f_780.sidebar_rect.width, OPENBOT_SIDEBAR_COMPACT_WIDTH);
    assert!(f_780.stage_column_rect.width >= THREE_COL_STAGE_MIN_WIDTH_PX);

    // 3. At `600px` (too narrow for middle 324 + right 300), right tab panel auto-promotes into Full View.
    let mut inp_600 = OpenBotShellFrameInput::desktop_default(600.0, 800.0, dark);
    inp_600.unified_side_panel_open = true;
    inp_600.unified_side_panel_width_px = SETTINGS_PANEL_DEFAULT;
    let f_600 = compute_openbot_shell_frame_layout(&inp_600);
    assert!(f_600.right_drawer.unified_maximized);
    assert!(f_600.sidebar_auto_hidden);
    assert_eq!(f_600.side_panel_rect.width, 600.0);

    // 4. Interactive leftward drag past middle column minimum enters Full View (`image_5.png` -> `image_6.png`)
    //    and exiting Full View restores the pre-drag split width cleanly.
    let mut sp = OpenBotRightSidePanelState::default();
    sp.open_new_tab_page();
    let ws_avail = 960.0_f32;
    let split_max = ws_avail - THREE_COL_STAGE_MIN_WIDTH_PX; // 636px
    sp.is_resizing_width = true;
    sp.resize_drag_start_x = Some(600.0);
    sp.resize_start_width = 400.0;

    // Drag left 180px -> right panel grows from 400 -> 580px (middle = 380px >= 324px)
    let r1 = sp.apply_width_drag(420.0, ws_avail);
    assert_eq!(
        r1,
        Some(SidePanelWidthDragOutcome::Resized {
            width_px: 580.0,
            pull_overshoot_px: 0.0,
        })
    );
    assert!(!sp.state.maximized);

    // Drag left past middle min by 30px (< 64px threshold) -> clamps right panel at 636px (middle = exact 324px!) and reports overshoot
    let x_at_max = 600.0 - (split_max - 400.0);
    let r2 = sp.apply_width_drag(x_at_max - 30.0, ws_avail);
    assert_eq!(
        r2,
        Some(SidePanelWidthDragOutcome::Resized {
            width_px: split_max,
            pull_overshoot_px: 30.0,
        })
    );
    assert!(!sp.state.maximized);
    assert_eq!(sp.resize_pull_overshoot_px, 30.0);

    // Continue dragging left past the 64px pull threshold -> promotes to Full View!
    let r3 = sp.apply_width_drag(
        x_at_max - SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX - 2.0,
        ws_avail,
    );
    assert_eq!(r3, Some(SidePanelWidthDragOutcome::EnteredFullView));
    assert!(sp.state.maximized);
    assert!(!sp.is_resizing_width);
    assert_eq!(sp.resize_pull_overshoot_px, 0.0);
    assert_eq!(sp.pre_fullscreen_width_px, Some(400.0));

    // Exiting Full View restores the pre-drag split width (400px) cleanly!
    sp.exit_full_view();
    assert!(!sp.state.maximized);
    assert!(sp.state.open);
    assert_eq!(sp.state.width_px, 400.0);
}

#[test]
fn test_v2030_headless_bot_profile_tabs_compact_and_drag_fullscreen_e2e() {
    run_muse_headless_subprocess(
        "test_v2030_headless_bot_profile_tabs_compact_and_drag_fullscreen_e2e",
    );
}

fn body_v2030_headless_bot_profile_tabs_compact_and_drag_fullscreen_e2e(cx: &mut App) {
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    let stage_ent = shell.read(cx).stage.clone();
    let insp_ent = shell.read(cx).inspector.clone();

    let bot_dto = FabushiBotSummaryDto {
        bot_user_id: 9028,
        owner_user_id: 42,
        agent_id: "fabushi-11".to_string(),
        username: "bot_11_bot".to_string(),
        display_name: "11".to_string(),
        title: "Fabushi Agent".to_string(),
        description: "Assistant with routines, rules, and memory".to_string(),
        avatar_shape: "squircle".to_string(),
        avatar_color: "#7C3AED".to_string(),
        preferred_model: "gpt-6.2-sol-healthcare".to_string(),
        companion_chat_id: Some(928),
        ..Default::default()
    };

    shell.update(cx, |s, scx| {
        s.miniapps.fabushi_bots.push(bot_dto.clone());
        s.sidebar.update(scx, |sb, sbcx| {
            sb.append_plush_bot_dialog(928, "11", "fabushi-11", "squircle", "#7C3AED");
            sb.active_chat_id = Some(928);
            sbcx.notify();
        });
        s.stage.update(scx, |st, stcx| {
            st.set_chat(928, "11", "online", "11", 0x7C3AED);
            st.is_bot_chat = true;
            st.set_active_fabushi_bot(Some(bot_dto.clone()));
            stcx.notify();
        });
        s.inspector.update(scx, |insp, icx| {
            insp.profile.is_bot = true;
            insp.profile.is_viewer_owner = true;
            insp.profile.bot_id = 9028;
            insp.profile.name = "11".to_string();
            insp.profile.username = "@bot_11_bot".to_string();
            insp.set_active_fabushi_bot(Some(bot_dto.clone()));
            icx.notify();
        });
    });

    // 1. Open Bot Profile card and right side panel simultaneously (3-column coexistence)
    stage_ent.update(cx, |st, scx| {
        st.handle_topbar_action(TopBarUiAction::ToggleProfilePopover, scx);
    });
    assert!(insp_ent.read(cx).is_open && insp_ent.read(cx).floating_card_mode);

    // 2. Switch across all 3 categories + hover tooltips + compact mode toggle cleanly
    insp_ent.update(cx, |insp, icx| {
        for tab in [0_u8, 1, 2, 0] {
            insp.hovered_bot_profile_tab = Some(tab);
            insp.bot_profile_card_tab = tab;
            insp.bot_profile_scroll_handle
                .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
            icx.notify();
        }
        insp.floating_card_compact = true;
        insp.floating_card_height_px = 440.0;
        icx.notify();
        assert_eq!(insp.hovered_bot_profile_tab, Some(0));
    });

    // 3. Open right tab panel and drag left past middle minimum -> enters Full View & closes floating profile card cleanly
    shell.update(cx, |s, scx| {
        s.bot_fusion.side_panel.open_new_tab_page();
        s.bot_fusion.side_panel.is_resizing_width = true;
        s.bot_fusion.side_panel.resize_drag_start_x = Some(700.0);
        s.bot_fusion.side_panel.resize_start_width = 360.0;
        let ws = 900.0_f32;
        let split_max = ws - THREE_COL_STAGE_MIN_WIDTH_PX;
        let pull_x = 700.0 - (split_max - 360.0) - SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX - 10.0;
        let outcome = s.bot_fusion.side_panel.apply_width_drag(pull_x, ws);
        assert_eq!(outcome, Some(SidePanelWidthDragOutcome::EnteredFullView));
        s.cancel_floating_profile_card_immediately(scx);
        s.sync_unified_side_panel_flags(scx);
        assert!(s.bot_fusion.side_panel.state.maximized);
    });
    assert!(!insp_ent.read(cx).is_open);
    assert!(!stage_ent.read(cx).profile_popover_open);
}

const MUSE_LIVE_WINDOW_CHILD_ENV: &str = "MUSE_UI_ALIGN_LIVE_WINDOW_CHILD";
#[cfg(target_os = "macos")]
const MUSE_LIVE_WINDOW_AFTER_CTORS_ENV: &str = "MUSE_UI_ALIGN_LIVE_WINDOW_AFTER_CTORS";

fn exit_muse_live_window_child(code: i32, use_underscore_exit: bool) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    if use_underscore_exit {
        #[cfg(unix)]
        unsafe {
            unsafe extern "C" {
                fn _exit(status: i32) -> !;
            }
            _exit(code);
        }
    }
    std::process::exit(code);
}

fn dispatch_muse_live_window_child(use_underscore_exit: bool) -> ! {
    use futures::FutureExt as _;
    use gpui::{AsyncApp, Bounds, WindowBounds, WindowOptions, point, px, size};

    gpui_telegram_client::ensure_rustls_crypto_provider();

    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let app = if cfg!(target_os = "macos") {
            Application::headless()
        } else {
            Application::new()
        };

        app.with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                cx.activate(true);
                let mut cfg = ClientConfig::default();
                cfg.server_url = "http://127.0.0.1:9".to_string();
                let client = Arc::new(TelegramClient::new(cfg));
                let _rt = client.runtime().enter();

                let win_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(820.0)));
                let client_for_win = Arc::clone(&client);
                let win_handle = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(win_bounds)),
                            focus: true,
                            show: !cfg!(target_os = "macos"),
                            ..Default::default()
                        },
                        move |window, cx| {
                            window.activate_window();
                            cx.new(move |cx| {
                                let mut s = AppShell::new_with_client(client_for_win, cx);
                                s.is_authenticated = true;
                                s
                            })
                        },
                    )
                    .expect("open live window for floating profile card regression test");

                cx.spawn(async move |app: &mut AsyncApp| {
                    let body = std::panic::AssertUnwindSafe(async move {
                        let _rt_hold = client.runtime().enter();
                        let bot_dto = FabushiBotSummaryDto {
                            bot_user_id: 9128,
                            owner_user_id: 42,
                            agent_id: "fabushi-live-repro".to_string(),
                            username: "live_repro_bot".to_string(),
                            display_name: "LiveReproBot".to_string(),
                            title: "Fabushi Assistant".to_string(),
                            description: "Assistant for live GPUI window draw verification".to_string(),
                            avatar_shape: "squircle".to_string(),
                            avatar_color: "#7C3AED".to_string(),
                            preferred_model: "gpt-5".to_string(),
                            companion_chat_id: Some(9128),
                            ..Default::default()
                        };

                        // Initial frame setup: populate bot chat + messages
                        app.background_executor()
                            .timer(Duration::from_millis(40))
                            .await;
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            shell.update(cx, |s, scx| {
                                s.miniapps.fabushi_bots.push(bot_dto.clone());
                                s.sidebar.update(scx, |sb, sbcx| {
                                    sb.append_plush_bot_dialog(
                                        9128,
                                        "LiveReproBot",
                                        "fabushi-live-repro",
                                        "squircle",
                                        "#7C3AED",
                                    );
                                    sb.active_chat_id = Some(9128);
                                    sbcx.notify();
                                });
                                s.stage.update(scx, |st, stcx| {
                                    st.set_chat(9128, "LiveReproBot", "online", "LR", 0x7C3AED);
                                    st.is_bot_chat = true;
                                    st.set_active_fabushi_bot(Some(bot_dto.clone()));
                                    st.messages.push(sample_text_msg(101, false, "Hello from bot"));
                                    st.hovered_message_id = Some(101);
                                    stcx.notify();
                                });
                                s.inspector.update(scx, |insp, icx| {
                                    insp.profile.is_bot = true;
                                    insp.profile.is_viewer_owner = true;
                                    insp.profile.bot_id = 9128;
                                    insp.profile.name = "LiveReproBot".to_string();
                                    insp.profile.username = "@live_repro_bot".to_string();
                                    insp.set_active_fabushi_bot(Some(bot_dto.clone()));
                                    icx.notify();
                                });
                            });
                            window.activate_window();
                            let _ = window.draw(cx);
                        })
                        .expect("initial draw");

                        // 1. Click avatar in stage header -> opens floating profile card with 280ms flight animation
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            let stage_ent = shell.read(cx).stage.clone();
                            stage_ent.update(cx, |st, scx| {
                                st.handle_topbar_action(TopBarUiAction::ToggleProfilePopover, scx);
                            });
                            let _ = window.draw(cx);
                        })
                        .expect("draw immediately after avatar click");

                        // 2. Drive real frames across the 280ms opening animation & post-settle idle window
                        for step_ms in [50_u64, 70, 90, 120, 180, 220] {
                            app.background_executor()
                                .timer(Duration::from_millis(step_ms))
                                .await;
                            app.update_window(win_handle.into(), |_, window, cx| {
                                let _ = window.draw(cx);
                            })
                            .expect("draw during open animation / idle settle");
                        }

                        // Verify animation settled into Open and hero avatar is visible
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            assert_eq!(
                                shell.read(cx).bot_fusion.profile_card_motion.phase,
                                ProfileCardMotionPhase::Open,
                                "profile card motion should settle into Open"
                            );
                            let insp = shell.read(cx).inspector.clone();
                            assert!(insp.read(cx).is_open && insp.read(cx).floating_card_mode);
                            assert!(!insp.read(cx).floating_hero_avatar_hidden);

                            // 3. Hover hero avatar inside floating profile card
                            insp.update(cx, |i, icx| {
                                i.hero_avatar_hovered = true;
                                icx.notify();
                            });
                            let _ = window.draw(cx);
                        })
                        .expect("draw with hero avatar hovered");

                        // 4. Hover & switch across ALL 3 category tabs (triggers tooltip pill rendering!)
                        for tab in [0_u8, 1, 2, 0] {
                            app.update_window(win_handle.into(), |view, window, cx| {
                                let shell = view.downcast::<AppShell>().expect("AppShell root");
                                let insp = shell.read(cx).inspector.clone();
                                insp.update(cx, |i, icx| {
                                    i.hovered_bot_profile_tab = Some(tab);
                                    i.bot_profile_card_tab = tab;
                                    icx.notify();
                                });
                                let _ = window.draw(cx);
                            })
                            .expect("draw with hovered bot profile category tab");
                        }

                        // 5. Compact card mode (unscrolled & scrolled with tooltip_below = true) + hover tabs
                        for scroll_y in [0.0_f32, -48.0_f32] {
                            for tab in [0_u8, 1, 2] {
                                app.update_window(win_handle.into(), |view, window, cx| {
                                    let shell = view.downcast::<AppShell>().expect("AppShell root");
                                    let insp = shell.read(cx).inspector.clone();
                                    insp.update(cx, |i, icx| {
                                        i.floating_card_compact = true;
                                        i.floating_card_height_px = 420.0;
                                        i.hovered_bot_profile_tab = Some(tab);
                                        i.bot_profile_card_tab = tab;
                                        i.bot_profile_scroll_handle
                                            .set_offset(point(px(0.0), px(scroll_y)));
                                        icx.notify();
                                    });
                                    let _ = window.draw(cx);
                                })
                                .expect("draw compact floating profile card with hovered tab");
                            }
                        }

                        // 6. Open & close Bot Avatar/Name edit modal while floating profile card is open
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            let insp = shell.read(cx).inspector.clone();
                            insp.update(cx, |i, icx| {
                                i.open_bot_identity_avatar_editor(icx);
                            });
                            let _ = window.draw(cx);
                            insp.update(cx, |i, icx| {
                                i.close_bot_identity_avatar_editor();
                                icx.notify();
                            });
                            let _ = window.draw(cx);
                        })
                        .expect("draw bot identity edit modal over floating profile card");

                        // 7. Navigate into subpages and back
                        for sub in [
                            OpenBotSettingsSubpage::Routines,
                            OpenBotSettingsSubpage::Workflows,
                            OpenBotSettingsSubpage::Permissions,
                            OpenBotSettingsSubpage::Instructions,
                            OpenBotSettingsSubpage::Memories,
                            OpenBotSettingsSubpage::Skills,
                            OpenBotSettingsSubpage::SharedMedia,
                        ] {
                            app.update_window(win_handle.into(), |view, window, cx| {
                                let shell = view.downcast::<AppShell>().expect("AppShell root");
                                let insp = shell.read(cx).inspector.clone();
                                insp.update(cx, |i, icx| {
                                    i.open_bot_subpage(sub);
                                    icx.notify();
                                });
                                let _ = window.draw(cx);
                                insp.update(cx, |i, icx| {
                                    i.navigate_back_subpage();
                                    icx.notify();
                                });
                                let _ = window.draw(cx);
                            })
                            .expect("draw bot profile subpage");
                        }

                        // 8. Close floating profile card and draw across the 250ms return flight animation
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            shell.update(cx, |s, scx| {
                                s.set_floating_profile_card_open(false, scx);
                            });
                            let _ = window.draw(cx);
                        })
                        .expect("draw start of close animation");
                        for step_ms in [80_u64, 120, 140] {
                            app.background_executor()
                                .timer(Duration::from_millis(step_ms))
                                .await;
                            app.update_window(win_handle.into(), |_, window, cx| {
                                let _ = window.draw(cx);
                            })
                            .expect("draw during close animation");
                        }
                        app.update_window(win_handle.into(), |view, _, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            assert_eq!(
                                shell.read(cx).bot_fusion.profile_card_motion.phase,
                                ProfileCardMotionPhase::Closed
                            );
                        })
                        .expect("verify closed phase");

                        // 9. Contact & Group floating profile cards draw cleanly
                        for is_group in [false, true] {
                            app.update_window(win_handle.into(), |view, window, cx| {
                                let shell = view.downcast::<AppShell>().expect("AppShell root");
                                shell.update(cx, |s, scx| {
                                    s.stage.update(scx, |st, stcx| {
                                        st.set_chat(
                                            if is_group { 7001 } else { 7002 },
                                            if is_group { "Team Room" } else { "Alice" },
                                            "online",
                                            if is_group { "TR" } else { "AL" },
                                            0x2AABEE,
                                        );
                                        st.is_bot_chat = false;
                                        st.is_group_chat = is_group;
                                        st.set_active_fabushi_bot(None);
                                        stcx.notify();
                                    });
                                    s.inspector.update(scx, |insp, icx| {
                                        insp.clear_peer_facts();
                                        insp.profile.is_bot = false;
                                        insp.profile.name =
                                            if is_group { "Team Room" } else { "Alice" }.to_string();
                                        insp.members.is_group_or_channel = is_group;
                                        icx.notify();
                                    });
                                    s.set_floating_profile_card_open(true, scx);
                                });
                                let _ = window.draw(cx);
                                shell.update(cx, |s, scx| {
                                    s.cancel_floating_profile_card_immediately(scx);
                                });
                                let _ = window.draw(cx);
                            })
                            .expect("draw contact/group floating profile card");
                        }

                        // 10. FullView ExpandedChat dock with hovered message & stage popover must not nest deferred()
                        app.update_window(win_handle.into(), |view, window, cx| {
                            let shell = view.downcast::<AppShell>().expect("AppShell root");
                            shell.update(cx, |s, scx| {
                                s.stage.update(scx, |st, stcx| {
                                    st.set_chat(9128, "LiveReproBot", "online", "LR", 0x7C3AED);
                                    st.is_bot_chat = true;
                                    st.set_active_fabushi_bot(Some(bot_dto.clone()));
                                    st.messages.push(sample_text_msg(202, false, "Expanded chat msg"));
                                    st.hovered_message_id = Some(202);
                                    st.more_menu_open = true;
                                    stcx.notify();
                                });
                                s.bot_fusion.side_panel.open_new_tab_page();
                                s.bot_fusion.side_panel.enter_full_view();
                                s.bot_fusion
                                    .side_panel
                                    .set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat);
                                s.sync_unified_side_panel_flags(scx);
                            });
                            let _ = window.draw(cx);
                        })
                        .expect("draw FullView ExpandedChat dock with hovered message and popover");
                    })
                    .catch_unwind()
                    .await;

                    match body {
                        Ok(()) => exit_muse_live_window_child(0, use_underscore_exit),
                        Err(payload) => {
                            let msg = payload
                                .downcast_ref::<&str>()
                                .copied()
                                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                                .unwrap_or("panic");
                            eprintln!("[muse live window child panic] {msg}");
                            exit_muse_live_window_child(101, use_underscore_exit);
                        }
                    }
                })
                .detach();
            });
    }));

    if let Err(payload) = outer {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("panic");
        eprintln!("[muse live window outer panic] {msg}");
        exit_muse_live_window_child(101, use_underscore_exit);
    }
    eprintln!("[muse live window error] GPUI Application::run returned before async body finished");
    exit_muse_live_window_child(102, use_underscore_exit);
}

#[cfg(target_os = "macos")]
extern "C" fn macos_muse_live_window_atexit_entry() {
    dispatch_muse_live_window_child(true);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_MUSE_LIVE_WINDOW_ENTRY: extern "C" fn() = macos_muse_live_window_mod_init_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_muse_live_window_mod_init_entry() {
    if std::env::var(MUSE_LIVE_WINDOW_CHILD_ENV).as_deref() == Ok("1") {
        if std::env::var(MUSE_LIVE_WINDOW_AFTER_CTORS_ENV).as_deref() == Ok("1") {
            unsafe extern "C" {
                fn atexit(func: extern "C" fn()) -> i32;
            }
            unsafe {
                atexit(macos_muse_live_window_atexit_entry);
            }
            return;
        }
        dispatch_muse_live_window_child(false);
    }
}

#[test]
fn live_window_floating_profile_card_open_hover_tabs_and_fullview_dock_no_panic() {
    if std::env::var(MUSE_LIVE_WINDOW_CHILD_ENV).as_deref() == Ok("1") {
        dispatch_muse_live_window_child(false);
    }

    // On Linux without a display server (no X11/Wayland), GPUI 0.2.2's HeadlessClient
    // cannot open a window. Under xvfb-run / desktop Linux (and macOS / Windows), run the
    // full live window paint + animation + hover tooltip + FullView dock regression suite.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }

    let cfg_dir = TempDir::new().expect("muse live window config tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.env(MUSE_LIVE_WINDOW_CHILD_ENV, "1")
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1");
    #[cfg(target_os = "macos")]
    {
        cmd.env(MUSE_LIVE_WINDOW_AFTER_CTORS_ENV, "1")
            .arg("--exact")
            .arg("__muse_live_window_child_noop__");
    }
    #[cfg(not(target_os = "macos"))]
    {
        cmd.arg("--exact")
            .arg("live_window_floating_profile_card_open_hover_tabs_and_fullview_dock_no_panic");
    }
    let output = cmd
        .arg("--nocapture")
        .output()
        .expect("spawn muse live window gpui child");
    assert!(
        output.status.success(),
        "muse live window gpui child failed (status {:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_no_nested_deferred_draw_architectural_guard() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    // 1. ContextInspector (`bot_computer_inspector.rs`) must never call `deferred(...)` because it
    //    is mounted inside floating overlays and side panels; nested `deferred()` panics GPUI 0.2.2.
    let inspector_src = std::fs::read_to_string(
        manifest_dir.join("src/views/drawer/bot_computer_inspector.rs"),
    )
    .expect("read bot_computer_inspector.rs");
    for (idx, line) in inspector_src.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        assert!(
            !code.contains("deferred("),
            "bot_computer_inspector.rs:{} must not call `deferred(...)` (causes GPUI nested defer_draw abort): {}",
            idx + 1,
            line.trim()
        );
    }

    // 2. ChannelEditor (`channel_editor.rs`) is mounted inside deferred `ChannelCreateDialog`;
    //    it must never call `deferred(...)`.
    let channel_editor_src = std::fs::read_to_string(
        manifest_dir.join("src/views/openbot/channel_editor.rs"),
    )
    .expect("read channel_editor.rs");
    for (idx, line) in channel_editor_src.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        assert!(
            !code.contains("deferred("),
            "channel_editor.rs:{} must not call `deferred(...)` (mounted inside deferred ChannelCreateDialog): {}",
            idx + 1,
            line.trim()
        );
    }

    // 3. `shell.rs` must not wrap the floating profile card (`self.inspector`) in `deferred(...)`.
    let shell_src =
        std::fs::read_to_string(manifest_dir.join("src/views/shell.rs")).expect("read shell.rs");
    assert!(
        !shell_src.contains("deferred(profile_card)"),
        "shell.rs must not wrap floating profile_card (`self.inspector`) in `deferred(...)`"
    );

    // 4. `shell_bot_fusion.rs` must not wrap ExpandedChat `chat_card` (`self.stage`) in `deferred(...)`.
    let fusion_src = std::fs::read_to_string(
        manifest_dir.join("src/views/app_shell/shell_bot_fusion.rs"),
    )
    .expect("read shell_bot_fusion.rs");
    let expanded_idx = fusion_src
        .find("FullViewBotDockMode::ExpandedChat =>")
        .expect("FullViewBotDockMode::ExpandedChat arm");
    let expanded_end = fusion_src[expanded_idx..]
        .find("fn render_unified_side_pane_body")
        .map(|off| expanded_idx + off)
        .expect("end of FullViewBotDockMode::ExpandedChat arm");
    let expanded_block = &fusion_src[expanded_idx..expanded_end];
    for line in expanded_block.lines() {
        let code = line.split("//").next().unwrap_or("");
        assert!(
            !code.contains("deferred("),
            "FullViewBotDockMode::ExpandedChat must not wrap chat_card (`self.stage`) in `deferred(...)`: {}",
            line.trim()
        );
    }
}

#[test]
fn test_v218_avatar_spec_parse_format_roundtrip_all_shapes_styles_expressions() {
    use gpui_telegram_desktop::components::avatar::{
        format_fabushi_avatar_shape_spec, parse_fabushi_avatar_spec,
    };
    use gpui_telegram_proto::miniapp_contracts::is_valid_openbot_avatar_shape;
    use openbot_contracts::avatar::{AvatarHue, BloubShape};

    for shape in BloubShape::ALL {
        for style_flat in [false, true] {
            for expr in BloubExpression::ALL {
                let spec = format_fabushi_avatar_shape_spec(style_flat, shape, expr);
                assert!(
                    is_valid_openbot_avatar_shape(&spec),
                    "formatted OpenBot avatar spec `{spec}` must be accepted by protocol validator"
                );
                let parsed = parse_fabushi_avatar_spec(&spec, "#F59E0B");
                assert_eq!(parsed.style_flat, style_flat, "style_flat mismatch for {spec}");
                assert_eq!(parsed.shape, Some(shape), "shape mismatch for {spec}");
                let expected_expr = (expr != BloubExpression::Neutre).then_some(expr);
                assert_eq!(parsed.expression, expected_expr, "expr mismatch for {spec}");
                assert_eq!(parsed.color_hex.as_deref(), Some("#f59e0b"));
                assert_eq!(parsed.hue, None);
            }
        }
    }

    // Empty color resolves to Auto (neither hex nor named hue forced)
    let auto_parsed = parse_fabushi_avatar_spec("bloub:poulpe.curieux", "");
    assert!(auto_parsed.style_flat);
    assert_eq!(auto_parsed.shape, Some(BloubShape::Poulpe));
    assert_eq!(auto_parsed.expression, Some(BloubExpression::Curieux));
    assert_eq!(auto_parsed.color_hex, None);
    assert_eq!(auto_parsed.hue, None);

    // Named hue resolves to AvatarHue without bogus hex
    let named_parsed = parse_fabushi_avatar_spec("plush:meduse", "violet");
    assert!(!named_parsed.style_flat);
    assert_eq!(named_parsed.shape, Some(BloubShape::Meduse));
    assert_eq!(named_parsed.expression, None);
    assert_eq!(named_parsed.hue, Some(AvatarHue::Violet));
    assert_eq!(named_parsed.color_hex, None);

    // Legacy hash fallback alias maps deterministically
    let legacy_parsed = parse_fabushi_avatar_spec("squircle", "#4F8EF7");
    assert!(!legacy_parsed.style_flat);
    assert_eq!(legacy_parsed.shape, Some(BloubShape::Squircle));
    assert_eq!(legacy_parsed.color_hex.as_deref(), Some("#4f8ef7"));
}

#[test]
fn test_v218_bot_avatar_modal_draft_only_cancel_and_atomic_save_e2e() {
    run_muse_headless_subprocess("test_v218_bot_avatar_modal_draft_only_cancel_and_atomic_save_e2e");
}

fn body_v218_bot_avatar_modal_draft_only_cancel_and_atomic_save_e2e(cx: &mut App) {
    use gpui_telegram_desktop::views::drawer::inspector_tabs::InspectorAction;
    use openbot_contracts::avatar::BloubShape;

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    let insp_ent = shell.read(cx).inspector.clone();
    let sidebar_ent = shell.read(cx).sidebar.clone();
    let stage_ent = shell.read(cx).stage.clone();

    let bot_dto = FabushiBotSummaryDto {
        bot_user_id: 11,
        owner_user_id: 42,
        agent_id: "bot-11-bot".to_string(),
        username: "bot_11_bot".to_string(),
        display_name: "11".to_string(),
        title: "Helper".to_string(),
        description: "Original description".to_string(),
        avatar_shape: "squircle".to_string(),
        avatar_color: "#4F8EF7".to_string(),
        companion_chat_id: Some(811),
        ..Default::default()
    };

    shell.update(cx, |s, scx| {
        s.miniapps.fabushi_bots.push(bot_dto.clone());
        s.sidebar.update(scx, |sb, sbcx| {
            sb.append_plush_bot_dialog(811, "11", "bot-11-bot", "squircle", "#4F8EF7");
            sb.active_chat_id = Some(811);
            sbcx.notify();
        });
        s.stage.update(scx, |st, stcx| {
            st.set_chat(811, "11", "online", "11", 0x4F8EF7);
            st.is_bot_chat = true;
            st.set_active_fabushi_bot(Some(bot_dto.clone()));
            stcx.notify();
        });
        s.inspector.update(scx, |insp, icx| {
            insp.is_open = true;
            insp.floating_card_mode = true;
            insp.profile.is_bot = true;
            insp.profile.is_viewer_owner = true;
            insp.profile.bot_id = 11;
            insp.profile.name = "11".to_string();
            insp.set_active_fabushi_bot(Some(bot_dto.clone()));
            icx.notify();
        });
    });

    // 1. Open modal -> seeds fresh draft from saved state
    insp_ent.update(cx, |insp, icx| {
        insp.open_bot_identity_avatar_editor(icx);
    });
    {
        let insp = insp_ent.read(cx);
        assert!(insp.avatar_editor_open);
        let draft = insp
            .bot_avatar_editor_draft
            .as_ref()
            .expect("opening modal must seed bot_avatar_editor_draft");
        assert_eq!(draft.bot_id, 11);
        assert_eq!(draft.shape, BloubShape::Squircle);
        assert!(!draft.style_flat);
        assert_eq!(draft.expression, BloubExpression::Neutre);
        assert_eq!(draft.color, "#4f8ef7");
    }

    // 2. Mutate EVERY control inside the modal WITHOUT clicking Save:
    //    color, shape, style (Flat), expression, shuffle, reset, Auto color, and text drafts.
    insp_ent.update(cx, |insp, icx| {
        insp.set_bot_avatar_draft_color("#E8483F".to_string());
        insp.set_bot_avatar_draft_shape(BloubShape::Poulpe);
        insp.set_bot_avatar_draft_style_flat(true);
        insp.set_bot_avatar_draft_expression(BloubExpression::Curieux);
        insp.shuffle_bot_avatar_draft(
            BloubShape::Meduse,
            BloubExpression::Hilare,
            "#22C55E".to_string(),
        );
        insp.reset_bot_avatar_draft();
        insp.set_bot_avatar_draft_color(String::new());
        insp.set_bot_avatar_draft_shape(BloubShape::Triangle);
        insp.set_bot_avatar_draft_style_flat(true);
        insp.set_bot_avatar_draft_expression(BloubExpression::Heureux);
        insp.bot_draft_name = "Unsaved Rename".to_string();
        insp.bot_draft_title = "Unsaved Title".to_string();
        insp.bot_draft_description = "Unsaved Desc".to_string();
        icx.notify();
    });

    // Must NOT have mutated saved bot, emitted PatchFabushiBot, or marked autosave dirty!
    {
        let insp = insp_ent.read(cx);
        let saved = insp.active_fabushi_bot.as_ref().expect("saved bot");
        assert_eq!(saved.display_name, "11");
        assert_eq!(saved.avatar_shape, "squircle");
        assert_eq!(saved.avatar_color, "#4F8EF7");
        assert!(!insp.bot_avatar_style_flat);
        assert_eq!(insp.bot_avatar_expression, BloubExpression::Neutre);
        assert!(insp.pending_action.is_none(), "draft edits must NOT emit PatchFabushiBot");
        assert!(!insp.bot_autosave.dirty, "modal edits must NOT mark bot_autosave dirty");
    }
    assert_eq!(stage_ent.read(cx).chat_title, "11");
    assert_eq!(
        sidebar_ent.read(cx).dialogs.iter().find(|d| d.id == 811).map(|d| d.peer_name.as_str()),
        Some("11")
    );

    // 3. Background catalog refresh for same bot while modal is open must NOT clobber draft
    insp_ent.update(cx, |insp, icx| {
        insp.set_active_fabushi_bot(Some(bot_dto.clone()));
        icx.notify();
    });
    {
        let insp = insp_ent.read(cx);
        let draft = insp.bot_avatar_editor_draft.as_ref().expect("draft preserved");
        assert_eq!(draft.shape, BloubShape::Triangle);
        assert!(draft.style_flat);
        assert_eq!(draft.expression, BloubExpression::Heureux);
        assert_eq!(draft.color, "");
        assert_eq!(insp.bot_draft_name, "Unsaved Rename");
    }

    // 4. Close WITHOUT clicking Save -> discards ALL avatar & text edits cleanly
    insp_ent.update(cx, |insp, icx| {
        insp.close_bot_identity_avatar_editor();
        icx.notify();
    });
    {
        let insp = insp_ent.read(cx);
        assert!(!insp.avatar_editor_open);
        assert!(insp.bot_avatar_editor_draft.is_none());
        assert!(insp.pending_action.is_none());
        assert!(!insp.bot_autosave.dirty);
        assert_eq!(insp.bot_draft_name, "11");
        assert_eq!(insp.bot_draft_title, "Helper");
        assert_eq!(insp.bot_draft_description, "Original description");
        let saved = insp.active_fabushi_bot.as_ref().expect("saved bot");
        assert_eq!(saved.avatar_shape, "squircle");
        assert_eq!(saved.avatar_color, "#4F8EF7");
    }

    // 5. Reopen modal -> confirms original saved values, then edit & click Save -> single atomic PatchFabushiBot
    insp_ent.update(cx, |insp, icx| {
        insp.open_bot_identity_avatar_editor(icx);
    });
    {
        let draft = insp_ent
            .read(cx)
            .bot_avatar_editor_draft
            .clone()
            .expect("reopened fresh draft");
        assert_eq!(draft.shape, BloubShape::Squircle);
        assert!(!draft.style_flat);
        assert_eq!(draft.expression, BloubExpression::Neutre);
        assert_eq!(draft.color, "#4f8ef7");
    }

    let emitted = insp_ent.update(cx, |insp, icx| {
        insp.set_bot_avatar_draft_shape(BloubShape::Poulpe);
        insp.set_bot_avatar_draft_style_flat(true);
        insp.set_bot_avatar_draft_expression(BloubExpression::Heureux);
        insp.set_bot_avatar_draft_color("#E8483F".to_string());
        insp.bot_draft_name = "Nova 11".to_string();
        insp.bot_draft_title = "Design Partner".to_string();
        insp.bot_draft_description = "Updated bio".to_string();
        let ok = insp.commit_bot_identity_draft();
        assert!(ok, "valid draft must commit");
        let act = insp.take_action();
        insp.close_bot_identity_avatar_editor();
        icx.notify();
        act
    });

    match emitted {
        Some(InspectorAction::PatchFabushiBot { bot_id, req }) => {
            assert_eq!(bot_id, 11);
            assert_eq!(req.display_name.as_deref(), Some("Nova 11"));
            assert_eq!(req.title.as_deref(), Some("Design Partner"));
            assert_eq!(req.description.as_deref(), Some("Updated bio"));
            assert_eq!(req.avatar_shape.as_deref(), Some("bloub:poulpe.heureux"));
            assert_eq!(req.avatar_color.as_deref(), Some("#E8483F"));
        }
        other => panic!("expected atomic PatchFabushiBot on Save, got {other:?}"),
    }

    let insp = insp_ent.read(cx);
    assert!(!insp.avatar_editor_open);
    let saved = insp.active_fabushi_bot.as_ref().expect("saved bot updated on save");
    assert_eq!(saved.display_name, "Nova 11");
    assert_eq!(saved.avatar_shape, "bloub:poulpe.heureux");
    assert_eq!(saved.avatar_color, "#E8483F");
    assert!(insp.bot_avatar_style_flat);
    assert_eq!(insp.bot_avatar_expression, BloubExpression::Heureux);
}

#[test]
fn test_v218_bot_avatar_legacy_server_shape_override_persistence_e2e() {
    run_muse_headless_subprocess(
        "test_v218_bot_avatar_legacy_server_shape_override_persistence_e2e",
    );
}

fn body_v218_bot_avatar_legacy_server_shape_override_persistence_e2e(cx: &mut App) {
    use gpui_telegram_client::net::hermes_client::HermesRichChatDto;

    let db_dir = TempDir::new().expect("avatar override sqlite tempdir");
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();

    let client1 = Arc::new(
        TelegramClient::open_with_dir(cfg.clone(), db_dir.path()).expect("open sqlite store 1"),
    );
    let _rt1 = client1.runtime().enter();

    let shell1: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client1.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // 1. Legacy pre-v1.9.0 server accepts "#F59E0B" color, but strips "plush:poulpe" back to
    //    hash fallback "squircle". Reconcile must keep "plush:poulpe" and persist shape override only.
    shell1.update(cx, |s, _scx| {
        let mut legacy_resp = FabushiBotSummaryDto {
            bot_user_id: 11,
            owner_user_id: 42,
            agent_id: "bot-11-bot".to_string(),
            username: "bot_11_bot".to_string(),
            display_name: "11".to_string(),
            avatar_shape: "squircle".to_string(),
            avatar_color: "#F59E0B".to_string(),
            companion_chat_id: Some(811),
            ..Default::default()
        };
        s.reconcile_bot_avatar_after_save(
            &mut legacy_resp,
            Some("plush:poulpe"),
            Some("#F59E0B"),
        );
        assert_eq!(legacy_resp.avatar_shape, "plush:poulpe");
        assert_eq!(legacy_resp.avatar_color, "#F59E0B");

        let ovs = s.load_bot_avatar_overrides();
        let ov = ovs.get(&11).expect("override persisted for bot 11");
        assert_eq!(ov.avatar_shape.as_deref(), Some("plush:poulpe"));
        assert_eq!(ov.server_shape_at_save.as_deref(), Some("squircle"));
        assert_eq!(ov.avatar_color, None, "accepted color must not create redundant override");

        // 2. Subsequent catalog refresh returning legacy "squircle" keeps "plush:poulpe"
        let mut catalog_bots = vec![FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "squircle".to_string(),
            avatar_color: "#F59E0B".to_string(),
            ..Default::default()
        }];
        s.apply_bot_avatar_overrides_to_fabushi_bots(&mut catalog_bots);
        assert_eq!(catalog_bots[0].avatar_shape, "plush:poulpe");
        assert_eq!(catalog_bots[0].avatar_color, "#F59E0B");

        // 3. Subsequent fetch_dialogs returning legacy "squircle" keeps "plush:poulpe"
        let mut rich_chats = vec![HermesRichChatDto {
            chat_id: 811,
            title: "11".to_string(),
            is_bot: true,
            peer_user_id: Some(11),
            peer_avatar_shape: Some("squircle".to_string()),
            peer_avatar_color: Some("#F59E0B".to_string()),
            ..Default::default()
        }];
        s.apply_bot_avatar_overrides_to_rich_chats(&mut rich_chats);
        assert_eq!(rich_chats[0].peer_avatar_shape.as_deref(), Some("plush:poulpe"));

        // 4. Unrelated PATCH (e.g. preferred_model, requested_shape=None) keeps "plush:poulpe"
        let mut non_avatar_resp = FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "squircle".to_string(),
            avatar_color: "#F59E0B".to_string(),
            preferred_model: "gpt-4o".to_string(),
            ..Default::default()
        };
        s.reconcile_bot_avatar_after_save(&mut non_avatar_resp, None, None);
        assert_eq!(non_avatar_resp.avatar_shape, "plush:poulpe");

        // 5. Explicit Auto ("") color reset ignored by legacy server -> override preserves ""
        let mut auto_resp = FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "squircle".to_string(),
            avatar_color: "#F59E0B".to_string(),
            ..Default::default()
        };
        s.reconcile_bot_avatar_after_save(&mut auto_resp, Some("plush:poulpe"), Some(""));
        assert_eq!(auto_resp.avatar_shape, "plush:poulpe");
        assert_eq!(auto_resp.avatar_color, "");
    });

    // 6. Simulate full desktop app restart reopening the exact same SQLite directory
    drop(_rt1);
    let client2 = Arc::new(
        TelegramClient::open_with_dir(cfg, db_dir.path()).expect("reopen sqlite store 2"),
    );
    let _rt2 = client2.runtime().enter();
    let shell2: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client2.clone(), cx);
        s.is_authenticated = true;
        s
    });

    shell2.update(cx, |s, _scx| {
        let mut catalog_after_restart = vec![FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "squircle".to_string(),
            avatar_color: "#F59E0B".to_string(),
            ..Default::default()
        }];
        s.apply_bot_avatar_overrides_to_fabushi_bots(&mut catalog_after_restart);
        assert_eq!(
            catalog_after_restart[0].avatar_shape, "plush:poulpe",
            "shape override must survive full app restart via SQLite"
        );
        assert_eq!(
            catalog_after_restart[0].avatar_color, "",
            "Auto color override must survive full app restart via SQLite"
        );

        // 7. Remote edit from another device on an upgraded backend wins over stale local override
        let mut remote_modern = vec![FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "bloub:meduse".to_string(),
            avatar_color: "#3B82F6".to_string(),
            ..Default::default()
        }];
        s.apply_bot_avatar_overrides_to_fabushi_bots(&mut remote_modern);
        assert_eq!(remote_modern[0].avatar_shape, "bloub:meduse");
        assert_eq!(remote_modern[0].avatar_color, "#3B82F6");

        // 8. Upgraded backend accepting exact requested shape & color clears SQLite override cleanly
        let mut modern_resp = FabushiBotSummaryDto {
            bot_user_id: 11,
            avatar_shape: "bloub:triangle.curieux".to_string(),
            avatar_color: String::new(),
            ..Default::default()
        };
        s.reconcile_bot_avatar_after_save(
            &mut modern_resp,
            Some("bloub:triangle.curieux"),
            Some(""),
        );
        assert_eq!(modern_resp.avatar_shape, "bloub:triangle.curieux");
        assert_eq!(modern_resp.avatar_color, "");
        assert!(
            s.load_bot_avatar_overrides().is_empty(),
            "overrides must be removed once backend persists exact requested shape & color"
        );
    });
}

#[test]
fn muse_name_pill_displays_name_or_name_slash_topic_and_anchors_popover() {
    // Direct formatting checks
    assert_eq!(
        resolve_muse_stage_active_topic_label(None, false, "zh-CN"),
        None
    );
    assert_eq!(
        format_muse_stage_name_pill_label("微信公众号", None, false, "zh-CN"),
        "微信公众号"
    );
    assert_eq!(
        format_muse_stage_name_pill_label("微信公众号", Some("排版方案"), false, "zh-CN"),
        "微信公众号/排版方案"
    );
    assert_eq!(
        format_muse_stage_name_pill_label("微信公众号", None, true, "zh-CN"),
        "微信公众号/新话题"
    );
    assert_eq!(
        format_muse_stage_name_pill_label("Muse", None, true, "en"),
        "Muse/New topic"
    );
    assert_eq!(
        format_muse_stage_name_pill_label("微信公众号", Some("   "), false, "zh-CN"),
        "微信公众号"
    );

    // End-to-end ConversationStage topic lifecycle reflected in the name pill
    let mut stage = ConversationStage::new();
    stage.lang_id = "zh-CN".to_string();
    stage.set_chat(42, "微信公众号", "online", "微", 0x7C3AED);
    stage.add_message(sample_text_msg(1, true, "主聊天消息"));
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号"
    );

    // Clicking `+` starts a blank draft side chat -> name/新话题
    stage.begin_draft_side_chat();
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号/新话题"
    );

    // First outgoing message materializes and auto-titles the topic -> name/topic
    stage.add_message(sample_text_msg(2, true, "莲华藏世界排版"));
    let topic_tid = stage.active_thread_id.clone().expect("materialized topic id");
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号/莲华藏世界排版"
    );

    // Switching back to Main Chat restores plain chat name
    stage.apply_topbar_action(TopBarUiAction::SelectThread(None));
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号"
    );

    // Switching back to the side-chat topic restores name/topic
    stage.apply_topbar_action(TopBarUiAction::SelectThread(Some(topic_tid.clone())));
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号/莲华藏世界排版"
    );

    // Deleting the active side-chat topic returns to Main Chat with plain name
    stage.remove_thread_tab(&topic_tid);
    assert_eq!(
        format_muse_stage_name_pill_label(
            &stage.chat_title,
            stage.active_thread_label(),
            stage.draft_side_chat,
            &stage.lang_id,
        ),
        "微信公众号"
    );

    // Centered popover vertical anchor right under the name pill (zero hover gap)
    assert!((compute_muse_side_chats_popover_top_y(true, false, false, false) - 78.0).abs() < 0.01);
    assert!((compute_muse_side_chats_popover_top_y(false, false, false, false) - 74.0).abs() < 0.01);
    assert!((compute_muse_side_chats_popover_top_y(false, true, false, false) - 72.0).abs() < 0.01);
    assert!((compute_muse_side_chats_popover_top_y(true, false, true, false) - 94.0).abs() < 0.01);
    assert!((compute_muse_side_chats_popover_top_y(true, false, false, true) - 116.0).abs() < 0.01);
}

#[test]
fn muse_name_pill_hover_and_click_topic_switcher_state_machine() {
    let mut stage = ConversationStage::new();
    stage.set_chat(99, "微信公众号", "online", "微", 0x7C3AED);
    let tid = stage.append_and_focus_thread_tab("话题A");
    stage.select_thread_with_messages(None);
    stage.side_chats_suppress_hover_until = None;

    // 1. Hovering the name pill opens the topic switcher in unpinned hover mode
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(true));
    assert!(stage.side_chats_popover_open);
    assert!(!stage.side_chats_pinned_open);
    assert!(stage.side_chats_trigger_hovered);
    assert!(!stage.should_schedule_side_chats_hover_close());

    // 2. Moving pointer down from name pill into popover card keeps it open seamlessly
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(false));
    assert!(stage.should_schedule_side_chats_hover_close());
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsPopover(true));
    assert!(!stage.should_schedule_side_chats_hover_close());
    assert!(stage.side_chats_popover_open);

    // 3. Leaving popover card without pinning makes it eligible for grace auto-close
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsPopover(false));
    assert!(stage.should_schedule_side_chats_hover_close());

    // 4. Re-entering name pill and clicking it PINS the popover open instead of immediately closing it
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(true));
    assert!(!stage.should_schedule_side_chats_hover_close());
    stage.apply_topbar_action(TopBarUiAction::ToggleSideChatsPopover);
    assert!(stage.side_chats_popover_open);
    assert!(stage.side_chats_pinned_open);

    // Leaving trigger while pinned does NOT schedule hover auto-close
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(false));
    assert!(!stage.should_schedule_side_chats_hover_close());

    // 5. Clicking again while already pinned dismisses it and enforces brief hover cooldown
    stage.apply_topbar_action(TopBarUiAction::ToggleSideChatsPopover);
    assert!(!stage.side_chats_popover_open);
    assert!(!stage.side_chats_pinned_open);
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(true));
    assert!(
        !stage.side_chats_popover_open,
        "immediate hover jitter right after explicit click-close must not bounce popover back open"
    );

    // 6. Clicking name pill directly (even during hover cooldown) opens & pins it cleanly
    stage.apply_topbar_action(TopBarUiAction::ToggleSideChatsPopover);
    assert!(stage.side_chats_popover_open);
    assert!(stage.side_chats_pinned_open);

    // 7. Selecting a topic switches thread and closes the popover
    stage.apply_topbar_action(TopBarUiAction::SelectThread(Some(tid)));
    assert!(!stage.side_chats_popover_open);
    assert!(!stage.side_chats_pinned_open);
    assert_eq!(stage.active_thread_label(), Some("话题A"));

    // 8. Focusing search inside a hover-opened popover pins it open so mouse movement won't close mid-typing
    stage.side_chats_suppress_hover_until = None;
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(true));
    assert!(stage.side_chats_popover_open && !stage.side_chats_pinned_open);
    stage.apply_topbar_action(TopBarUiAction::FocusSideChatsSearch);
    assert!(stage.side_chats_search_focused);
    assert!(stage.side_chats_pinned_open);
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(false));
    assert!(!stage.should_schedule_side_chats_hover_close());

    // 9. Clicking the avatar opens profile card, closes topic switcher, and suppresses topic hover while profile is open
    stage.apply_topbar_action(TopBarUiAction::ToggleProfilePopover);
    assert!(stage.profile_popover_open);
    assert!(!stage.side_chats_popover_open);
    stage.side_chats_suppress_hover_until = None;
    stage.apply_topbar_action(TopBarUiAction::HoverSideChatsTrigger(true));
    assert!(
        !stage.side_chats_popover_open,
        "hovering name trigger must not open topic switcher while profile card is open"
    );
}

#[test]
fn test_v2127_chat_stage_single_avatar_and_three_dot_thinking_pill() {
    use gpui_telegram_desktop::components::bloub_avatar::{
        CHAT_THINKING_DOTS_BALL_PX, CHAT_THINKING_DOTS_HEIGHT_PX, CHAT_THINKING_DOTS_WIDTH_PX,
        WORKING_BADGE_BALL_SPECS, compute_chat_thinking_dots_layout,
    };

    // 1. Verify the chat thinking 3-dot pill reuses the exact 3 sidebar felt-ball assets & hop motion.
    let dark = compute_chat_thinking_dots_layout(true, false, 240);
    let light = compute_chat_thinking_dots_layout(false, false, 240);
    let reduced = compute_chat_thinking_dots_layout(true, true, 240);
    assert_eq!(dark.width_px, CHAT_THINKING_DOTS_WIDTH_PX);
    assert_eq!(dark.height_px, CHAT_THINKING_DOTS_HEIGHT_PX);
    assert_eq!(dark.ball_size_px, CHAT_THINKING_DOTS_BALL_PX);
    assert_eq!(dark.ball_count, 3);
    assert_eq!(dark.ball_asset_paths[0], WORKING_BADGE_BALL_SPECS[0].0);
    assert_eq!(dark.ball_asset_paths[1], WORKING_BADGE_BALL_SPECS[1].0);
    assert_eq!(dark.ball_asset_paths[2], WORKING_BADGE_BALL_SPECS[2].0);
    assert_ne!(dark.bg_rgb, light.bg_rgb);
    assert!(!dark.balls_paused);
    assert!(reduced.balls_paused);
    assert!(
        dark.ball_hops.iter().any(|(dy, _, _)| *dy < -0.1),
        "animated chat 3-dot pill must hop vertically at t=240ms: {:?}",
        dark.ball_hops
    );
    assert!(
        reduced.ball_hops.iter().all(|(dy, _, _)| dy.abs() < 0.001),
        "reduced-motion chat 3-dot pill must freeze vertical hops: {:?}",
        reduced.ball_hops
    );

    // 2. Verify conversation_stage.rs renders ONLY the top header avatar and uses the 3-dot pill
    //    (not a second animated bot avatar) inside `StageThinkingPresentation::BotActivity`.
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let stage_src = std::fs::read_to_string(manifest_dir.join("src/views/conversation_stage.rs"))
        .expect("read conversation_stage.rs");
    let bot_act_start = stage_src
        .find("thinking_presentation == StageThinkingPresentation::BotActivity")
        .expect("BotActivity thinking block");
    let bot_act_end = stage_src[bot_act_start..]
        .find("stage-direct-dm-typing-strip")
        .map(|off| bot_act_start + off)
        .expect("end of BotActivity thinking block");
    let bot_act_block = &stage_src[bot_act_start..bot_act_end];
    assert!(
        bot_act_block.contains("render_live_working_balls_pill")
            && bot_act_block.contains("stage-bot-thinking-dots"),
        "chat thinking indicator must render the 3-dot felt-ball hopping pill"
    );
    assert!(
        !bot_act_block.contains("render_fabushi_plush_avatar_interactive")
            && !bot_act_block.contains("render_grok_bot_avatar"),
        "chat thinking indicator must NOT render a duplicate animated bot avatar alongside the top header avatar"
    );
    assert!(
        stage_src.contains("render_muse_apple_stage_header"),
        "top header avatar must remain present in conversation_stage.rs"
    );
}

#[test]
fn test_v2127_fullscreen_minimized_bot_dock_uses_live_bot_avatar_and_activity_pill() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fusion_src =
        std::fs::read_to_string(manifest_dir.join("src/views/app_shell/shell_bot_fusion.rs"))
            .expect("read shell_bot_fusion.rs");
    let min_start = fusion_src
        .find("FullViewBotDockMode::MinimizedIcon =>")
        .expect("MinimizedIcon arm");
    let min_end = fusion_src[min_start..]
        .find("FullViewBotDockMode::ComposerBar =>")
        .map(|off| min_start + off)
        .expect("end of MinimizedIcon arm");
    let min_block = &fusion_src[min_start..min_end];
    assert!(
        !min_block.contains("OpenBotStageIcon::MessageCircle"),
        "fullscreen minimized message button must replace generic MessageCircle icon with the corresponding bot avatar"
    );
    assert!(
        min_block.contains("make_live_avatar")
            && min_block.contains("fullview-bot-dock-activity-pill")
            && min_block.contains("set_live_avatar_group_hover"),
        "fullscreen minimized button must render live interactive bot avatar with hover reaction and activity pill"
    );

    let obs_src =
        std::fs::read_to_string(manifest_dir.join("src/views/app_shell/shell_observers.rs"))
            .expect("read shell_observers.rs");
    assert!(
        obs_src.contains("s.bot_activity_detail.hash(&mut h);"),
        "AppShell stage observer must hash bot_activity_detail so fullscreen bot avatar activity pill stays live"
    );
}



