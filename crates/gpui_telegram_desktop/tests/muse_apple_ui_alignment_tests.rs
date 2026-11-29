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
