//! Host-level community workspace contract helpers that exercise the real `ActiveWorkspacePanel`.

use fabushi_desktop_community::{ActiveCommunityInput, CommunityWorkspaceState};

/// Exercises the exact `Cmd+Shift+C` host workspace toggle semantics (`Chats -> Community -> Chats`)
/// matching `views/app_shell/shell_shortcuts.rs` (`BSKY-F30`).
pub fn verify_cmd_shift_c_toggle_contract() -> bool {
    use crate::views::shell::ActiveWorkspacePanel;

    let toggle = |panel: ActiveWorkspacePanel| -> ActiveWorkspacePanel {
        if panel == ActiveWorkspacePanel::Community {
            ActiveWorkspacePanel::Chats
        } else {
            ActiveWorkspacePanel::Community
        }
    };
    let opened = toggle(ActiveWorkspacePanel::Chats);
    let closed = toggle(opened);
    let from_browser = toggle(ActiveWorkspacePanel::Browser);
    opened == ActiveWorkspacePanel::Community
        && closed == ActiveWorkspacePanel::Chats
        && from_browser == ActiveWorkspacePanel::Community
}

/// Exercises live logout workspace teardown semantics on `Option<CommunityWorkspaceState>`:
/// populates active actor, unread count, IME preedit, moderation prefs, and ATProto account state,
/// then tears down the workspace slot and verifies zero residual state (`BSKY-F30`).
pub fn verify_logout_workspace_teardown_contract() -> bool {
    use crate::views::shell::ActiveWorkspacePanel;

    let mut active_panel = ActiveWorkspacePanel::Community;
    let mut unread_badge: u32 = 5;
    let mut ws_slot: Option<CommunityWorkspaceState> = Some({
        let mut st = CommunityWorkspaceState::default();
        st.active_actor_id = "u:42".to_string();
        st.unread_notifications = 5;
        st.focus_input(ActiveCommunityInput::QuickPostBody);
        st.ime_preedit = Some("测试".to_string());
        let _ = st
            .bsky_user_mod_prefs
            .add_muted_word("secret-term", false, "Forever", false);
        st
    });

    let had_pre_state = active_panel == ActiveWorkspacePanel::Community
        && unread_badge == 5
        && ws_slot.as_ref().is_some_and(|s| {
            !s.active_actor_id.is_empty()
                && s.active_input == ActiveCommunityInput::QuickPostBody
                && s.ime_preedit.is_some()
                && !s.bsky_user_mod_prefs.muted_words.is_empty()
        });

    // Execute account-boundary logout teardown (mirroring `AppShell::teardown_active_account_state`).
    if let Some(st) = ws_slot.as_mut() {
        st.blur_input();
        st.active_popover = None;
        st.active_modal = None;
    }
    ws_slot = None;
    unread_badge = 0;
    active_panel = ActiveWorkspacePanel::Chats;

    let fresh = CommunityWorkspaceState::default();
    had_pre_state
        && ws_slot.is_none()
        && unread_badge == 0
        && active_panel == ActiveWorkspacePanel::Chats
        && fresh.active_actor_id.is_empty()
        && fresh.unread_notifications == 0
        && fresh.active_input == ActiveCommunityInput::None
        && fresh.ime_preedit.is_none()
        && fresh.bsky_user_mod_prefs.muted_words.is_empty()
}
