//! Keyboard shortcuts, window key dispatch, inspector toggle, language toggle, and nav switching.

use gpui::{ClipboardItem, Context, KeyDownEvent, Window};
use opencode_core::{HostOs, KeyBind, KeyChord, KeyCode, Keymap, Modifiers, OverlayStack};

use crate::views::app_shell::shell_input_ime::ShellInputTarget;
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::content_hub::{ContentHubInputTarget, ContentHubSection};
use crate::views::global_tasks_workspace::TasksWorkspaceTab;
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::command_palette::{MOD_HOLD_TAB_HINT_DELAY_MS, PaletteScope};
use crate::views::openbot::{ServerPlatform, ShortcutChord};
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{
    ActiveWorkspacePanel, AppShell, nav_destination_for_shortcut_digit, next_tdesktop_theme_cycle,
    toggled_language_code,
};
use crate::views::tdesktop_theme::tr_str;

/// Translates a desktop keystroke into an [`opencode_core::KeyChord`] normalized for `os`.
pub fn shell_key_to_opencode_chord(
    key: &str,
    shift: bool,
    ctrl: bool,
    alt: bool,
    platform: bool,
    os: HostOs,
) -> Option<KeyChord> {
    let key_code = match key.to_ascii_lowercase().as_str() {
        "tab" | "backtab" => KeyCode::Tab,
        "enter" | "return" => KeyCode::Enter,
        "escape" | "esc" => KeyCode::Escape,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => KeyCode::Char(ch),
                _ => return None,
            }
        }
    };
    let mods = Modifiers {
        primary: platform || (ctrl && os != HostOs::MacOs),
        ctrl,
        alt,
        shift,
    };
    Some(KeyChord::new(mods, key_code).normalize_for_os(os))
}

/// Builds the default per-OS [`Keymap`] for shell shortcut lookup and formatting.
pub fn default_shell_keymap() -> Keymap {
    Keymap::for_os(HostOs::current())
}

/// Validates an [`OverlayStack`] configuration for shortcut priority checks.
pub fn shell_keymap_overlay_stack_probe() -> OverlayStack {
    OverlayStack::new()
}

fn map_shell_key_to_openbot_code(key_lower: &str) -> Option<&'static str> {
    match key_lower {
        "k" => Some("KeyK"),
        "b" => Some("KeyB"),
        "f" => Some("KeyF"),
        "," => Some("Comma"),
        "." => Some("Period"),
        "e" => Some("KeyE"),
        "/" | "?" => Some("Slash"),
        "[" => Some("BracketLeft"),
        "]" => Some("BracketRight"),
        "n" => Some("KeyN"),
        "t" => Some("KeyT"),
        "z" => Some("KeyZ"),
        "y" => Some("KeyY"),
        "=" | "+" => Some("Equal"),
        "-" => Some("Minus"),
        _ => None,
    }
}

