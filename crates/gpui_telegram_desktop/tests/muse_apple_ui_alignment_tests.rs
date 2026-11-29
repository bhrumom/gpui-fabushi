//! Comprehensive unit & state-machine tests verifying the Muse / Apple Messages UI refactor:
//! 1. Apple Messages / Muse dark & light bubble palette tokens,
//! 2. Top header decluttering (model picker & new-thread button removed from top header),
//! 3. Floating Side-Chats popover state, per-thread message isolation, auto-titling & chat-switch persistence,
//! 4. Inline Composer model selector & side-chat placeholder sync,
//! 5. Floating Assistant Profile Card route & decluttered 3-tab Bot Profile state,
//! 6. Right Sidebar New Tab (`+ 新标签页`), custom tabs (`Page` / `Terminal` / `Presentation`),
//!    Fullscreen View entry from New Tab, and 3-state Floating Bot Dock transitions.

use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::{
    FullViewBotDockMode, OpenBotRightSidePanelState, WorkspaceCustomTabKind,
};
use gpui_telegram_desktop::views::canonical_composer::CanonicalComposer;
use gpui_telegram_desktop::views::context_inspector::{
    ContextInspector, ContextInspectorRenderRoute,
};
use gpui_telegram_desktop::views::conversation_stage::{
    ConversationStage, DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};
use gpui_telegram_desktop::views::drawer::bot_computer_inspector::compute_openbot_bot_settings_layout;
use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
use gpui_telegram_desktop::views::stage::stage_bars::{
    compute_openbot_header_layout, OpenBotHeaderProps,
};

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

    // Exiting full view resets maximized & dock mode cleanly
    sp.set_full_view_bot_dock_mode(FullViewBotDockMode::MinimizedIcon);
    sp.exit_full_view();
    assert!(!sp.state.maximized);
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

    let text = "已全程使用 (Obscura) 完成!";
    let ob_pos = text.find("Obscura").unwrap() + 2;
    assert_eq!(&text[word_range_at(text, ob_pos)], "Obscura");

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


