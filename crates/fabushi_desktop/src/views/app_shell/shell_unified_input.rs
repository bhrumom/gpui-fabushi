//! Unified text editing, cursor, selection, shortcut, and IME bridge for `AppShell`.
//!
//! All non-Composer / non-Markdown-Page / non-PTY shell text inputs share the same
//! `UnifiedTextInputRegistry` (`components/ui/unified_text_edit.rs`) so `Cmd/Ctrl+A/C/X/V/Z/Y`,
//! Shift/Alt/Cmd navigation, mouse drag / double-click / triple-click selection, partial
//! replacement, and UTF-16 CJK IME range commits behave identically across the entire desktop app.

use std::ops::Range;

use gpui::{App, ClipboardItem, Context, UTF16Selection};

use crate::components::ui::{
    ImeAnchorKey, notify_caret_activity, sanitize_paste_text, unified_input_combined_text,
    unified_input_edit, unified_input_force_reset, unified_input_marked_utf16_range,
    unified_input_utf16_selection,
};
use crate::views::app_shell::shell_bot_fusion::WorkspaceCustomTabKind;
use crate::views::app_shell::shell_input_ime::ShellInputTarget;
use crate::views::chat_sidebar::CreationInputField;
use crate::views::content_hub::ContentHubInputTarget;
use crate::views::global_tasks_workspace::StudioInputTarget;
use crate::views::shell::AppShell;

/// Resolved metadata for a shell input target managed by `UnifiedTextInputRegistry`.
#[derive(Clone, Debug)]
pub(crate) struct UnifiedShellInputMeta {
    pub anchor_key: ImeAnchorKey,
    pub text: String,
    pub masked: bool,
    pub multiline: bool,
}