impl AppShell {
    /// Synchronizes `ContextInspector` open state with `ConversationStage::is_inspector_open`.
    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if !open && self.is_inspector_bot_input_active(cx) {
            self.clear_all_ime_preedits(cx);
        }
        self.inspector.update(cx, |insp, insp_cx| {
            if open {
                insp.open();
            } else {
                insp.close();
            }
            insp_cx.notify();
        });
        self.stage.update(cx, |st, st_cx| {
            st.is_inspector_open = open;
            st_cx.notify();
        });
        cx.notify();
    }

    /// Toggles the active interface language (`zh-CN` <-> `en-US`) and persists preferences.
    pub fn toggle_language(&mut self, cx: &mut Context<Self>) {
        let next_lang = toggled_language_code(&self.preferences.localization.language_code);
        self.update_preferences(cx, |p| {
            p.localization.language_code = next_lang.to_string();
        });
    }

    /// Switches to a `NavDestination` panel and synchronizes `NavRail` + workspace data cleanly.
    pub fn activate_nav_destination(&mut self, dest: NavDestination, cx: &mut Context<Self>) {
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        if matches!(
            dest,
            NavDestination::Chats
                | NavDestination::Folders
                | NavDestination::SavedMessages
                | NavDestination::Calls
                | NavDestination::Browser
                | NavDestination::Community
                | NavDestination::Scenes
                | NavDestination::OrcaBots
                | NavDestination::OrcaIde
                | NavDestination::OpenBot
                | NavDestination::TaskCenter
                | NavDestination::McpTools
        ) {
            self.cleanup_settings_panel_if_active(cx);
        } else if dest == NavDestination::TalkMode {
            self.stop_settings_mic_test_capture(cx);
        }
        self.last_handled_nav_dest = Some(dest);
        let nav_trigger = self.nav_rail.update(cx, |r, r_cx| {
            r.set_active_destination(dest);
            r_cx.notify();
            r.trigger_counter
        });
        self.last_handled_nav_trigger = nav_trigger;
        if dest != NavDestination::Browser {
            self.hide_browser_native_webview(cx);
        }
        if dest != NavDestination::Community {
            self.leave_community_panel_if_active(cx);
        }
        if dest != NavDestination::Scenes {
            self.leave_scenes_panel_if_active(cx);
        }
        match dest {
            NavDestination::Chats | NavDestination::Folders => {
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.sync_apple_sidebar_to_active_panel(cx);
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.cancel_compose_mode();
                    sb.is_account_popover_open = false;
                    match dest {
                        NavDestination::Chats => sb.select_folder("All"),
                        NavDestination::Folders => {
                            if let Some(first_folder) = sb
                                .folders
                                .iter()
                                .find(|(f, _)| f != "All")
                                .map(|(f, _)| f.clone())
                            {
                                sb.select_folder(first_folder);
                            }
                        }
                        _ => {}
                    }
                    sb_cx.notify();
                });
                if self.composer.read(cx).is_compose_isolated
                    && !self.is_compose_or_creation_modal_active(cx)
                {
                    self.exit_compose_or_modal_isolation(true, cx);
                } else {
                    self.sync_compose_state_to_composer(true, cx);
                }
                self.stage.update(cx, |st, st_cx| {
                    st.more_menu_open = false;
                    st.ttl_submenu_open = false;
                    st_cx.notify();
                });
            }
            NavDestination::SavedMessages => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用云端收藏夹",
                    "Sign in to access Saved Messages",
                    cx,
                ) {
                    return;
                }
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.sync_apple_sidebar_to_active_panel(cx);
                let target_saved = {
                    let sb = self.sidebar.read(cx);
                    sb.saved_messages_id.or_else(|| {
                        let uid = self.session_sync.user_id?;
                        sb.dialogs.iter().find(|d| d.id == uid).map(|d| d.id)
                    })
                };
                let was_isolated = self.composer.read(cx).is_compose_isolated;
                let prev_active = self.stage.read(cx).active_chat_id;
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.cancel_compose_mode();
                    sb.is_account_popover_open = false;
                    if let Some(saved_id) = target_saved {
                        sb.select_dialog(saved_id);
                    }
                    sb_cx.notify();
                });
                if let Some(saved_id) = target_saved {
                    if prev_active == Some(saved_id) {
                        if was_isolated && !self.is_compose_or_creation_modal_active(cx) {
                            self.exit_compose_or_modal_isolation(true, cx);
                        } else {
                            self.sync_compose_state_to_composer(true, cx);
                        }
                        self.sync_selected_chat_inspector_and_stage(saved_id, cx);
                    } else {
                        // Keep `is_compose_isolated == true` across `sync_selected_chat_inspector_and_stage`
                        // so the previous chat's saved draft is never flushed/overwritten before switching.
                        self.sync_selected_chat_inspector_and_stage(saved_id, cx);
                        if was_isolated && !self.is_compose_or_creation_modal_active(cx) {
                            self.finish_compose_isolation_for_switched_chat(saved_id, cx);
                        } else {
                            self.clear_compose_isolation_snapshot();
                            self.sync_compose_state_to_composer(true, cx);
                        }
                    }
                } else if was_isolated && !self.is_compose_or_creation_modal_active(cx) {
                    self.exit_compose_or_modal_isolation(true, cx);
                } else {
                    self.sync_compose_state_to_composer(true, cx);
                }
                self.stage.update(cx, |st, st_cx| {
                    st.more_menu_open = false;
                    st.ttl_submenu_open = false;
                    st_cx.notify();
                });
            }
            NavDestination::Calls => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用语音与视频通话",
                    "Sign in to make voice and video calls",
                    cx,
                ) {
                    return;
                }
                let shell = &mut *self;
                shell.active_panel = ActiveWorkspacePanel::Calls;
                shell.sync_calls_history(cx);
            }
            NavDestination::TalkMode => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用实时语音通话模式",
                    "Sign in to start Talk Mode",
                    cx,
                ) {
                    return;
                }
                let active_chat =
                    crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    );
                if self.is_active_chat_bot(cx) {
                    self.start_ai_talk_mode_session(false, cx);
                } else if let Some(pid) = self.current_peer_user_id(cx) {
                    let name = self.stage.read(cx).chat_title.clone();
                    self.start_webrtc_call(pid, name, false, cx);
                } else if let Some(cid) =
                    active_chat.filter(|&c| self.is_chat_group_or_channel(c, cx))
                {
                    let title = self.stage.read(cx).chat_title.clone();
                    self.start_or_join_group_call(cid, title, false, cx);
                } else {
                    self.show_talk_mode(cx);
                }
            }
            NavDestination::RemoteComputer => {
                self.open_remote_computers_hub(cx);
            }
            NavDestination::Browser => {
                self.open_browser_workspace(cx);
            }
            NavDestination::Community => {
                self.open_community_workspace(cx);
            }
            NavDestination::Scenes => {
                let _ = self.open_moments_vertical_tab(
                    crate::views::community::MomentsFeedTab::CodeScenes,
                    cx,
                );
            }
            NavDestination::OrcaBots => {
                let _ = self.open_orca_bots_workspace(cx);
            }
            NavDestination::OrcaIde => {
                let _ = self.open_orca_ide_workspace(cx);
            }
            NavDestination::TaskCenter => {
                self.active_panel = ActiveWorkspacePanel::TaskCenter;
                self.tasks_workspace
                    .update(cx, |w, _| w.set_tab(TasksWorkspaceTab::Tasks));
                self.refresh_tasks_and_mcp(cx);
            }
            NavDestination::McpTools => {
                self.active_panel = ActiveWorkspacePanel::McpTools;
                self.tasks_workspace
                    .update(cx, |w, _| w.set_tab(TasksWorkspaceTab::McpTools));
                self.refresh_tasks_and_mcp(cx);
            }
            NavDestination::Settings => {
                if self.active_panel == ActiveWorkspacePanel::Settings {
                    self.settings_router.update(cx, |sr, scx| {
                        sr.settings_stack.clear();
                        sr.navigate_to(SettingsSectionType::Main, false, scx);
                    });
                } else {
                    self.navigate_settings_to(SettingsSectionType::Main, cx);
                }
            }
            NavDestination::OpenBot => {
                self.open_openbot_workspace(cx);
            }
        }
        if matches!(
            dest,
            NavDestination::Calls
                | NavDestination::TalkMode
                | NavDestination::RemoteComputer
                | NavDestination::Browser
                | NavDestination::Community
                | NavDestination::Scenes
                | NavDestination::OrcaBots
                | NavDestination::OrcaIde
                | NavDestination::TaskCenter
                | NavDestination::McpTools
                | NavDestination::Settings
                | NavDestination::OpenBot
        ) {
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.cancel_compose_mode();
                sb.is_account_popover_open = false;
                sb_cx.notify();
            });
            if self.composer.read(cx).is_compose_isolated
                && !self.is_compose_or_creation_modal_active(cx)
            {
                self.exit_compose_or_modal_isolation(true, cx);
            } else {
                self.sync_compose_state_to_composer(true, cx);
            }
            self.stage.update(cx, |st, st_cx| {
                st.more_menu_open = false;
                st.ttl_submenu_open = false;
                st_cx.notify();
            });
            self.sync_apple_sidebar_to_active_panel(cx);
        }
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();
    }

    /// Processes Cmd/Ctrl-prefixed shell and workspace keyboard shortcuts.
    pub fn handle_shortcut_key(
        &mut self,
        key: &str,
        is_shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let key_lower = key.to_ascii_lowercase();
        if !self.overlays.login_modal_open && self.overlays.is_passcode_locked {
            if self.try_handle_unified_shortcut_key(
                &ShellInputTarget::PasscodeLock,
                &key_lower,
                is_shift,
                cx,
            ) {
                return true;
            }
            match key_lower.as_str() {
                "u" => {
                    self.clear_active_field(cx);
                    return true;
                }
                _ => return true,
            }
        }
        if !self.overlays.login_modal_open && self.has_active_orca_security_modal(cx) {
            return true;
        }
        if !self.overlays.login_modal_open {
            self.record_user_activity();
        }
        let target = self.resolve_input_target(cx);
        if target == ShellInputTarget::Absorbed
            && self.is_embedded_webview_or_browser_owning_keyboard(cx)
        {
            return true;
        }
        let publish_modal_ime_active = target == ShellInputTarget::PublishReviewModal
            && self.is_publish_review_modal_input_active(cx);
        let content_hub_ime_active = target == ShellInputTarget::ContentHubInput;
        if target == ShellInputTarget::SidePanelCustomTabEditor {
            let is_page = self.active_editable_custom_tab().is_some_and(|t| {
                t.kind == crate::views::app_shell::shell_bot_fusion::WorkspaceCustomTabKind::Page
            });
            if is_page {
                match key_lower.as_str() {
                    "a" if !is_shift => {
                        self.clear_all_ime_preedits(cx);
                        if let Some(tab) = self.active_editable_custom_tab_mut() {
                            tab.doc_editor.select_all(&tab.body);
                        }
                        crate::components::ui::notify_caret_activity();
                        cx.notify();
                        return true;
                    }
                    "c" if !is_shift => {
                        if let Some(sel) = self
                            .active_editable_custom_tab()
                            .and_then(|t| t.doc_editor.selected_text(&t.body))
                            .map(str::to_string)
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(sel));
                            return true;
                        }
                    }
                    "x" if !is_shift => {
                        let mut cut_sel: Option<String> = None;
                        let mut save_bot_doc_tab_id: Option<String> = None;
                        if let Some(tab) = self.active_editable_custom_tab_mut() {
                            if let Some(s) = tab
                                .doc_editor
                                .selected_text(&tab.body)
                                .map(str::to_string)
                            {
                                cut_sel = Some(s);
                                tab.doc_editor.backspace(&mut tab.body, false);
                                if let Some(ref mut d) = tab.bot_doc {
                                    d.dirty = true;
                                    save_bot_doc_tab_id = Some(tab.id.clone());
                                }
                            }
                        }
                        if let Some(sel) = cut_sel {
                            cx.write_to_clipboard(ClipboardItem::new_string(sel));
                            if let Some(tid) = save_bot_doc_tab_id {
                                self.save_custom_tab_if_bot_doc(&tid, false, cx);
                            } else {
                                self.schedule_workspace_tab_session_save(cx);
                            }
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }
                        return true;
                    }
                    "z" | "y" => {
                        let do_redo = key_lower == "y" || is_shift;
                        let mut changed = false;
                        let mut save_bot_doc_tab_id: Option<String> = None;
                        if let Some(tab) = self.active_editable_custom_tab_mut() {
                            changed = if do_redo {
                                tab.doc_editor.redo(&mut tab.body)
                            } else {
                                tab.doc_editor.undo(&mut tab.body)
                            };
                            if changed {
                                if let Some(ref mut d) = tab.bot_doc {
                                    d.dirty = true;
                                    save_bot_doc_tab_id = Some(tab.id.clone());
                                }
                            }
                        }
                        if changed {
                            if let Some(tid) = save_bot_doc_tab_id {
                                self.save_custom_tab_if_bot_doc(&tid, false, cx);
                            } else {
                                self.schedule_workspace_tab_session_save(cx);
                            }
                        }
                        crate::components::ui::notify_caret_activity();
                        cx.notify();
                        return true;
                    }
                    "b" if !is_shift => {
                        if let Some(tid) = self.active_editable_custom_tab().map(|t| t.id.clone())
                        {
                            self.apply_side_doc_toolbar_cmd(
                                &tid,
                                crate::views::app_shell::side_panel_markdown_editor::MarkdownToolbarCmd::Bold,
                                cx,
                            );
                        }
                        return true;
                    }
                    "i" if !is_shift => {
                        if let Some(tid) = self.active_editable_custom_tab().map(|t| t.id.clone())
                        {
                            self.apply_side_doc_toolbar_cmd(
                                &tid,
                                crate::views::app_shell::side_panel_markdown_editor::MarkdownToolbarCmd::Italic,
                                cx,
                            );
                        }
                        return true;
                    }
                    "s" if !is_shift => {
                        self.save_active_custom_tab_if_bot_doc(true, cx);
                        self.schedule_workspace_tab_session_save(cx);
                        return true;
                    }
                    "left" | "right" | "up" | "down" => {
                        if self.ime.ime_preedit.is_none() {
                            if let Some(tab) = self.active_editable_custom_tab_mut() {
                                tab.doc_editor.move_cursor(
                                    &tab.body,
                                    &key_lower,
                                    is_shift,
                                    false,
                                    true,
                                );
                            }
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }
                        return true;
                    }
                    "backspace" => {
                        self.clear_all_ime_preedits(cx);
                        let mut changed = false;
                        let mut save_bot_doc_tab_id: Option<String> = None;
                        if let Some(tab) = self.active_editable_custom_tab_mut() {
                            changed = tab.doc_editor.delete_to_line_start(&mut tab.body);
                            if changed {
                                if let Some(ref mut d) = tab.bot_doc {
                                    d.dirty = true;
                                    save_bot_doc_tab_id = Some(tab.id.clone());
                                }
                            }
                        }
                        if changed {
                            if let Some(tid) = save_bot_doc_tab_id {
                                self.save_custom_tab_if_bot_doc(&tid, false, cx);
                            } else {
                                self.schedule_workspace_tab_session_save(cx);
                            }
                        }
                        crate::components::ui::notify_caret_activity();
                        cx.notify();
                        return true;
                    }
                    _ => {}
                }
            }
        }
        if target == ShellInputTarget::AuthWizard {
            let handled = self.auth_wizard.update(cx, |w, wcx| {
                w.handle_shortcut_key_with_shift(&key_lower, is_shift, wcx)
            });
            if handled {
                cx.notify();
                return true;
            }
        }
        if self.try_handle_unified_shortcut_key(&target, &key_lower, is_shift, cx) {
            return true;
        }
        match key_lower.as_str() {
            "v" => {
                if matches!(
                    target,
                    ShellInputTarget::Composer
                        | ShellInputTarget::AppleCompose
                        | ShellInputTarget::OpenBotInput
                ) {
                    let pasted_images =
                        crate::views::composer::clipboard_image::read_clipboard_image_paths(cx);
                    if !pasted_images.is_empty() {
                        self.composer.update(cx, |c, ccx| {
                            c.stage_attachments(pasted_images);
                            ccx.notify();
                        });
                        cx.notify();
                        return true;
                    }
                }
                if let Some(clip_text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.insert_committed_text(&clip_text, cx);
                }
                return true;
            }
            "c" if !is_shift && (publish_modal_ime_active || content_hub_ime_active) => {
                let (committed, _) = self.active_text_and_preedit(cx);
                if !committed.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(committed));
                }
                return true;
            }
            "c" if !is_shift
                && self.active_panel == ActiveWorkspacePanel::Chats
                && !self.has_blocking_modal_or_fullscreen_overlay_for_shortcuts(cx) =>
            {
                let composer_sel = {
                    let cmp = self.composer.read(cx);
                    if target == ShellInputTarget::Composer || cmp.is_input_focused {
                        cmp.editor
                            .selected_text(&cmp.ime_machine)
                            .map(str::to_string)
                    } else {
                        None
                    }
                };
                if let Some(sel) = composer_sel {
                    cx.write_to_clipboard(ClipboardItem::new_string(sel));
                    return true;
                }
                let copied_stage = self.stage.update(cx, |st, scx| {
                    st.copy_selected_message_text_to_clipboard(scx)
                });
                if copied_stage {
                    return true;
                }
            }
            "x" if !is_shift && target == ShellInputTarget::Composer => {
                let cut_text = self.composer.update(cx, |c, ccx| {
                    let sel = c
                        .editor
                        .selected_text(&c.ime_machine)
                        .map(str::to_string);
                    if sel.is_some() {
                        c.finish_text_selection_drag();
                        c.editor.backspace_or_delete_sel(&mut c.ime_machine);
                        c.sync_autocomplete();
                        ccx.notify();
                    }
                    sel
                });
                if let Some(sel) = cut_text {
                    cx.write_to_clipboard(ClipboardItem::new_string(sel));
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                }
                return true;
            }
            "z" if target == ShellInputTarget::Composer => {
                self.composer.update(cx, |c, ccx| {
                    c.finish_text_selection_drag();
                    if is_shift {
                        c.editor.redo(&mut c.ime_machine);
                    } else {
                        c.editor.undo(&mut c.ime_machine);
                    }
                    c.sync_autocomplete();
                    ccx.notify();
                });
                crate::components::ui::notify_caret_activity();
                cx.notify();
                return true;
            }
            "left" | "right" | "up" | "down" if target == ShellInputTarget::Composer => {
                if !self.composer.read(cx).ime_machine.is_composing() {
                    self.composer.update(cx, |c, ccx| {
                        c.is_input_focused = true;
                        c.finish_text_selection_drag();
                        match key_lower.as_str() {
                            "left" => c.editor.move_line_start(&mut c.ime_machine, is_shift),
                            "right" => c.editor.move_line_end(&mut c.ime_machine, is_shift),
                            "up" => c.editor.move_home(&mut c.ime_machine, is_shift),
                            "down" => c.editor.move_end(&mut c.ime_machine, is_shift),
                            _ => {}
                        }
                        c.sync_autocomplete();
                        ccx.notify();
                    });
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                }
                return true;
            }
            "a" if publish_modal_ime_active || content_hub_ime_active => {
                if publish_modal_ime_active {
                    self.content_hub.update(cx, |h, hcx| {
                        let _ = h.publish_modal.select_all_active_field();
                        hcx.notify();
                    });
                } else {
                    self.content_hub.update(cx, |h, hcx| {
                        let _ = h.select_all_active_input();
                        hcx.notify();
                    });
                }
                cx.notify();
                return true;
            }
            "a" if is_shift
                && !self.overlays.login_modal_open
                && !publish_modal_ime_active
                && !content_hub_ime_active =>
            {
                self.toggle_auto_accept_shortcut(cx);
                return true;
            }
            "a" => match target {
                ShellInputTarget::Composer => {
                    self.clear_all_ime_preedits(cx);
                    self.composer.update(cx, |c, ccx| {
                        c.is_input_focused = true;
                        c.editor.selector_search_focused = false;
                        c.finish_text_selection_drag();
                        if c.ime_machine.is_composing() {
                            c.ime_machine.on_ime_cancel();
                        }
                        c.editor.select_all(&mut c.ime_machine);
                        c.sync_autocomplete();
                        ccx.notify();
                    });
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                    return true;
                }
                ShellInputTarget::AuthWizard => {
                    self.auth_wizard.update(cx, |w, wcx| {
                        let _ = w.handle_shortcut_key("a", wcx);
                    });
                    cx.notify();
                    return true;
                }
                ShellInputTarget::ContentReportModal => {
                    if let Some(m) = self.overlays.content_report_modal.as_mut() {
                        let _ = m.select_all();
                        cx.notify();
                    }
                    return true;
                }
                ShellInputTarget::OpenBotInput => {
                    // Allow OpenBot workspace shortcuts below to handle Cmd/Ctrl+A.
                }
                _ => {
                    // Never clear or wipe text on Cmd/Ctrl+A.
                    return true;
                }
            },
            "backspace" if target == ShellInputTarget::Composer => {
                self.clear_all_ime_preedits(cx);
                self.composer.update(cx, |c, ccx| {
                    c.finish_text_selection_drag();
                    if c.ime_machine.is_composing() {
                        c.ime_machine.on_ime_cancel();
                    } else {
                        c.editor.delete_to_line_start(&mut c.ime_machine);
                    }
                    c.sync_autocomplete();
                    ccx.notify();
                });
                crate::components::ui::notify_caret_activity();
                cx.notify();
                return true;
            }
            "delete" if target == ShellInputTarget::Composer => {
                self.clear_all_ime_preedits(cx);
                self.composer.update(cx, |c, ccx| {
                    c.finish_text_selection_drag();
                    if c.ime_machine.is_composing() {
                        c.ime_machine.on_ime_cancel();
                    } else {
                        c.editor.delete_forward(&mut c.ime_machine);
                    }
                    c.sync_autocomplete();
                    ccx.notify();
                });
                crate::components::ui::notify_caret_activity();
                cx.notify();
                return true;
            }
            "backspace" | "u" => {
                self.clear_active_field(cx);
                return true;
            }
            "d" => {
                let next = next_tdesktop_theme_cycle(self.theme_state.theme_mode);
                self.apply_theme_selection(next, None, None, cx);
                return true;
            }
            "l" => {
                if is_shift && self.is_authenticated && self.has_local_passcode_configured() {
                    self.lock_app_now(cx);
                } else {
                    self.toggle_language(cx);
                }
                return true;
            }
            _ => {}
        }

        if !self.overlays.login_modal_open
            && self.has_blocking_modal_or_fullscreen_overlay_for_shortcuts(cx)
        {
            return true;
        }

        if self.overlays.login_modal_open || !self.preferences.shortcuts_enabled {
            return false;
        }

        if self.sidebar.read(cx).is_account_popover_open && key_lower != "e" {
            return true;
        }

        // Dual-surface toggle: Cmd+0 / Ctrl+0 and Cmd+Shift+O / Ctrl+Shift+O toggle
        // ActiveWorkspacePanel::OpenBot <-> ActiveWorkspacePanel::Chats while leaving
        // `nav_destination_for_shortcut_digit("0") == None` (TRAP #2) untouched.
        if key_lower == "0" || (key_lower == "o" && is_shift) {
            if self.active_panel == ActiveWorkspacePanel::OpenBot {
                self.activate_nav_destination(NavDestination::Chats, cx);
            } else {
                self.activate_nav_destination(NavDestination::OpenBot, cx);
            }
            return true;
        }

        // When inside the OpenBot workspace, forward OpenBot-native shortcuts into
        // `OpenBotWorkspaceShell` while keeping Telegram `Cmd+1..9` direct jumps available.
        if self.active_panel == ActiveWorkspacePanel::OpenBot {
            if key_lower == "enter" {
                if let Some(ws) = self.openbot_workspace.clone() {
                    ws.update(cx, |shell, wcx| {
                        shell.handle_enter(true);
                        wcx.notify();
                    });
                    cx.notify();
                    return true;
                }
            }
            if let Some(code) = map_shell_key_to_openbot_code(&key_lower) {
                if let Some(ws) = self.openbot_workspace.clone() {
                    let handled = ws.update(cx, |shell, wcx| {
                        let is_mac = shell.platform == ServerPlatform::MacOs;
                        let chord = ShortcutChord::new(!is_mac, false, is_shift, is_mac, code);
                        let ok = shell.handle_shortcut(&chord);
                        if ok {
                            wcx.notify();
                        }
                        ok
                    });
                    if handled {
                        cx.notify();
                        return true;
                    }
                }
            }
        }
        let lang = self.active_lang_id();
        match key_lower.as_str() {
            "k" => match self.active_panel {
                ActiveWorkspacePanel::ContentHub(sec) => {
                    self.clear_ime_and_blur_content_hub_for_transition(false, cx);
                    let target = if sec == ContentHubSection::MyCreations {
                        ContentHubInputTarget::CreationsSearch
                    } else {
                        ContentHubInputTarget::CatalogSearch
                    };
                    self.content_hub.update(cx, |h, hcx| {
                        h.focus_input(target, hcx);
                    });
                    self.blur_composer_and_cancel_ime(cx);
                    cx.notify();
                    true
                }
                ActiveWorkspacePanel::Browser => {
                    self.ime.clear_preedit();
                    self.bot_browser.ime_preedit_input_gen = None;
                    if let Some(ref bw) = self.browser_workspace {
                        bw.update(cx, |w, wcx| {
                            w.set_active_input(
                                crate::views::browser::ActiveBrowserInput::None,
                                None,
                                wcx,
                            );
                        });
                    }
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.focus_search();
                        sb_cx.notify();
                    });
                    if self.composer.read(cx).is_compose_isolated
                        && !self.is_compose_or_creation_modal_active(cx)
                    {
                        self.exit_compose_or_modal_isolation(true, cx);
                    } else {
                        self.sync_compose_state_to_composer(true, cx);
                    }
                    cx.notify();
                    true
                }
                ActiveWorkspacePanel::Community => {
                    self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    self.community_ime_preedit_input_gen = None;
                    if let Some(ref cw) = self.community_workspace {
                        cw.update(cx, |w, wcx| {
                            w.blur_active_input(wcx);
                        });
                    }
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.focus_search();
                        sb_cx.notify();
                    });
                    if self.composer.read(cx).is_compose_isolated
                        && !self.is_compose_or_creation_modal_active(cx)
                    {
                        self.exit_compose_or_modal_isolation(true, cx);
                    } else {
                        self.sync_compose_state_to_composer(true, cx);
                    }
                    self.blur_composer_and_cancel_ime(cx);
                    cx.notify();
                    true
                }
                ActiveWorkspacePanel::Chats => {
                    self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.focus_search();
                        sb_cx.notify();
                    });
                    if self.composer.read(cx).is_compose_isolated
                        && !self.is_compose_or_creation_modal_active(cx)
                    {
                        self.exit_compose_or_modal_isolation(true, cx);
                    } else {
                        self.sync_compose_state_to_composer(true, cx);
                    }
                    self.blur_composer_and_cancel_ime(cx);
                    cx.notify();
                    true
                }
                _ => true,
            },
            "," if !self.overlays.login_modal_open => {
                self.navigate_settings_to(SettingsSectionType::Main, cx);
                true
            }
            "[" if self.active_panel == ActiveWorkspacePanel::Settings => {
                self.navigate_settings_back(cx);
                true
            }
            "i" if is_shift && self.active_panel == ActiveWorkspacePanel::Browser => {
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| w.toggle_design_mode(wcx));
                }
                true
            }
            "i" => {
                if self.active_panel == ActiveWorkspacePanel::Chats {
                    let next_open = !self.inspector.read(cx).is_open;
                    self.set_inspector_open(next_open, cx);
                }
                true
            }
            "b" if is_shift => {
                if self.active_panel == ActiveWorkspacePanel::Browser {
                    self.activate_nav_destination(NavDestination::Chats, cx);
                } else {
                    self.open_browser_workspace(cx);
                }
                true
            }
            "c" if is_shift => {
                if self.active_panel == ActiveWorkspacePanel::Community {
                    self.activate_nav_destination(NavDestination::Chats, cx);
                } else {
                    self.open_community_workspace(cx);
                }
                true
            }
            "b" | "\\" => {
                if self.active_panel == ActiveWorkspacePanel::Chats {
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.toggle_collapsed_from_user();
                        sb_cx.notify();
                    });
                } else {
                    self.apple_sidebar.update(cx, |sb, sb_cx| {
                        sb.toggle_collapsed(sb_cx);
                    });
                }
                true
            }
            "e" => {
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.toggle_account_popover(cx);
                if self.sidebar.read(cx).is_account_popover_open {
                    self.blur_composer_and_cancel_ime(cx);
                    self.blur_community_if_focused(cx);
                }
                cx.notify();
                true
            }
            "j" if is_shift => {
                self.flip_chat_terminal_session(cx);
                true
            }
            "j" => {
                self.toggle_scoped_jump_palette(cx);
                true
            }
            "n" => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可发起新对话或群聊",
                    "Sign in to start a new chat or group",
                    cx,
                ) {
                    return true;
                }
                self.cleanup_settings_panel_if_active(cx);
                self.leave_browser_panel_if_active(cx);
                self.leave_community_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.last_handled_nav_dest = Some(NavDestination::Chats);
                let nav_trigger = self.nav_rail.update(cx, |r, r_cx| {
                    r.set_active_destination(NavDestination::Chats);
                    r_cx.notify();
                    r.trigger_counter
                });
                self.last_handled_nav_trigger = nav_trigger;
                self.sync_apple_sidebar_to_active_panel(cx);
                self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                self.bot_browser.ime_preedit_input_gen = None;
                self.community_ime_preedit_input_gen = None;
                if self.theme_state.palette.is_apple_style() {
                    self.enter_compose_or_modal_isolation(cx);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        if is_shift {
                            sb.open_compose_group_mode();
                        } else if !sb.is_plus_menu_open {
                            sb.toggle_plus_menu();
                        } else if sb.compose_draft.pending_creation.is_none() {
                            sb.compose_recipient_query.clear();
                            sb.compose_draft.menu_open = true;
                            sb.compose_draft.highlighted_index = 0;
                            sb.compose_title_focused = false;
                        }
                        sb_cx.notify();
                    });
                    self.blur_composer_and_cancel_ime(cx);
                    self.sync_compose_state_to_composer(true, cx);
                } else if is_shift {
                    self.open_modal_dialog(
                        tr_str(lang, "新建群组", "New Group"),
                        ModalDialogKind::NewGroup,
                        420.0,
                        380.0,
                        cx,
                    );
                } else {
                    // Classic renders `render_plus_dropdown` in the sidebar without hiding/isolating Composer.
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.toggle_plus_menu();
                        sb_cx.notify();
                    });
                }
                cx.notify();
                true
            }
            "p" if is_shift => {
                self.trigger_cmd_k_command_palette(PaletteScope::Providers, cx);
                true
            }
            "p" => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可创建投票",
                    "Sign in to create a poll",
                    cx,
                ) {
                    return true;
                }
                let active_chat =
                    crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    );
                if !active_chat.is_some_and(|cid| {
                    self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持创建未加密投票",
                        "Unencrypted polls are disabled in E2EE chats",
                        cx,
                    )
                }) {
                    self.open_modal_dialog(
                        tr_str(lang, "创建投票", "Create Poll"),
                        ModalDialogKind::CreatePoll,
                        420.0,
                        480.0,
                        cx,
                    );
                }
                true
            }
            digit => {
                if let Some(dest) = nav_destination_for_shortcut_digit(digit) {
                    self.activate_nav_destination(dest, cx);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn try_route_interactive_pty_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlays.login_modal_open || self.overlays.is_passcode_locked {
            return false;
        }
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let is_ctrl_combo = m.control && !m.platform;
        let is_cmd_copy = m.platform && key.eq_ignore_ascii_case("c");
        let is_cmd_paste = m.platform && !m.control && !m.alt && key.eq_ignore_ascii_case("v");

        if let Some(ov) = self
            .overlays
            .computer_overlay
            .as_ref()
            .filter(|ov| ov.read(cx).is_interactive_pty_focused(cx))
            .cloned()
        {
            if is_ctrl_combo || is_cmd_copy {
                return ov.update(cx, |wb, wcx| {
                    wb.handle_terminal_key_stroke(
                        key,
                        m.shift,
                        m.control,
                        m.alt,
                        m.platform,
                        event.keystroke.key_char.as_deref(),
                        wcx,
                    )
                });
            }
            return false;
        }

        if self.active_panel == ActiveWorkspacePanel::Chats
            && self.active_focused_side_terminal_id(cx).is_some()
        {
            if is_cmd_paste {
                if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let normalized = clip.replace("\r\n", "\r").replace('\n', "\r");
                    if !normalized.is_empty() {
                        let _ = self.handle_side_terminal_text_input(&normalized, cx);
                    }
                }
                return true;
            }
            if is_ctrl_combo || is_cmd_copy {
                return self.handle_side_terminal_key_stroke(
                    key,
                    m.shift,
                    m.control,
                    m.alt,
                    m.platform,
                    event.keystroke.key_char.as_deref(),
                    cx,
                );
            }
        }
        false
    }

    /// Handles window-level key down events without swallowing printable IME character input.
    pub fn handle_window_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if !self.overlays.login_modal_open && self.overlays.is_passcode_locked {
            if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
                if self.handle_shortcut_key(key, event.keystroke.modifiers.shift, cx) {
                    cx.stop_propagation();
                }
                return;
            }
            if self.handle_non_char_key_with_alt(
                key,
                event.keystroke.modifiers.shift,
                event.keystroke.modifiers.alt,
                cx,
            ) {
                cx.stop_propagation();
            }
            return;
        }
        if self.channel_create_dialog.is_some()
            || self.global_search_modal.is_some()
            || self.command_palette.is_some()
        {
            // Self-contained modal entities own their own FocusHandle, EntityInputHandler,
            // and key-down listener; never intercept or stop propagation here so macOS/Linux
            // CJK IME receives printable keys and composition control keys unobstructed.
            return;
        }
        if self.try_route_interactive_pty_key(event, cx) {
            cx.stop_propagation();
            return;
        }

        if self.is_browser_cdp_viewport_focused(window, cx) {
            let is_plain =
                crate::views::browser::engine_surface::is_plain_printable_browser_key(
                    key,
                    event.keystroke.modifiers,
                    event.keystroke.key_char.as_deref(),
                );
            if !is_plain {
                cx.stop_propagation();
            }
            return;
        }

        // 1. Handle Cmd / Ctrl shortcuts (Theme, Language, Navigation, Modals, Search, Paste)
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            if self.handle_shortcut_key(key, event.keystroke.modifiers.shift, cx) {
                cx.stop_propagation();
            }
            return;
        }

        // 2. Handle non-character control keys (Enter, Backspace/Alt+Backspace, Tab, Escape)
        if self.handle_non_char_key_with_alt(
            key,
            event.keystroke.modifiers.shift,
            event.keystroke.modifiers.alt,
            cx,
        ) {
            cx.stop_propagation();
        }
        // 3. Printable characters are NOT stopped here so GPUI's macOS NSTextInputClient
        //    routes both English keys (`insertText:`) and Chinese Pinyin (`setMarkedText:`)
        //    through `EntityInputHandler` without duplication.
    }

    /// Dispatches a synthetic or view-local `KeyDownEvent` (used by tests and fallback key handlers).
    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.try_route_interactive_pty_key(event, cx) {
            return;
        }
        let key = event.keystroke.key.as_str();

        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            self.handle_shortcut_key(key, event.keystroke.modifiers.shift, cx);
            return;
        }

        if self.handle_non_char_key_with_alt(
            key,
            event.keystroke.modifiers.shift,
            event.keystroke.modifiers.alt,
            cx,
        ) {
            return;
        }

        if key == "space" {
            self.insert_committed_text(" ", cx);
        } else if let Some(ref ch) = event.keystroke.key_char {
            self.insert_committed_text(ch, cx);
        }
    }

    /// Resolves a desktop keystroke against `self.keymap` while honoring terminal pane scoping.
    pub fn resolve_opencode_keybind(
        &self,
        key: &str,
        shift: bool,
        ctrl: bool,
        alt: bool,
        platform: bool,
        in_terminal: bool,
    ) -> Option<KeyBind> {
        let chord = shell_key_to_opencode_chord(key, shift, ctrl, alt, platform, self.keymap.os())?;
        self.keymap
            .lookup(&chord)
            .into_iter()
            .find(|&bind| self.keymap.takes_from_pane(bind, in_terminal))
    }

    /// Opens or toggles the unified Fabushi `⌘K` / `⌘P` Command Palette (`cmd_k` / `cmd_p`).
    pub fn trigger_cmd_k_command_palette(&mut self, scope: PaletteScope, cx: &mut Context<Self>) {
        self.toggle_command_palette(scope, cx);
    }

    /// Toggles per-project `⇧⌘A` Auto-Accept routine permissions (never bypassing `required: true` or Forms).
    pub fn toggle_auto_accept_shortcut(&mut self, cx: &mut Context<Self>) -> bool {
        self.auto_accept_enabled = !self.auto_accept_enabled;
        if self.auto_accept_enabled {
            self.enqueue_localized_toast(
                "已开启自动批准 (⇧⌘A · 强制确认项与表单除外)",
                "Auto-Accept enabled (⇧⌘A · required approvals & forms excluded)",
                2000,
                cx,
            );
        } else {
            self.enqueue_localized_toast(
                "已关闭自动批准 (⇧⌘A)",
                "Auto-Accept disabled (⇧⌘A)",
                1800,
                cx,
            );
        }
        cx.notify();
        self.auto_accept_enabled
    }

    /// Cycles the primary agent mode (`Build` -> `Plan` -> `Explore`) on `Tab` / `Shift+Tab` (`backtab`).
    pub fn cycle_agent_mode_shortcut(
        &mut self,
        reverse: bool,
        cx: &mut Context<Self>,
    ) -> &'static str {
        let mode = self.composer.update(cx, |composer, ccx| {
            let next = composer.cycle_agent_mode(reverse);
            ccx.notify();
            next
        });
        self.stage.update(cx, |st, scx| {
            st.set_hud_agent_mode(mode);
            scx.notify();
        });
        let next = match mode {
            gpui_telegram_agent::opencode::AgentMode::Build => "Build",
            gpui_telegram_agent::opencode::AgentMode::Plan => "Plan",
            gpui_telegram_agent::opencode::AgentMode::Explore => "Explore",
        };
        self.active_agent_mode = next;
        cx.notify();
        next
    }

    /// Handles `Ctrl+B` background detach with a strict safe no-op guard when idle (`!can_background`).
    pub fn handle_ctrl_b_background_task(
        &mut self,
        can_background: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !can_background {
            return false;
        }
        let stage_detached = self.stage.update(cx, |st, scx| {
            let ok = st.try_background_detach();
            if ok {
                scx.notify();
            }
            ok
        });
        stage_detached || self.try_background_active_work(can_background, cx)
    }

    /// Handles `Mod`-key release (cancels the 400ms `1..=9` tab hints cleanly if released early).
    pub fn reset_mod_hold_tab_hints(&mut self, cx: &mut Context<Self>) -> bool {
        let _delay_ms = MOD_HOLD_TAB_HINT_DELAY_MS;
        self.cancel_tab_hints(cx)
    }

    /// Dispatches `KeyBind` actions resolved via `opencode_core::Keymap`.
    pub fn dispatch_opencode_keybind(
        &mut self,
        bind: KeyBind,
        can_background: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        match bind {
            KeyBind::CommandPalette => {
                self.trigger_cmd_k_command_palette(PaletteScope::All, cx);
                true
            }
            KeyBind::QuickOpen => {
                self.trigger_cmd_k_command_palette(PaletteScope::QuickOpen, cx);
                true
            }
            KeyBind::ConnectProvider => {
                self.trigger_cmd_k_command_palette(PaletteScope::Providers, cx);
                true
            }
            KeyBind::AutoAcceptToggle => {
                self.toggle_auto_accept_shortcut(cx);
                true
            }
            KeyBind::AgentCycle => {
                let _ = self.cycle_agent_mode_shortcut(false, cx);
                true
            }
            KeyBind::AgentCycleBack => {
                let _ = self.cycle_agent_mode_shortcut(true, cx);
                true
            }
            KeyBind::BackgroundTask => self.handle_ctrl_b_background_task(can_background, cx),
            KeyBind::Settings => {
                self.navigate_settings_to(SettingsSectionType::Main, cx);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod opencode_keymap_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn keymap_chords_translate_and_scope_terminal_safely() {
        let km = Keymap::for_os(HostOs::MacOs);
        let cmd_k = shell_key_to_opencode_chord("k", false, false, false, true, HostOs::MacOs)
            .expect("Cmd+K");
        assert!(km.lookup(&cmd_k).contains(&KeyBind::CommandPalette));
        assert!(km.takes_from_pane(KeyBind::CommandPalette, true));

        let shift_cmd_a = shell_key_to_opencode_chord("a", true, false, false, true, HostOs::MacOs)
            .expect("Shift+Cmd+A");
        assert!(km.lookup(&shift_cmd_a).contains(&KeyBind::AutoAcceptToggle));

        let ctrl_b = shell_key_to_opencode_chord("b", false, true, false, false, HostOs::MacOs)
            .expect("Ctrl+B");
        assert!(km.lookup(&ctrl_b).contains(&KeyBind::BackgroundTask));
        assert!(!km.takes_from_pane(KeyBind::BackgroundTask, true));
        assert!(km.takes_from_pane(KeyBind::BackgroundTask, false));
    }
}