impl AppShell {
    /// Returns unified input metadata for any `AppShell` text target backed by
    /// `UnifiedTextInputRegistry`. Returns `None` for targets that own a dedicated rich editor
    /// (`Composer`, Markdown `Page` editor, `OpenBotInput`, `AuthWizard`), raw PTYs, or non-text
    /// absorbers.
    pub(crate) fn active_unified_input_meta(
        &self,
        target: &ShellInputTarget,
        cx: &App,
    ) -> Option<UnifiedShellInputMeta> {
        let anchor_key = self.anchor_key_for_target(target, cx);
        match target {
            ShellInputTarget::PasscodeLock => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.overlays.passcode_unlock_input.clone(),
                masked: true,
                multiline: false,
            }),
            ShellInputTarget::ComputerTerminal(ov) => {
                let r = ov.read(cx);
                if r.is_interactive_pty_focused(cx) || !r.is_terminal_input_active() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: r.terminal_draft.clone(),
                    masked: false,
                    multiline: false,
                })
            }
            ShellInputTarget::ContentReportModal => {
                let m = self.overlays.content_report_modal.as_ref()?;
                if !m.has_focused_input() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: m.active_text_and_preedit(&self.ime).0,
                    masked: false,
                    multiline: true,
                })
            }
            ShellInputTarget::PublishReviewModal => {
                let h = self.content_hub.read(cx);
                if !h.publish_modal.has_focused_field() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: h.publish_modal.active_text_and_preedit(&self.ime).0,
                    masked: false,
                    multiline: h.publish_modal.is_active_field_multiline(),
                })
            }
            ShellInputTarget::ModalContainer => {
                let mc = self.modal_container.read(cx);
                if !mc.dialog.has_text_input() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: mc.dialog.active_field_text(),
                    masked: false,
                    multiline: false,
                })
            }
            ShellInputTarget::StudioInput => {
                let w = self.tasks_workspace.read(cx);
                if w.active_input == StudioInputTarget::None {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: w.active_input_text(),
                    masked: false,
                    multiline: w.is_active_input_multiline(),
                })
            }
            ShellInputTarget::SettingsInput => {
                let sr = self.settings_router.read(cx);
                let text = sr
                    .active_input_text_and_preedit(&self.ime, cx)
                    .map(|(t, _)| t)?;
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text,
                    masked: sr.is_active_input_masked(cx),
                    multiline: false,
                })
            }
            ShellInputTarget::CreationModal => {
                let sb = self.sidebar.read(cx);
                let text = match sb.active_creation_field {
                    CreationInputField::PrimaryName => sb.creation_primary_input.clone(),
                    CreationInputField::SecondaryHandle => sb.creation_secondary_input.clone(),
                    CreationInputField::TertiaryPromptOrPhone => {
                        sb.creation_tertiary_input.clone()
                    }
                };
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text,
                    masked: false,
                    multiline: false,
                })
            }
            ShellInputTarget::ContactsModal => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.sidebar.read(cx).contacts_search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::CreateBotBox(box_ent) => {
                let b = box_ent.read(cx);
                let masked =
                    !b.is_coding_agent_mode && !b.is_fabushi_mode && !b.is_ai_mode && b.active_field == 3;
                let multiline =
                    !b.is_coding_agent_mode && !b.is_fabushi_mode && (b.is_ai_mode || b.active_field == 0);
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: b.active_field_text().to_string(),
                    masked,
                    multiline,
                })
            }
            ShellInputTarget::MiniAppInput(ov) => {
                let w = ov.read(cx);
                if !w.has_focused_text_input() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: w.active_input_text(),
                    masked: false,
                    multiline: false,
                })
            }
            ShellInputTarget::AppleCompose => {
                let sb = self.sidebar.read(cx);
                let text = if sb.compose_title_focused {
                    sb.compose_draft.custom_group_title.clone()
                } else {
                    sb.compose_recipient_query.clone()
                };
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text,
                    masked: false,
                    multiline: false,
                })
            }
            ShellInputTarget::InspectorBot => {
                let ins = self.inspector.read(cx);
                if !ins.is_bot_input_active() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: ins.active_bot_input_text_and_preedit(cx).0,
                    masked: false,
                    multiline: ins.is_active_bot_input_multiline(),
                })
            }
            ShellInputTarget::BotAssistCard => {
                let st = self.stage.read(cx);
                st.active_bot_card_field.as_ref()?;
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: st.active_bot_card_text().to_string(),
                    masked: st.is_active_bot_card_field_masked(),
                    multiline: false,
                })
            }
            ShellInputTarget::ContentHubInput => {
                let h = self.content_hub.read(cx);
                let multiline = matches!(
                    h.active_input,
                    ContentHubInputTarget::ReviewBody
                        | ContentHubInputTarget::MiniAppAdminNotes
                );
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: h.active_input_text_and_preedit(&self.ime).0,
                    masked: false,
                    multiline,
                })
            }
            ShellInputTarget::BrowserInput => {
                let bw = self.browser_workspace.as_ref()?;
                let r = bw.read(cx);
                if !r.has_focused_text_input() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: r.active_input_text(),
                    masked: r.is_active_input_masked(),
                    multiline: r.is_active_input_multiline(),
                })
            }
            ShellInputTarget::CommunityInput => {
                let cw = self.community_workspace.as_ref()?;
                let r = cw.read(cx);
                if !r.has_focused_text_input() {
                    return None;
                }
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text: r.active_input_text(),
                    masked: false,
                    multiline: r.is_active_input_multiline(),
                })
            }
            ShellInputTarget::SidebarSearch => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.sidebar.read(cx).search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::StageSearch => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.stage.read(cx).search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::StageModelPickerSearch => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.stage.read(cx).model_picker.search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::StageSideChatsSearch => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.stage.read(cx).side_chats_search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::SidePanelBrowserAddress => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.bot_fusion.side_panel.browser_url_draft.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::SidePanelNewTabSearch => Some(UnifiedShellInputMeta {
                anchor_key,
                text: self.bot_fusion.side_panel.new_tab_search_query.clone(),
                masked: false,
                multiline: false,
            }),
            ShellInputTarget::SidePanelCustomTabEditor => {
                let tab = self.active_editable_custom_tab()?;
                if tab.kind != WorkspaceCustomTabKind::Presentation {
                    return None;
                }
                let text = tab
                    .slides
                    .get(tab.active_slide_idx)
                    .map(|(_, body)| body.clone())
                    .unwrap_or_default();
                Some(UnifiedShellInputMeta {
                    anchor_key,
                    text,
                    masked: false,
                    multiline: true,
                })
            }
            _ => None,
        }
    }

    /// Writes `next_text` back to `target` preserving each target's exact post-edit side effects.
    pub(crate) fn write_active_unified_input_text(
        &mut self,
        target: &ShellInputTarget,
        next_text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        match target {
            ShellInputTarget::PasscodeLock => {
                self.overlays.passcode_unlock_input = next_text;
                self.overlays.passcode_unlock_error = None;
                cx.notify();
                true
            }
            ShellInputTarget::ComputerTerminal(ov) => {
                ov.update(cx, |w, wcx| {
                    if let Some(ctrl) = w.terminal_input.as_ref() {
                        ctrl.update(wcx, |c, _| c.clear_preedit());
                    }
                    w.terminal_draft = next_text;
                    wcx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::ContentReportModal => {
                if let Some(m) = self.overlays.content_report_modal.as_mut() {
                    let _ = m.clear_active_field();
                    if !next_text.is_empty() {
                        let _ = m.insert_text(&next_text);
                    }
                    cx.notify();
                    return true;
                }
                false
            }
            ShellInputTarget::PublishReviewModal => {
                let ok = self.content_hub.update(cx, |h, hcx| {
                    let cleared = h.publish_modal.clear_active_field();
                    if cleared && !next_text.is_empty() {
                        let _ = h.publish_modal.insert_text(&next_text);
                    }
                    hcx.notify();
                    cleared
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::ModalContainer => {
                let ok = self.modal_container.update(cx, |mc, mcx| {
                    let set = mc.dialog.set_active_field_text(next_text);
                    if set {
                        mcx.notify();
                    }
                    set
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::StudioInput => {
                let ok = self.tasks_workspace.update(cx, |w, wcx| {
                    let set = w.set_active_input_text(next_text);
                    if set {
                        wcx.notify();
                    }
                    set
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::SettingsInput => {
                let ok = self
                    .settings_router
                    .update(cx, |sr, scx| sr.set_active_input_text(&next_text, scx));
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::CreationModal => {
                self.sidebar.update(cx, |sb, scx| {
                    match sb.active_creation_field {
                        CreationInputField::PrimaryName => sb.creation_primary_input = next_text,
                        CreationInputField::SecondaryHandle => {
                            sb.creation_secondary_input = next_text
                        }
                        CreationInputField::TertiaryPromptOrPhone => {
                            sb.creation_tertiary_input = next_text
                        }
                    }
                    scx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::ContactsModal => {
                self.sidebar.update(cx, |sb, scx| {
                    sb.contacts_search_query = next_text;
                    scx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::CreateBotBox(box_ent) => {
                box_ent.update(cx, |b, bcx| {
                    b.clear_active_field();
                    if !next_text.is_empty() {
                        b.push_text(&next_text);
                    }
                    bcx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::MiniAppInput(ov) => {
                let ok = ov.update(cx, |w, wcx| {
                    let set = w.set_focused_input_text(next_text);
                    if set {
                        wcx.notify();
                    }
                    set
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::AppleCompose => {
                self.sidebar.update(cx, |sb, scx| {
                    if sb.compose_title_focused {
                        sb.compose_draft.custom_group_title = next_text.chars().take(72).collect();
                    } else {
                        sb.compose_recipient_query = next_text;
                        sb.compose_draft.highlighted_index = 0;
                        sb.compose_draft.menu_open = true;
                    }
                    scx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::InspectorBot => {
                let ok = self
                    .inspector
                    .update(cx, |ins, icx| ins.set_active_bot_input_text(next_text, icx));
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::BotAssistCard => {
                let ok = self.stage.update(cx, |st, stcx| {
                    st.bot_assist_ime_preedit = None;
                    let cleared = st.clear_active_bot_card_field();
                    if cleared && !next_text.is_empty() {
                        let _ = st.insert_bot_card_text(&next_text);
                    }
                    stcx.notify();
                    cleared
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::ContentHubInput => {
                let ok = self.content_hub.update(cx, |h, hcx| {
                    let cleared = h.clear_active_input();
                    if cleared && !next_text.is_empty() {
                        let _ = h.insert_text_to_active_input(&next_text);
                    }
                    hcx.notify();
                    cleared
                });
                if ok {
                    cx.notify();
                }
                ok
            }
            ShellInputTarget::BrowserInput => {
                if let Some(bw) = self.browser_workspace.clone() {
                    let ok = bw.update(cx, |w, wcx| w.set_active_input_text(next_text, wcx));
                    if ok {
                        cx.notify();
                    }
                    return ok;
                }
                false
            }
            ShellInputTarget::CommunityInput => {
                if let Some(cw) = self.community_workspace.clone() {
                    let ok = cw.update(cx, |w, wcx| w.set_active_input_text(next_text, wcx));
                    if ok {
                        cx.notify();
                    }
                    return ok;
                }
                false
            }
            ShellInputTarget::SidebarSearch => {
                self.sidebar.update(cx, |sb, scx| {
                    sb.set_search_query(next_text);
                    scx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::StageSearch => {
                self.stage.update(cx, |st, stcx| {
                    st.search_query = next_text;
                    st.recompute_search_matches();
                    stcx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::StageModelPickerSearch => {
                self.stage.update(cx, |st, stcx| {
                    st.model_picker.search_query = next_text;
                    stcx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::StageSideChatsSearch => {
                self.stage.update(cx, |st, stcx| {
                    st.side_chats_search_query = next_text;
                    stcx.notify();
                });
                cx.notify();
                true
            }
            ShellInputTarget::SidePanelBrowserAddress => {
                self.bot_fusion.side_panel.browser_url_draft = next_text;
                cx.notify();
                true
            }
            ShellInputTarget::SidePanelNewTabSearch => {
                self.bot_fusion.side_panel.new_tab_search_query = next_text;
                self.bot_fusion.side_panel.new_tab_selected_suggestion_idx = 0;
                cx.notify();
                true
            }
            ShellInputTarget::SidePanelCustomTabEditor => {
                let mut mutated = false;
                if let Some(tab) = self.active_editable_custom_tab_mut() {
                    if tab.kind == WorkspaceCustomTabKind::Presentation {
                        let idx = tab.active_slide_idx;
                        if let Some((_, body)) = tab.slides.get_mut(idx) {
                            *body = next_text;
                            mutated = true;
                        }
                    }
                }
                if mutated {
                    self.schedule_workspace_tab_session_save(cx);
                    cx.notify();
                }
                mutated
            }
            _ => false,
        }
    }

    /// Mirrors legacy `select_all` boolean flags on ContentHub / Report / Publish modals when
    /// `Cmd/Ctrl+A` selects all text via `UnifiedTextInputRegistry`.
    fn sync_legacy_select_all_flag(&mut self, target: &ShellInputTarget, cx: &mut Context<Self>) {
        match target {
            ShellInputTarget::PublishReviewModal => {
                self.content_hub.update(cx, |h, hcx| {
                    let _ = h.publish_modal.select_all_active_field();
                    hcx.notify();
                });
            }
            ShellInputTarget::ContentHubInput => {
                self.content_hub.update(cx, |h, hcx| {
                    let _ = h.select_all_active_input();
                    hcx.notify();
                });
            }
            ShellInputTarget::ContentReportModal => {
                if let Some(m) = self.overlays.content_report_modal.as_mut() {
                    let _ = m.select_all();
                }
            }
            _ => {}
        }
    }

    /// Handles unified Cmd/Ctrl editing shortcuts (`A`, `C`, `X`, `V`, `Z`, `Y`, `Left`, `Right`,
    /// `Up`, `Down`, `Backspace`, `Delete`) for any target managed by `UnifiedTextInputRegistry`.
    pub(crate) fn try_handle_unified_shortcut_key(
        &mut self,
        target: &ShellInputTarget,
        key: &str,
        is_shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let key_lower = key.to_ascii_lowercase();
        // Preserve Cmd+Shift+A (Auto-Accept shortcut) unless inside ContentHub/PublishReviewModal.
        if key_lower == "a" && is_shift {
            return false;
        }
        // Preserve BrowserWorkspace's native shortcut bridge so side effects stay centralized.
        if *target == ShellInputTarget::BrowserInput {
            if let Some(bw) = self.browser_workspace.clone() {
                if matches!(
                    key_lower.as_str(),
                    "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
                ) {
                    let handled = bw.update(cx, |w, wcx| {
                        w.handle_active_input_shortcut(&key_lower, is_shift, wcx)
                    });
                    if handled {
                        self.clear_all_ime_preedits(cx);
                        cx.notify();
                        return true;
                    }
                }
            }
            return false;
        }
        let Some(meta) = self.active_unified_input_meta(target, cx) else {
            return false;
        };
        if !matches!(
            key_lower.as_str(),
            "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
        ) {
            return false;
        }
        // Preserve AppleCompose clipboard image paste behavior.
        if key_lower == "v" && *target == ShellInputTarget::AppleCompose {
            let pasted_images =
                crate::views::composer::clipboard_image::read_clipboard_image_paths(cx);
            if !pasted_images.is_empty() {
                return false;
            }
        }
        let clip_text = if key_lower == "v" {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            None
        };
        let mut buf = meta.text;
        let outcome = unified_input_edit(cx, meta.anchor_key, &mut buf, |st, text| {
            st.apply_shortcut(
                text,
                &key_lower,
                is_shift,
                meta.masked,
                meta.multiline,
                clip_text.as_deref(),
            )
        });
        if !outcome.handled {
            return false;
        }
        if key_lower == "a" || outcome.mutated {
            self.clear_all_ime_preedits(cx);
        }
        if key_lower == "a" {
            self.sync_legacy_select_all_flag(target, cx);
        }
        if let Some(clip) = outcome.write_clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(clip));
        }
        if outcome.mutated {
            let _ = self.write_active_unified_input_text(target, buf, cx);
        } else {
            cx.notify();
        }
        notify_caret_activity();
        true
    }

    /// Handles unified non-character editing & navigation keys (`Backspace`, `Delete`, `Left`,
    /// `Right`, `Home`, `End`, `Space`, plus `Up`/`Down` on multiline fields).
    /// Returns `Some(true)` if handled, or `None` to fall through to target-specific logic
    /// (such as `Enter`, `Tab`, `Up`/`Down` suggestion lists, or chip-popping backspace).
    pub(crate) fn try_handle_unified_non_char_key(
        &mut self,
        target: &ShellInputTarget,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if *target == ShellInputTarget::BrowserInput {
            return None;
        }
        if !matches!(
            key,
            "backspace" | "delete" | "left" | "right" | "home" | "end" | "up" | "down" | "space"
        ) {
            return None;
        }
        let meta = self.active_unified_input_meta(target, cx)?;
        // Respect active IME preedit cancellation on backspace.
        if key == "backspace" && (self.ime.has_preedit() || self.has_active_ime_preedit(cx)) {
            return None;
        }
        // Preserve AppleCompose recipient-chip pop when query is empty.
        if *target == ShellInputTarget::AppleCompose && key == "backspace" {
            let sb = self.sidebar.read(cx);
            if !sb.compose_title_focused && sb.compose_recipient_query.is_empty() {
                return None;
            }
        }
        // Preserve Up/Down list navigation on non-multiline search/dropdown inputs.
        if matches!(key, "up" | "down") && !meta.multiline {
            return None;
        }
        let mut buf = meta.text;
        let out = unified_input_edit(cx, meta.anchor_key, &mut buf, |st, text| {
            st.apply_non_char_key(text, key, is_shift, is_alt, meta.multiline)
        });
        if !out.handled {
            return None;
        }
        if out.mutated {
            let _ = self.write_active_unified_input_text(target, buf, cx);
        } else {
            cx.notify();
        }
        notify_caret_activity();
        Some(true)
    }

    /// Inserts committed/pasted text at the unified cursor (replacing any active selection).
    /// Returns `true` if handled via `UnifiedTextInputRegistry`.
    pub(crate) fn try_insert_unified_committed_text(
        &mut self,
        target: &ShellInputTarget,
        raw_text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if *target == ShellInputTarget::BrowserInput {
            return false;
        }
        let Some(meta) = self.active_unified_input_meta(target, cx) else {
            return false;
        };
        let clean = if meta.multiline {
            sanitize_paste_text(raw_text, true)
        } else {
            sanitize_paste_text(raw_text, false)
        };
        if clean.is_empty() {
            return false;
        }
        // Preserve AppleCompose comma recipient chip selection.
        if *target == ShellInputTarget::AppleCompose
            && !self.sidebar.read(cx).compose_title_focused
            && (clean == "," || clean == "，")
        {
            return false;
        }
        let mut buf = meta.text;
        let mutated = unified_input_edit(cx, meta.anchor_key, &mut buf, |st, text| {
            st.insert_text(text, &clean)
        });
        if mutated {
            let _ = self.write_active_unified_input_text(target, buf, cx);
        }
        true
    }

    /// Commits a UTF-16 range replacement (including empty-string deletion of a selected range)
    /// for any target managed by `UnifiedTextInputRegistry`.
    pub(crate) fn try_commit_unified_ime_replace(
        &mut self,
        target: &ShellInputTarget,
        range_utf16: Option<Range<usize>>,
        text: &str,
        was_composing: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(meta) = self.active_unified_input_meta(target, cx) else {
            return false;
        };
        let clean = if meta.multiline {
            sanitize_paste_text(text, true)
        } else {
            sanitize_paste_text(text, false)
        };
        if range_utf16.is_none() && !clean.is_empty() {
            // Let standard `insert_committed_text` handle plain commits (preserving AppleCompose comma, etc.).
            return false;
        }
        let pre_before = self.active_text_and_preedit(cx).1;
        notify_caret_activity();
        self.clear_all_ime_preedits(cx);
        let mut buf = meta.text;
        let mutated = unified_input_edit(cx, meta.anchor_key, &mut buf, |st, dst| {
            st.apply_ime_replace(
                dst,
                range_utf16,
                &clean,
                pre_before.as_deref(),
                meta.multiline,
            )
        });
        if mutated {
            let _ = self.write_active_unified_input_text(target, buf, cx);
            if !matches!(
                target,
                ShellInputTarget::AuthWizard | ShellInputTarget::PasscodeLock
            ) {
                self.record_user_activity();
            }
            if was_composing && !clean.is_empty() && !self.overlays.login_modal_open {
                self.ime.mark_ime_committed();
            }
            cx.notify();
        }
        true
    }

    /// Returns combined text with mid-text IME preedit spliced at the unified cursor position.
    pub(crate) fn try_unified_combined_active_text(
        &self,
        target: &ShellInputTarget,
        cx: &App,
    ) -> Option<String> {
        let meta = self.active_unified_input_meta(target, cx)?;
        let (_, preedit) = self.active_text_and_preedit(cx);
        Some(unified_input_combined_text(
            cx,
            meta.anchor_key,
            &meta.text,
            preedit.as_deref(),
        ))
    }

    /// Returns the exact UTF-16 selection range for OS IMEs on any unified target.
    pub(crate) fn try_unified_selected_text_range(
        &self,
        target: &ShellInputTarget,
        cx: &App,
    ) -> Option<UTF16Selection> {
        let meta = self.active_unified_input_meta(target, cx)?;
        let (_, preedit) = self.active_text_and_preedit(cx);
        Some(unified_input_utf16_selection(
            cx,
            meta.anchor_key,
            &meta.text,
            preedit.as_deref(),
        ))
    }

    /// Returns the exact UTF-16 marked IME range (at the unified cursor position) for OS IMEs.
    pub(crate) fn try_unified_marked_text_range(
        &self,
        target: &ShellInputTarget,
        cx: &App,
    ) -> Option<Option<Range<usize>>> {
        let meta = self.active_unified_input_meta(target, cx)?;
        let (_, preedit) = self.active_text_and_preedit(cx);
        Some(unified_input_marked_utf16_range(
            cx,
            meta.anchor_key,
            &meta.text,
            preedit.as_deref(),
        ))
    }

    /// Resets unified edit state for `target` when its field is programmatically cleared.
    pub(crate) fn reset_unified_input_for_target(
        &self,
        target: &ShellInputTarget,
        cx: &mut Context<Self>,
    ) {
        let anchor = self.anchor_key_for_target(target, cx);
        unified_input_force_reset(cx, anchor);
    }
}
