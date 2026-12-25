//! Theme, jump/search navigation, keyboard, top-bar, bubble, rich-text, context-menu, and overlay handlers for `ConversationStage`.

use std::time::{Duration, Instant};

use gpui::*;

use crate::i18n::tr_key_or;
use crate::theme::TdesktopThemePalette;
use crate::views::conversation_stage::{stage_now_ms, ConversationStage, MessageContextMenuState};
use crate::views::stage::cards::*;
use crate::views::stage::cards_interactive::InteractiveCardAction;
use crate::views::stage::cards_media::MediaCardAction;
use crate::views::stage::entities_render::RichTextAction;
use crate::views::stage::history_drag_area::DragTargetZone;
use crate::views::stage::history_view_highlight_manager::SelectedQuote;
use crate::views::stage::stage_bars::TopBarUiAction;
use crate::views::stage::stage_bubble::BubbleUiAction;
use crate::views::stage::stage_context_menu::{
    render_message_context_menu_with_link, ContextMenuAction, ReactionOverlayMode,
};

pub const K_REACTION_HOVER_GRACE_MS: u64 = 180;
pub const K_SIDE_CHATS_HOVER_GRACE_MS: u64 = 240;

impl ConversationStage {
    pub fn apply_theme(&mut self, palette: TdesktopThemePalette, lang_id: impl Into<String>) {
        if self.palette.font_size_px != palette.font_size_px
            || self.palette.ui_scale_pct != palette.ui_scale_pct
            || self.palette.bubble_radius_px != palette.bubble_radius_px
        {
            self.row_height_cache.mark_dirty();
        }
        self.blur_wallpaper = palette.blur_wallpaper;
        self.palette = palette;
        self.lang_id = lang_id.into();
    }

    pub fn jump_to_message(&mut self, msg_id: u64) {
        if let Some(idx) = self.messages.iter().position(|m| m.id == msg_id) {
            if self.row_height_cache.is_dirty() || self.row_height_cache.len() != self.messages.len() {
                self.row_height_cache.rebuild_prefix_sums(&self.messages);
            }
            let y_top = self.row_height_cache.row_top_offset(idx);
            self.scroll_handle.set_offset(point(px(0.0), px(-y_top)));
            self.is_anchored_to_bottom = false;
            let quote = SelectedQuote {
                message_id: msg_id,
                text_range: None,
                todo_list_id: None,
                poll_option: None,
                rich_page: None,
            };
            if self.palette.is_apple_style() {
                self.highlight_manager.highlight_openbot(quote, stage_now_ms());
            } else {
                self.highlight_manager.highlight(quote, stage_now_ms());
            }
        }
    }

    pub fn recompute_search_matches(&mut self) {
        let q = self.search_query.trim().to_lowercase();
        self.search_match_ids.clear();
        self.search_match_cursor = 0;
        if q.is_empty() {
            return;
        }
        for msg in self.messages.iter().rev() {
            let hay = match &msg.content {
                MessageContent::Text { text, .. } => text.clone(),
                MessageContent::Media { caption, .. }
                | MessageContent::Album { caption, .. }
                | MessageContent::Animation { caption, .. } => {
                    caption.clone().unwrap_or_default()
                }
                MessageContent::Document { file_name, caption, .. } => {
                    format!("{} {}", file_name, caption.as_deref().unwrap_or(""))
                }
                MessageContent::Audio { title, performer, caption, .. } => {
                    format!(
                        "{} {} {}",
                        title.as_deref().unwrap_or(""),
                        performer.as_deref().unwrap_or(""),
                        caption.as_deref().unwrap_or("")
                    )
                }
                MessageContent::Contact { first_name, last_name, phone_number, .. } => {
                    format!("{} {} {}", first_name, last_name.as_deref().unwrap_or(""), phone_number)
                }
                MessageContent::Poll { question, .. } => question.clone(),
                MessageContent::Location { title, address, .. }
                | MessageContent::Venue { title, address, .. } => format!("{} {}", title, address),
                MessageContent::WebPage { title, description, url, .. } => {
                    format!("{} {} {}", title.as_deref().unwrap_or(""), description.as_deref().unwrap_or(""), url)
                }
                MessageContent::Todo(todo) => {
                    let items_txt: String = todo.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(" ");
                    format!("{} {}", todo.title, items_txt)
                }
                MessageContent::HtmlWidget { title, html, .. } => {
                    format!("{} {}", title.as_deref().unwrap_or(""), html)
                }
                MessageContent::LocalBotAssistCard(_) => "[安全存储卡片]".to_string(),
                MessageContent::AgentPlanCard(plan) => {
                    let steps_txt = plan
                        .steps
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{} {}", plan.title.as_deref().unwrap_or(""), steps_txt)
                }
                MessageContent::ContextCompactionMarker(marker) => {
                    marker.summary_text(self.lang_id.starts_with("zh"))
                }
                _ => msg.sender_name.clone(),
            };
            if hay.to_lowercase().contains(&q) || msg.sender_name.to_lowercase().contains(&q) {
                self.search_match_ids.push(msg.id);
            }
        }
        if let Some(&first_id) = self.search_match_ids.first() {
            self.jump_to_message(first_id);
        }
        self.enqueue_remote_in_chat_search();
    }

    pub fn enqueue_remote_in_chat_search(&mut self) {
        let Some(cid) = self.active_chat_id else {
            return;
        };
        let q = self.search_query.trim().to_string();
        let has_filter = self.search_filter_sender_id.is_some()
            || self.search_filter_date_preset
                != crate::views::conversation_stage::InChatDateFilter::Any
            || self.search_filter_media_type.is_some();
        if q.is_empty() && !has_filter {
            self.pending_in_chat_search = None;
            self.search_remote_hits.clear();
            return;
        }
        self.search_remote_seq = self.search_remote_seq.wrapping_add(1).max(1);
        let now_ms = stage_now_ms() as i64;
        self.pending_in_chat_search = Some(crate::views::conversation_stage::InChatSearchRequest {
            seq: self.search_remote_seq,
            chat_id: cid,
            query: q,
            sender_id: self.search_filter_sender_id,
            from_date: self.search_filter_date_preset.from_timestamp_ms(now_ms),
            to_date: None,
            media_type: self.search_filter_media_type.clone(),
        });
    }

    pub fn step_search_match(&mut self, delta: i32) {
        let len = self.search_match_ids.len();
        if len > 0 {
            if delta < 0 {
                self.search_match_cursor = if self.search_match_cursor == 0 {
                    len - 1
                } else {
                    self.search_match_cursor - 1
                };
            } else {
                self.search_match_cursor = (self.search_match_cursor + 1) % len;
            }
            if let Some(&id) = self.search_match_ids.get(self.search_match_cursor) {
                self.jump_to_message(id);
            }
        }
    }

    pub fn focus_search(&mut self) {
        self.search_open = true;
        self.search_focus_seq = self.search_focus_seq.wrapping_add(1);
    }

    pub(crate) fn handle_stage_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        if self.active_trace_modal.is_some() {
            if (ks.modifiers.platform || ks.modifiers.control)
                && ks.key.eq_ignore_ascii_case("f")
            {
                self.trace_modal_search_focused = true;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ks.key == "escape" {
                if self.trace_modal_search_focused {
                    if let Some(ref mut trace) = self.active_trace_modal {
                        if !trace.search_query.is_empty() {
                            trace.search_query.clear();
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                }
                self.close_turn_trace_modal();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.trace_modal_search_focused {
                if ks.key == "backspace" {
                    if let Some(ref mut trace) = self.active_trace_modal {
                        trace.search_query.pop();
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if !ks.modifiers.platform
                    && !ks.modifiers.control
                    && !ks.modifiers.alt
                {
                    if let Some(ch) = ks.key_char.as_deref() {
                        if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                            if let Some(ref mut trace) = self.active_trace_modal {
                                trace.search_query.push_str(ch);
                            }
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                }
            } else if ks.key == "space" {
                self.handle_trace_modal_action(
                    crate::views::openbot::steps_and_trace::TraceModalAction::TogglePlay,
                    cx,
                );
                cx.stop_propagation();
                return;
            }
        }
        if (ks.modifiers.platform || ks.modifiers.control)
            && !ks.modifiers.shift
            && ks.key.eq_ignore_ascii_case("c")
            && self.copy_selected_message_text_to_clipboard(cx)
        {
            cx.stop_propagation();
            return;
        }
        if ks.modifiers.platform && ks.key == "f" && self.active_chat_id.is_some() {
            self.focus_search();
            cx.notify();
            return;
        }
        if ks.key == "escape" {
            let mut handled = true;
            if self.active_context_menu.is_some() {
                self.active_context_menu = None;
                self.context_menu_reactions_expanded = false;
            } else if self.reaction_picker_msg_id.is_some() {
                self.reaction_picker_msg_id = None;
                self.hover_grace = None;
                self.hover_grace_generation = self.hover_grace_generation.wrapping_add(1);
            } else if self.thread_tab_menu_id.is_some() {
                self.thread_tab_menu_id = None;
            } else if self.side_chats_popover_open {
                self.dismiss_side_chats_popover();
            } else if self.pinned_popover_open {
                self.pinned_popover_open = false;
            } else if self.model_picker_open {
                self.model_picker_open = false;
            } else if self.context_popover_open {
                self.context_popover_open = false;
            } else if self.more_menu_open {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
            } else if self.search_open {
                self.search_open = false;
                self.search_query.clear();
                self.search_match_ids.clear();
            } else if self.clear_text_selection() {
                // Cleared active partial message text selection.
            } else if self.select_mode_active || !self.selected_message_ids.is_empty() {
                self.select_mode_active = false;
                self.selected_message_ids.clear();
            } else {
                handled = false;
            }
            if handled {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.search_open {
            if ks.key == "enter" {
                let delta = if ks.modifiers.shift { -1 } else { 1 };
                self.handle_topbar_action(TopBarUiAction::SearchStep(delta), cx);
            } else if ks.key == "backspace" {
                self.search_query.pop();
                self.recompute_search_matches();
                cx.notify();
            } else if !ks.modifiers.platform && !ks.modifiers.control {
                if let Some(ref ch) = ks.key_char {
                    self.search_query.push_str(ch);
                    self.recompute_search_matches();
                    cx.notify();
                } else if ks.key.len() == 1 {
                    self.search_query.push_str(&ks.key);
                    self.recompute_search_matches();
                    cx.notify();
                }
            }
        }
    }

    pub fn apply_topbar_action(&mut self, action: TopBarUiAction) {
        match action {
            TopBarUiAction::ToggleInspector => self.toggle_inspector(),
            TopBarUiAction::ToggleBotCompanion => {
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::ToggleBotCompanion);
            }
            TopBarUiAction::ToggleSearch => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.search_open = !self.search_open;
                if self.search_open {
                    self.search_focus_seq = self.search_focus_seq.wrapping_add(1);
                } else {
                    self.search_query.clear();
                    self.search_match_ids.clear();
                }
            }
            TopBarUiAction::FocusSearch => self.focus_search(),
            TopBarUiAction::SearchStep(delta) => self.step_search_match(delta),
            TopBarUiAction::SearchClear => {
                self.search_open = false;
                self.search_query.clear();
                self.search_match_ids.clear();
                self.search_match_cursor = 0;
                self.search_filter_sender_id = None;
                self.search_filter_date_preset =
                    crate::views::conversation_stage::InChatDateFilter::Any;
                self.search_filter_media_type = None;
                self.pending_in_chat_search = None;
                self.search_remote_hits.clear();
            }
            TopBarUiAction::SearchCycleSender => {
                if self.search_sender_candidates.is_empty() {
                    self.search_filter_sender_id = None;
                } else {
                    let next = match self.search_filter_sender_id {
                        None => self.search_sender_candidates.first().map(|(id, _)| *id),
                        Some(cur) => {
                            let pos = self
                                .search_sender_candidates
                                .iter()
                                .position(|(id, _)| *id == cur);
                            pos.and_then(|i| self.search_sender_candidates.get(i + 1).map(|(id, _)| *id))
                        }
                    };
                    self.search_filter_sender_id = next;
                }
                self.recompute_search_matches();
            }
            TopBarUiAction::SearchCycleDate => {
                self.search_filter_date_preset = self.search_filter_date_preset.next();
                self.recompute_search_matches();
            }
            TopBarUiAction::SearchCycleMediaType => {
                const TYPES: &[&str] = &["photo", "video", "document", "voice", "audio", "web_page"];
                self.search_filter_media_type = match self.search_filter_media_type.as_deref() {
                    None => Some(TYPES[0].to_string()),
                    Some(cur) => TYPES
                        .iter()
                        .position(|&t| t == cur)
                        .and_then(|idx| TYPES.get(idx + 1).map(|s| s.to_string())),
                };
                self.recompute_search_matches();
            }
            TopBarUiAction::SearchClearFilters => {
                self.search_filter_sender_id = None;
                self.search_filter_date_preset =
                    crate::views::conversation_stage::InChatDateFilter::Any;
                self.search_filter_media_type = None;
                self.recompute_search_matches();
            }
            TopBarUiAction::StartCall { video } => {
                if video {
                    self.pending_video_call = true;
                } else {
                    self.pending_call_request = true;
                }
            }
            TopBarUiAction::ToggleTopMoreMenu => {
                self.context_popover_open = false;
                self.more_menu_open = !self.more_menu_open;
                if !self.more_menu_open {
                    self.ttl_submenu_open = false;
                }
            }
            TopBarUiAction::DismissTopMoreMenu => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
            }
            TopBarUiAction::ToggleTtlSubmenu => {
                self.ttl_submenu_open = !self.ttl_submenu_open;
            }
            TopBarUiAction::SetMessageTtl(secs) => {
                self.message_ttl_seconds = secs;
                self.ttl_submenu_open = false;
                self.more_menu_open = false;
                self.pending_set_ttl_seconds = Some(secs);
            }
            TopBarUiAction::ViewProfile => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.is_inspector_open = true;
                if let Some(cid) = self.active_chat_id {
                    self.pending_open_profile_peer_id = Some(cid);
                }
            }
            TopBarUiAction::ChangeWallpaper => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.pending_change_wallpaper = true;
            }
            TopBarUiAction::TogglePinChat => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.is_pinned_chat = !self.is_pinned_chat;
                self.pending_toggle_pin_chat = true;
            }
            TopBarUiAction::ToggleBlockPeer => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                if !self.is_group_chat && !self.is_saved_messages {
                    self.pending_toggle_block_peer = true;
                }
            }
            TopBarUiAction::DeleteOrLeaveChat => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.pending_delete_or_leave_chat = true;
            }
            TopBarUiAction::JumpPinned => {
                self.sync_pinned_tracker();
                if let Some(target_id) = self.pinned_tracker.next_pinned_id().or_else(|| self.pinned_tracker.current_msg_id()) {
                    if let Some((snippet, _, _, _, _)) = self.pinned_banner_info() {
                        self.pinned_message = Some(snippet.clone());
                        if let Some(cid) = self.active_chat_id {
                            self.chat_pinned_messages.insert(cid, Some(snippet));
                        }
                    }
                    self.jump_to_message(target_id as u64);
                } else if let Some(last_pin) = self.messages.iter().rev().find(|m| m.is_pinned) {
                    self.jump_to_message(last_pin.id);
                }
            }
            TopBarUiAction::UnpinCurrent => {
                let target_id = self
                    .pinned_tracker
                    .current_msg_id()
                    .map(|id| id as u64)
                    .or_else(|| self.messages.iter().rev().find(|m| m.is_pinned).map(|m| m.id));
                if let Some(id) = target_id {
                    self.toggle_pin_message(id);
                    self.sync_pinned_tracker();
                    self.pending_pin_toggle = Some((id, false));
                } else {
                    self.pinned_message = None;
                }
            }
            TopBarUiAction::EnterSelectMode => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.select_mode_active = true;
                self.clear_text_selection();
            }
            TopBarUiAction::ClearSelection => {
                self.select_mode_active = false;
                self.selected_message_ids.clear();
            }
            TopBarUiAction::ForwardSelected => {
                if !self.no_forwards {
                    let remote_ids: Vec<u64> = self
                        .selected_message_ids
                        .iter()
                        .copied()
                        .filter(|id| {
                            !self
                                .messages
                                .iter()
                                .find(|m| m.id == *id)
                                .is_some_and(MessageItemModel::is_local_only)
                        })
                        .collect();
                    if !remote_ids.is_empty() {
                        self.pending_forward_message_ids = Some(remote_ids);
                    }
                }
                self.selected_message_ids.clear();
                self.select_mode_active = false;
            }
            TopBarUiAction::CopySelected => {
                self.selected_message_ids.clear();
                self.select_mode_active = false;
            }
            TopBarUiAction::DeleteSelected => {
                if !self.selected_message_ids.is_empty() {
                    let ids = self.selected_message_ids.clone();
                    let remote_ids: Vec<u64> = ids
                        .iter()
                        .copied()
                        .filter(|id| {
                            !self
                                .messages
                                .iter()
                                .find(|m| m.id == *id)
                                .is_some_and(MessageItemModel::is_local_only)
                        })
                        .collect();
                    self.delete_messages_by_ids(&ids);
                    self.sync_pinned_tracker();
                    if !remote_ids.is_empty() {
                        self.pending_delete_message_ids = Some(remote_ids);
                    }
                }
                self.select_mode_active = false;
            }
            TopBarUiAction::ScrollToBottom => {
                self.scroll_to_bottom();
                self.unread_incoming_count = 0;
                self.unread_anchor_msg_id = None;
            }
            TopBarUiAction::ClearHistory => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.pending_clear_history = true;
            }
            TopBarUiAction::ExportChat => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.pending_export_chat = true;
            }
            TopBarUiAction::ToggleMuteChat => {
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.is_muted_chat = !self.is_muted_chat;
                self.pending_toggle_mute = true;
            }
            TopBarUiAction::OpenAssistantSettings => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::OpenAssistantSettings);
            }
            TopBarUiAction::OpenChannelSettings => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::OpenChannelSettings);
            }
            TopBarUiAction::OpenContactProfile => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::OpenContactProfile);
            }
            TopBarUiAction::ToggleSidePanel => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::ToggleSidePanel);
            }
            TopBarUiAction::NewThread => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.dismiss_side_chats_popover();
                self.profile_popover_open = false;
                self.thread_tab_menu_id = None;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::NewThread);
            }
            TopBarUiAction::SelectThread(thread_id) => {
                self.select_thread_with_messages(thread_id.clone());
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.dismiss_side_chats_popover();
                self.thread_tab_menu_id = None;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::SelectThread(
                        thread_id,
                    ));
            }
            TopBarUiAction::DeleteThread(thread_id) => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.thread_tab_menu_id = None;
                if let Some((removed_id, label)) = self.remove_thread_tab(&thread_id) {
                    self.pending_stage_action =
                        Some(crate::views::conversation_stage::StageAction::DeleteThread {
                            thread_id: removed_id,
                            label,
                        });
                }
            }
            TopBarUiAction::CloseOtherThreads(keep_id) => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                let removed_count = self.remove_other_thread_tabs(&keep_id);
                if removed_count > 0 {
                    let summary = if self.lang_id.starts_with("zh") {
                        format!("{removed_count} 个标签页")
                    } else {
                        format!("{removed_count} tab(s)")
                    };
                    self.pending_stage_action =
                        Some(crate::views::conversation_stage::StageAction::DeleteThread {
                            thread_id: keep_id,
                            label: summary,
                        });
                }
            }
            TopBarUiAction::CloseThreadsToRight(anchor_id) => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                let removed_count = self.remove_thread_tabs_to_right(&anchor_id);
                if removed_count > 0 {
                    let summary = if self.lang_id.starts_with("zh") {
                        format!("{removed_count} 个标签页")
                    } else {
                        format!("{removed_count} tab(s)")
                    };
                    self.pending_stage_action =
                        Some(crate::views::conversation_stage::StageAction::DeleteThread {
                            thread_id: anchor_id,
                            label: summary,
                        });
                }
            }
            TopBarUiAction::ToggleThreadTabMenu(target_id) => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.thread_tab_menu_id = target_id;
            }
            TopBarUiAction::ToggleModelPicker => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.context_popover_open = false;
                self.model_picker_open = !self.model_picker_open;
                if self.model_picker_open {
                    if !self.model_catalog_synced {
                        self.pending_stage_action =
                            Some(crate::views::conversation_stage::StageAction::RefreshModelCatalog);
                    }
                    self.model_picker.ensure_selected_provider(
                        (!self.active_model_label.trim().is_empty())
                            .then_some(self.active_model_label.as_str()),
                    );
                    self.model_picker.effort_menu_open = false;
                } else {
                    self.model_picker.search_focused = false;
                    self.model_picker.effort_menu_open = false;
                }
            }
            TopBarUiAction::SelectModel {
                model_id,
                thinking_level,
            } => {
                if let Some(ref mid) = model_id {
                    let trimmed = mid.trim();
                    if trimmed.is_empty() {
                        self.bot_override_model = None;
                        self.active_model_label = self.settings_default_model.clone();
                    } else {
                        if self.can_override_bot_model {
                            self.bot_override_model = Some(trimmed.to_string());
                        }
                        self.active_model_label = trimmed.to_string();
                    }
                }
                if let Some(ref effort) = thinking_level {
                    self.active_thinking_effort = effort.clone();
                }
                self.model_picker_open = false;
                self.model_picker.search_focused = false;
                self.model_picker.effort_menu_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::SelectModel {
                        provider_id: None,
                        model_id,
                        thinking_level,
                    });
            }
            TopBarUiAction::OpenAiProvidersSettings => {
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.context_popover_open = false;
                self.model_picker.search_focused = false;
                self.model_picker.effort_menu_open = false;
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::OpenAiProvidersSettings);
            }
            TopBarUiAction::ModelPickerAction(act) => {
                use crate::components::openbot_model_picker::OpenBotModelPickerAction;
                match act {
                    OpenBotModelPickerAction::SelectProvider(pid) => {
                        if !self.model_picker.providers.is_empty()
                            && !self.model_picker.is_provider_selectable(&pid)
                        {
                            return;
                        }
                        self.model_picker.selected_provider_id = pid;
                        self.model_picker.legacy_expanded = false;
                        self.model_picker.effort_menu_open = false;
                        self.model_picker.search_query.clear();
                    }
                    OpenBotModelPickerAction::FocusSearch => {
                        self.model_picker.search_focused = true;
                        self.model_picker.effort_menu_open = false;
                    }
                    OpenBotModelPickerAction::ClearSearch => {
                        self.model_picker.search_query.clear();
                        self.model_picker.search_focused = true;
                    }
                    OpenBotModelPickerAction::SelectModel {
                        provider_id,
                        model_id,
                    } => {
                        if !self.model_picker.providers.is_empty()
                            && provider_id != "active"
                            && !self.model_picker.is_provider_selectable(&provider_id)
                        {
                            return;
                        }
                        let selected_pid = (provider_id != "active" && !provider_id.trim().is_empty())
                            .then(|| provider_id.clone());
                        self.model_picker.selected_provider_id = provider_id;
                        let trimmed = model_id.trim();
                        if !trimmed.is_empty() {
                            if self.can_override_bot_model {
                                self.bot_override_model = Some(trimmed.to_string());
                            }
                            self.active_model_label = trimmed.to_string();
                        }
                        self.model_picker_open = false;
                        self.model_picker.search_focused = false;
                        self.model_picker.effort_menu_open = false;
                        self.model_picker.search_query.clear();
                        self.pending_stage_action =
                            Some(crate::views::conversation_stage::StageAction::SelectModel {
                                provider_id: selected_pid,
                                model_id: Some(trimmed.to_string()),
                                thinking_level: None,
                            });
                    }
                    OpenBotModelPickerAction::ToggleLegacy => {
                        self.model_picker.legacy_expanded = !self.model_picker.legacy_expanded;
                    }
                    OpenBotModelPickerAction::ToggleEffortMenu => {
                        self.model_picker.effort_menu_open = !self.model_picker.effort_menu_open;
                        self.model_picker.search_focused = false;
                    }
                    OpenBotModelPickerAction::SelectEffort(effort) => {
                        self.active_thinking_effort = effort.clone();
                        self.model_picker.effort_menu_open = false;
                        self.pending_stage_action =
                            Some(crate::views::conversation_stage::StageAction::SelectModel {
                                provider_id: None,
                                model_id: None,
                                thinking_level: Some(effort),
                            });
                    }
                    OpenBotModelPickerAction::ToggleUnavailableExpanded => {
                        self.model_picker.unavailable_expanded =
                            !self.model_picker.unavailable_expanded;
                    }
                    OpenBotModelPickerAction::ReauthenticateProvider {
                        provider_id,
                        kind_hint,
                    } => {
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::ReauthenticateAiProvider {
                                provider_id,
                                kind_hint,
                            },
                        );
                    }
                    OpenBotModelPickerAction::CancelReauthenticate => {
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::CancelAiProviderReauth,
                        );
                    }
                    OpenBotModelPickerAction::RefreshAndActivateProvider(pid) => {
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::RefreshAndActivateAiProvider(pid),
                        );
                    }
                    OpenBotModelPickerAction::RefreshAllProviders => {
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::RefreshAllAiProviders,
                        );
                    }
                    OpenBotModelPickerAction::InspectProviderSettings(pid) => {
                        self.model_picker_open = false;
                        self.model_picker.search_focused = false;
                        self.model_picker.effort_menu_open = false;
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::InspectAiProviderSettings(pid),
                        );
                    }
                    OpenBotModelPickerAction::OpenProvidersSettings => {
                        self.model_picker_open = false;
                        self.model_picker.search_focused = false;
                        self.model_picker.effort_menu_open = false;
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::OpenAiProvidersSettings,
                        );
                    }
                    OpenBotModelPickerAction::Dismiss => {
                        self.model_picker_open = false;
                        self.model_picker.search_focused = false;
                        self.model_picker.effort_menu_open = false;
                    }
                }
            }
            TopBarUiAction::TogglePinnedMessagesPopover => {
                self.more_menu_open = false;
                self.model_picker_open = false;
                self.context_popover_open = false;
                self.model_picker.search_focused = false;
                self.model_picker.effort_menu_open = false;
                self.pinned_popover_open = !self.pinned_popover_open;
            }
            TopBarUiAction::JumpPinnedMessage(msg_id) => {
                self.pinned_popover_open = false;
                self.jump_to_message(msg_id);
            }
            TopBarUiAction::UnpinMessage(msg_id) => {
                self.toggle_pin_message(msg_id);
                self.sync_pinned_tracker();
                self.pending_pin_toggle = Some((msg_id, false));
            }
            TopBarUiAction::ToggleSideChatsPopover => {
                self.close_execution_popover();
                self.side_chats_suppress_hover_until = None;
                if !self.side_chats_popover_open {
                    self.more_menu_open = false;
                    self.pinned_popover_open = false;
                    self.model_picker_open = false;
                    self.context_popover_open = false;
                    self.profile_popover_open = false;
                    self.side_chats_popover_open = true;
                    self.side_chats_pinned_open = true;
                    self.side_chats_hover_close_gen =
                        self.side_chats_hover_close_gen.wrapping_add(1);
                } else if !self.side_chats_pinned_open {
                    // Opened via hover right before clicking: pin it open instead of immediately closing.
                    self.side_chats_pinned_open = true;
                    self.side_chats_hover_close_gen =
                        self.side_chats_hover_close_gen.wrapping_add(1);
                } else {
                    self.dismiss_side_chats_popover();
                }
            }
            TopBarUiAction::DismissSideChatsPopover => {
                self.dismiss_side_chats_popover();
            }
            TopBarUiAction::HoverSideChatsTrigger(hovered) => {
                if hovered {
                    if self.profile_popover_open {
                        return;
                    }
                    if self
                        .side_chats_suppress_hover_until
                        .is_some_and(|until| Instant::now() < until)
                    {
                        return;
                    }
                    self.side_chats_trigger_hovered = true;
                    self.side_chats_hover_close_gen =
                        self.side_chats_hover_close_gen.wrapping_add(1);
                    if !self.side_chats_popover_open {
                        self.close_execution_popover();
                        self.more_menu_open = false;
                        self.pinned_popover_open = false;
                        self.model_picker_open = false;
                        self.context_popover_open = false;
                        self.profile_popover_open = false;
                        self.side_chats_popover_open = true;
                        self.side_chats_pinned_open = false;
                    }
                } else {
                    self.side_chats_trigger_hovered = false;
                    self.side_chats_hover_close_gen =
                        self.side_chats_hover_close_gen.wrapping_add(1);
                }
            }
            TopBarUiAction::HoverSideChatsPopover(hovered) => {
                self.side_chats_popover_hovered = hovered;
                self.side_chats_hover_close_gen = self.side_chats_hover_close_gen.wrapping_add(1);
            }
            TopBarUiAction::ToggleSideChatsSection => {
                self.side_chats_collapsed = !self.side_chats_collapsed;
            }
            TopBarUiAction::FocusSideChatsSearch => {
                self.side_chats_search_focused = true;
                self.side_chats_pinned_open = true;
                self.side_chats_hover_close_gen = self.side_chats_hover_close_gen.wrapping_add(1);
            }
            TopBarUiAction::ClearSideChatsSearch => {
                self.side_chats_search_query.clear();
                self.side_chats_search_focused = true;
                self.side_chats_pinned_open = true;
                self.side_chats_hover_close_gen = self.side_chats_hover_close_gen.wrapping_add(1);
            }
            TopBarUiAction::ToggleProfilePopover => {
                self.close_execution_popover();
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.context_popover_open = false;
                self.close_side_chats_popover();
                self.profile_popover_open = !self.profile_popover_open;
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::ToggleProfilePopover(
                        self.profile_popover_open,
                    ),
                );
            }
            TopBarUiAction::DismissProfilePopover => {
                self.profile_popover_open = false;
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::ToggleProfilePopover(false),
                );
            }
            TopBarUiAction::InspectGroupMember { user_id } => {
                self.close_execution_popover();
                self.more_menu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.context_popover_open = false;
                self.close_side_chats_popover();
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::InspectGroupMember { user_id },
                );
            }
            TopBarUiAction::ToggleContextUsagePopover => {
                self.close_execution_popover();
                self.more_menu_open = false;
                self.ttl_submenu_open = false;
                self.pinned_popover_open = false;
                self.model_picker_open = false;
                self.model_picker.search_focused = false;
                self.model_picker.effort_menu_open = false;
                self.close_side_chats_popover();
                self.profile_popover_open = false;
                self.context_popover_open = !self.context_popover_open;
                if self.context_popover_open {
                    if let Some(ref mut u) = self.context_usage {
                        u.manual_error = None;
                    }
                    if let Some(cid) = self.active_chat_id {
                        if let Some(u) = self.context_usage_by_chat.get_mut(&cid) {
                            u.manual_error = None;
                        }
                    }
                }
            }
            TopBarUiAction::ContextPopoverAction(act) => {
                use crate::views::openbot::ContextPopoverUiAction;
                match act {
                    ContextPopoverUiAction::Dismiss => {
                        self.context_popover_open = false;
                    }
                    ContextPopoverUiAction::ToggleBreakdown => {
                        self.context_breakdown_expanded = !self.context_breakdown_expanded;
                    }
                    ContextPopoverUiAction::CompactNow => {
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::CompactActiveContext,
                        );
                    }
                    ContextPopoverUiAction::StartNewChat => {
                        self.context_popover_open = false;
                        self.pending_stage_action = Some(
                            crate::views::conversation_stage::StageAction::StartFreshBotChat,
                        );
                    }
                }
            }
        }
    }

    /// Handles interactive actions from the Session HUD strip and its Execution Location popover,
    /// including dual hover-preview + click-pin popover lifecycle with grace auto-close.
    pub fn handle_session_hud_action(
        &mut self,
        action: crate::views::stage::session_hud::SessionHudAction,
        cx: &mut Context<Self>,
    ) {
        use crate::views::stage::session_hud::SessionHudAction;
        match action {
            SessionHudAction::CycleAgentMode => {
                self.cycle_hud_agent_mode(false);
                self.pending_hud_action = Some(action);
            }
            SessionHudAction::OpenModelPicker => {
                self.close_execution_popover();
                self.model_picker_open = !self.model_picker_open;
                self.pending_hud_action = Some(action);
            }
            SessionHudAction::OpenContextPopover => {
                self.close_execution_popover();
                self.context_popover_open = !self.context_popover_open;
                self.pending_hud_action = Some(action);
            }
            SessionHudAction::ToggleExecutionPopover => {
                self.execution_popover_suppress_hover_until = None;
                if !self.execution_popover_open {
                    self.more_menu_open = false;
                    self.pinned_popover_open = false;
                    self.model_picker_open = false;
                    self.context_popover_open = false;
                    self.profile_popover_open = false;
                    self.close_side_chats_popover();
                    self.execution_popover_open = true;
                    self.execution_popover_pinned = true;
                    self.execution_popover_hover_close_gen =
                        self.execution_popover_hover_close_gen.wrapping_add(1);
                } else if !self.execution_popover_pinned {
                    // Hover-opened right before click: pin open instead of immediately closing.
                    self.execution_popover_pinned = true;
                    self.execution_popover_hover_close_gen =
                        self.execution_popover_hover_close_gen.wrapping_add(1);
                } else {
                    self.dismiss_execution_popover();
                }
            }
            SessionHudAction::HoverExecutionBadge(hovered) => {
                if hovered {
                    if self.profile_popover_open || self.model_picker_open || self.context_popover_open
                    {
                        return;
                    }
                    if self
                        .execution_popover_suppress_hover_until
                        .is_some_and(|until| Instant::now() < until)
                    {
                        return;
                    }
                    self.execution_badge_hovered = true;
                    self.execution_popover_hover_close_gen =
                        self.execution_popover_hover_close_gen.wrapping_add(1);
                    if !self.execution_popover_open {
                        self.more_menu_open = false;
                        self.pinned_popover_open = false;
                        self.close_side_chats_popover();
                        self.execution_popover_open = true;
                        self.execution_popover_pinned = false;
                    }
                } else {
                    self.execution_badge_hovered = false;
                    self.execution_popover_hover_close_gen =
                        self.execution_popover_hover_close_gen.wrapping_add(1);
                    if self.should_schedule_execution_hover_close() {
                        let close_gen = self.execution_popover_hover_close_gen;
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            app.background_executor()
                                .timer(Duration::from_millis(K_SIDE_CHATS_HOVER_GRACE_MS))
                                .await;
                            let _ = weak.update(app, |this, cx| {
                                if this.execution_popover_hover_close_gen == close_gen
                                    && this.should_schedule_execution_hover_close()
                                {
                                    this.close_execution_popover();
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            SessionHudAction::HoverExecutionPopover(hovered) => {
                self.execution_popover_hovered = hovered;
                self.execution_popover_hover_close_gen =
                    self.execution_popover_hover_close_gen.wrapping_add(1);
                if !hovered && self.should_schedule_execution_hover_close() {
                    let close_gen = self.execution_popover_hover_close_gen;
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        app.background_executor()
                            .timer(Duration::from_millis(K_SIDE_CHATS_HOVER_GRACE_MS))
                            .await;
                        let _ = weak.update(app, |this, cx| {
                            if this.execution_popover_hover_close_gen == close_gen
                                && this.should_schedule_execution_hover_close()
                            {
                                this.close_execution_popover();
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            SessionHudAction::DismissExecutionPopover => {
                self.dismiss_execution_popover();
            }
            SessionHudAction::CopyExecutionWorkspace(path) => {
                cx.write_to_clipboard(ClipboardItem::new_string(path));
                let msg = crate::i18n::tr_str(
                    &self.lang_id,
                    "已复制工作区路径",
                    "Workspace path copied",
                )
                .to_string();
                self.show_toast_banner(msg, cx);
            }
            SessionHudAction::SetBotExecutionMode { .. }
            | SessionHudAction::OpenExecutionWorkspace(_)
            | SessionHudAction::OpenAiProvidersSettings => {
                self.dismiss_execution_popover();
                self.pending_hud_action = Some(action);
            }
            other => {
                self.pending_hud_action = Some(other);
            }
        }
        cx.notify();
    }

    pub fn handle_topbar_action(&mut self, action: TopBarUiAction, cx: &mut Context<Self>) {
        if matches!(action, TopBarUiAction::ForwardSelected) && self.no_forwards {
            let toast = crate::i18n::tr_str(
                &self.lang_id,
                "此会话禁止转发和复制内容",
                "Forwarding and copying are restricted in this chat",
            )
            .to_string();
            self.selected_message_ids.clear();
            self.select_mode_active = false;
            self.show_toast_banner(toast, cx);
            return;
        }
        if matches!(action, TopBarUiAction::CopySelected) {
            if self.no_forwards {
                let toast = crate::i18n::tr_str(
                    &self.lang_id,
                    "此会话禁止转发和复制内容",
                    "Forwarding and copying are restricted in this chat",
                )
                .to_string();
                self.selected_message_ids.clear();
                self.select_mode_active = false;
                self.show_toast_banner(toast, cx);
                return;
            }
            let mut parts = Vec::new();
            for &id in &self.selected_message_ids {
                if let Some(t) = self.copy_message_text(id) {
                    parts.push(t);
                }
            }
            if !parts.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(parts.join("\n")));
                let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Copied to clipboard").to_string();
                self.show_toast_banner(msg, cx);
            }
            self.selected_message_ids.clear();
            self.select_mode_active = false;
            cx.notify();
            return;
        }
        let is_side_chats_hover_leave = matches!(
            action,
            TopBarUiAction::HoverSideChatsTrigger(false)
                | TopBarUiAction::HoverSideChatsPopover(false)
        );
        self.apply_topbar_action(action);
        if is_side_chats_hover_leave && self.should_schedule_side_chats_hover_close() {
            let close_gen = self.side_chats_hover_close_gen;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(Duration::from_millis(K_SIDE_CHATS_HOVER_GRACE_MS))
                    .await;
                let _ = weak.update(app, |this, cx| {
                    if this.side_chats_hover_close_gen == close_gen
                        && this.should_schedule_side_chats_hover_close()
                    {
                        this.close_side_chats_popover();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn clear_hover_grace(&mut self) {
        if self.hover_grace.is_some() {
            self.hover_grace = None;
            self.hover_grace_generation = self.hover_grace_generation.wrapping_add(1);
        }
    }

    fn has_any_direct_hover(&self) -> bool {
        self.hovered_message_id.is_some()
            || self.hovered_gutter_id.is_some()
            || self.hovered_action_row_id.is_some()
            || self.hovered_reaction_bar_id.is_some()
            || self.hovered_reaction_bridge_id.is_some()
            || self.reaction_picker_msg_id.is_some()
    }

    /// Applies hover, reaction-picker, or reaction-toggle bubble actions without requiring a GPUI window context.
    /// Returns `Some(should_notify)` when handled here, or `None` for other `BubbleUiAction` variants.
    pub fn apply_reaction_ui_action(&mut self, action: &BubbleUiAction) -> Option<bool> {
        match action {
            BubbleUiAction::ToggleReaction(msg_id, emoji) => {
                self.toggle_reaction(*msg_id, emoji);
                self.reaction_picker_msg_id = None;
                self.hovered_reaction_bar_id = None;
                self.hovered_reaction_bridge_id = None;
                self.quick_strip_msg_id = None;
                self.clear_hover_grace();
                self.enqueue_reaction_toggle(*msg_id, emoji.clone());
                Some(true)
            }
            BubbleUiAction::ToggleReactionPicker(msg_id) => {
                self.clear_hover_grace();
                self.quick_strip_msg_id = None;
                if self.reaction_picker_msg_id == Some(*msg_id) {
                    self.reaction_picker_msg_id = None;
                } else {
                    self.reaction_picker_msg_id = Some(*msg_id);
                }
                Some(true)
            }
            BubbleUiAction::SetHover(hovered) => {
                self.clear_hover_grace();
                let prev_qs = self.quick_strip_msg_id;
                if *hovered != self.quick_strip_msg_id {
                    self.quick_strip_msg_id = None;
                }
                if self.hovered_message_id != *hovered || self.quick_strip_msg_id != prev_qs {
                    self.hovered_message_id = *hovered;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            BubbleUiAction::SetBubbleHover(msg_id, hovered) => {
                let prev_qs = self.quick_strip_msg_id;
                if *hovered {
                    let keep_strip =
                        self.reaction_overlay_mode(*msg_id) == Some(ReactionOverlayMode::QuickStrip);
                    self.clear_hover_grace();
                    if !keep_strip {
                        self.quick_strip_msg_id = None;
                    }
                }
                let next = if *hovered {
                    Some(*msg_id)
                } else if self.hovered_message_id == Some(*msg_id) {
                    None
                } else {
                    self.hovered_message_id
                };
                if self.hovered_message_id != next || self.quick_strip_msg_id != prev_qs {
                    self.hovered_message_id = next;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            BubbleUiAction::SetBubbleGutterHover(msg_id, hovered) => {
                let prev_qs = self.quick_strip_msg_id;
                if *hovered {
                    let keep_strip =
                        self.reaction_overlay_mode(*msg_id) == Some(ReactionOverlayMode::QuickStrip);
                    self.clear_hover_grace();
                    if !keep_strip {
                        self.quick_strip_msg_id = None;
                    }
                }
                let next = if *hovered {
                    Some(*msg_id)
                } else if self.hovered_gutter_id == Some(*msg_id) {
                    None
                } else {
                    self.hovered_gutter_id
                };
                if self.hovered_gutter_id != next || self.quick_strip_msg_id != prev_qs {
                    self.hovered_gutter_id = next;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            BubbleUiAction::SetActionRowHover(msg_id, hovered) => {
                let prev_qs = self.quick_strip_msg_id;
                if *hovered {
                    let keep_strip =
                        self.reaction_overlay_mode(*msg_id) == Some(ReactionOverlayMode::QuickStrip);
                    self.clear_hover_grace();
                    if !keep_strip {
                        self.quick_strip_msg_id = None;
                    }
                }
                let next = if *hovered {
                    Some(*msg_id)
                } else if self.hovered_action_row_id == Some(*msg_id) {
                    None
                } else {
                    self.hovered_action_row_id
                };
                if self.hovered_action_row_id != next || self.quick_strip_msg_id != prev_qs {
                    self.hovered_action_row_id = next;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            BubbleUiAction::SetReactionBarHover(msg_id, hovered) => {
                let prev_qs = self.quick_strip_msg_id;
                if *hovered {
                    self.clear_hover_grace();
                    self.quick_strip_msg_id = Some(*msg_id);
                }
                let next = if *hovered {
                    Some(*msg_id)
                } else if self.hovered_reaction_bar_id == Some(*msg_id) {
                    None
                } else {
                    self.hovered_reaction_bar_id
                };
                if self.hovered_reaction_bar_id != next || self.quick_strip_msg_id != prev_qs {
                    self.hovered_reaction_bar_id = next;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            BubbleUiAction::SetReactionBridgeHover(msg_id, hovered) => {
                let prev_qs = self.quick_strip_msg_id;
                if *hovered {
                    self.clear_hover_grace();
                    self.quick_strip_msg_id = Some(*msg_id);
                }
                let next = if *hovered {
                    Some(*msg_id)
                } else if self.hovered_reaction_bridge_id == Some(*msg_id) {
                    None
                } else {
                    self.hovered_reaction_bridge_id
                };
                if self.hovered_reaction_bridge_id != next || self.quick_strip_msg_id != prev_qs {
                    self.hovered_reaction_bridge_id = next;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            _ => None,
        }
    }

    pub fn is_reaction_overlay_visible(&self, msg_id: u64) -> bool {
        self.reaction_overlay_mode(msg_id).is_some()
    }

    pub fn handle_bubble_action(&mut self, action: BubbleUiAction, cx: &mut Context<Self>) {
        let hover_leave_candidate = match &action {
            BubbleUiAction::SetBubbleHover(mid, false)
            | BubbleUiAction::SetBubbleGutterHover(mid, false)
            | BubbleUiAction::SetActionRowHover(mid, false)
            | BubbleUiAction::SetReactionBarHover(mid, false)
            | BubbleUiAction::SetReactionBridgeHover(mid, false) => {
                self.reaction_overlay_mode(*mid).map(|mode| (*mid, mode))
            }
            _ => None,
        };

        if let Some(should_notify) = self.apply_reaction_ui_action(&action) {
            if let Some((leave_mid, prev_mode)) = hover_leave_candidate {
                if !self.has_any_direct_hover()
                    && self.selected_message_ids.is_empty()
                    && self.active_context_menu.is_none()
                    && matches!(
                        prev_mode,
                        ReactionOverlayMode::CornerButton | ReactionOverlayMode::QuickStrip
                    )
                {
                    self.hover_grace = Some((leave_mid, prev_mode));
                    self.hover_grace_generation = self.hover_grace_generation.wrapping_add(1);
                    let grace_gen = self.hover_grace_generation;
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        app.background_executor()
                            .timer(Duration::from_millis(K_REACTION_HOVER_GRACE_MS))
                            .await;
                        let _ = weak.update(app, |this, cx| {
                            if this.hover_grace_generation == grace_gen {
                                this.hover_grace = None;
                                if !this.has_any_direct_hover() {
                                    this.quick_strip_msg_id = None;
                                }
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            if should_notify {
                cx.notify();
            }
            return;
        }
        match action {
            BubbleUiAction::ClickReplyQuote(target_id) => self.jump_to_message(target_id),
            BubbleUiAction::ToggleReaction(..)
            | BubbleUiAction::ToggleReactionPicker(..)
            | BubbleUiAction::SetHover(..)
            | BubbleUiAction::SetBubbleHover(..)
            | BubbleUiAction::SetBubbleGutterHover(..)
            | BubbleUiAction::SetActionRowHover(..)
            | BubbleUiAction::SetReactionBarHover(..)
            | BubbleUiAction::SetReactionBridgeHover(..) => unreachable!(),
            BubbleUiAction::StartBubbleTextSelection(msg_id, pos, shift_held) => {
                self.start_bubble_text_selection_at(msg_id, pos, shift_held, cx);
                return;
            }
            BubbleUiAction::ToggleSelect(msg_id) => {
                self.reaction_picker_msg_id = None;
                self.quick_strip_msg_id = None;
                self.clear_hover_grace();
                self.clear_text_selection();
                self.toggle_select_message(msg_id);
            }
            BubbleUiAction::OpenContextMenu(msg_id, pos) => {
                self.open_message_context_menu(msg_id, pos, None, cx);
            }
            BubbleUiAction::OpenLinkContextMenu(msg_id, url, pos) => {
                self.open_message_context_menu(msg_id, pos, Some(url), cx);
            }
            BubbleUiAction::Media(ma) => match ma {
                MediaCardAction::OpenViewer { msg_id, url, is_video, album_index } => {
                    let mut gallery = Vec::new();
                    let mut start_idx = 0usize;
                    for m in &self.messages {
                        match &m.content {
                            MessageContent::Media { media_type, url: murl, caption, duration_secs, .. }
                                if matches!(media_type, MediaType::Photo | MediaType::Video) =>
                            {
                                if m.id == msg_id && murl == &url {
                                    start_idx = gallery.len();
                                }
                                gallery.push(crate::views::media_viewer::MediaViewerItem {
                                    id: m.id,
                                    url: murl.clone(),
                                    is_video: *media_type == MediaType::Video,
                                    caption: caption.clone(),
                                    sender_name: m.sender_name.clone(),
                                    date: m.timestamp.clone(),
                                    duration_secs: *duration_secs,
                                });
                            }
                            MessageContent::VideoNote { url: murl, duration_secs, .. } => {
                                if m.id == msg_id && murl == &url {
                                    start_idx = gallery.len();
                                }
                                gallery.push(crate::views::media_viewer::MediaViewerItem {
                                    id: m.id,
                                    url: murl.clone(),
                                    is_video: true,
                                    caption: None,
                                    sender_name: m.sender_name.clone(),
                                    date: m.timestamp.clone(),
                                    duration_secs: Some(*duration_secs),
                                });
                            }
                            MessageContent::Album { items, caption } => {
                                for (idx, item) in items.iter().enumerate() {
                                    if m.id == msg_id && album_index == Some(idx) {
                                        start_idx = gallery.len();
                                    }
                                    gallery.push(crate::views::media_viewer::MediaViewerItem {
                                        id: m.id,
                                        url: item.url.clone(),
                                        is_video: item.media_type == MediaType::Video,
                                        caption: caption.clone(),
                                        sender_name: m.sender_name.clone(),
                                        date: m.timestamp.clone(),
                                        duration_secs: None,
                                    });
                                }
                            }
                            MessageContent::Animation { file_id, duration_secs, caption, .. } => {
                                if m.id == msg_id && file_id == &url {
                                    start_idx = gallery.len();
                                }
                                gallery.push(crate::views::media_viewer::MediaViewerItem {
                                    id: m.id,
                                    url: file_id.clone(),
                                    is_video: false,
                                    caption: caption.clone(),
                                    sender_name: m.sender_name.clone(),
                                    date: m.timestamp.clone(),
                                    duration_secs: Some(*duration_secs),
                                });
                            }
                            _ => {}
                        }
                    }
                    if gallery.is_empty() {
                        gallery.push(crate::views::media_viewer::MediaViewerItem {
                            id: msg_id,
                            url: url.clone(),
                            is_video,
                            caption: None,
                            sender_name: String::new(),
                            date: String::new(),
                            duration_secs: None,
                        });
                    }
                    self.pending_media_url = Some((url, is_video));
                    self.pending_media_viewer_items = Some((gallery, start_idx));
                }
                MediaCardAction::ToggleSpoilerMedia(msg_id) => {
                    if !self.revealed_spoilers.insert((msg_id, usize::MAX)) {
                        self.revealed_spoilers.remove(&(msg_id, usize::MAX));
                    }
                }
                MediaCardAction::ToggleVoicePlay(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Voice { ref mut is_playing, playback_position_secs, playback_speed, .. } = m.content {
                            *is_playing = !*is_playing;
                            self.pending_voice_playback = Some((msg_id, *is_playing, playback_position_secs, playback_speed));
                        }
                    }
                }
                MediaCardAction::CycleVoiceSpeed(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Voice { ref mut playback_speed, is_playing, playback_position_secs, .. } = m.content {
                            *playback_speed = if (*playback_speed - 1.0).abs() < 0.1 {
                                1.5
                            } else if (*playback_speed - 1.5).abs() < 0.1 {
                                2.0
                            } else {
                                1.0
                            };
                            self.pending_voice_playback = Some((msg_id, is_playing, playback_position_secs, *playback_speed));
                        }
                    }
                }
                MediaCardAction::SeekVoice(msg_id, frac) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Voice { duration_secs, ref mut playback_position_secs, is_playing, playback_speed, .. } = m.content {
                            *playback_position_secs = (duration_secs as f32) * frac.clamp(0.0, 1.0);
                            self.pending_voice_playback = Some((msg_id, is_playing, *playback_position_secs, playback_speed));
                        }
                    }
                }
                MediaCardAction::ToggleAudioPlay(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Audio { ref mut is_playing, playback_position_secs, playback_speed, .. } = m.content {
                            *is_playing = !*is_playing;
                            self.pending_voice_playback = Some((msg_id, *is_playing, playback_position_secs, playback_speed));
                        }
                    }
                }
                MediaCardAction::CycleAudioSpeed(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Audio { ref mut playback_speed, is_playing, playback_position_secs, .. } = m.content {
                            *playback_speed = if (*playback_speed - 1.0).abs() < 0.1 {
                                1.5
                            } else if (*playback_speed - 1.5).abs() < 0.1 {
                                2.0
                            } else {
                                1.0
                            };
                            self.pending_voice_playback = Some((msg_id, is_playing, playback_position_secs, *playback_speed));
                        }
                    }
                }
                MediaCardAction::SeekAudio(msg_id, frac) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Audio { duration_secs, ref mut playback_position_secs, is_playing, playback_speed, .. } = m.content {
                            *playback_position_secs = (duration_secs as f32) * frac.clamp(0.0, 1.0);
                            self.pending_voice_playback = Some((msg_id, is_playing, *playback_position_secs, playback_speed));
                        }
                    }
                }
                MediaCardAction::ToggleVideoNotePlay(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::VideoNote { ref mut is_playing, is_muted, .. } = m.content {
                            *is_playing = !*is_playing;
                            self.pending_video_note_playback = Some((msg_id, *is_playing, is_muted));
                        }
                    }
                }
                MediaCardAction::ToggleVideoNoteMute(msg_id) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::VideoNote { is_playing, ref mut is_muted, .. } = m.content {
                            *is_muted = !*is_muted;
                            self.pending_video_note_playback = Some((msg_id, is_playing, *is_muted));
                        }
                    }
                }
                MediaCardAction::RichText(rt) => self.handle_rich_text_action(rt, cx),
            },
            BubbleUiAction::Interactive(ia) => match ia {
                InteractiveCardAction::VotePoll(msg_id, option_id) => {
                    let is_multi = self
                        .message_meta
                        .get(&msg_id)
                        .is_some_and(|m| m.poll_allows_multiple);
                    let already_voted = self
                        .messages
                        .iter()
                        .find(|m| m.id == msg_id)
                        .is_some_and(|m| match &m.content {
                            MessageContent::Poll { selected_option_id, options, .. } => {
                                selected_option_id.is_some() || options.iter().any(|o| o.is_selected)
                            }
                            _ => false,
                        });
                    if is_multi && !already_voted {
                        let meta = self.message_meta.entry(msg_id).or_default();
                        if let Some(pos) = meta.poll_selected_ids.iter().position(|&id| id == option_id) {
                            meta.poll_selected_ids.remove(pos);
                        } else {
                            meta.poll_selected_ids.push(option_id);
                        }
                    } else {
                        self.vote_poll(msg_id, option_id);
                        self.pending_poll_vote = Some((msg_id, option_id));
                    }
                }
                InteractiveCardAction::SubmitMultiPollVote(msg_id) => {
                    let chosen: Vec<u8> = self
                        .message_meta
                        .get(&msg_id)
                        .map(|m| m.poll_selected_ids.iter().map(|&id| id as u8).collect())
                        .unwrap_or_default();
                    if !chosen.is_empty() {
                        if let Some(&first) = chosen.first() {
                            self.vote_poll(msg_id, u32::from(first));
                        }
                        self.pending_poll_vote_multi = Some((msg_id, chosen));
                    }
                }
                InteractiveCardAction::RetractPollVote(msg_id) => {
                    if let Some(meta) = self.message_meta.get_mut(&msg_id) {
                        meta.poll_selected_ids.clear();
                    }
                    self.pending_poll_retract = Some(msg_id);
                }
                InteractiveCardAction::ClosePoll(msg_id) => {
                    self.pending_poll_close = Some(msg_id);
                }
                InteractiveCardAction::ViewPollVoters(msg_id) => {
                    self.pending_poll_voters = Some(msg_id);
                }
                InteractiveCardAction::ToggleTodoItem {
                    msg_id,
                    item_id,
                    completed,
                } => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Todo(ref mut todo) = m.content {
                            if let Some(it) = todo.items.iter_mut().find(|i| i.id == item_id) {
                                it.completed = completed;
                                it.completed_at_ms = completed.then(|| chrono::Utc::now().timestamp_millis());
                            }
                            todo.recalculate_completed();
                        }
                    }
                    self.pending_todo_toggle = Some((msg_id, item_id, completed));
                }
                InteractiveCardAction::PromptAppendTodoItem(msg_id) => {
                    self.pending_todo_append_prompt = Some(msg_id);
                }
                InteractiveCardAction::AppendTodoItem { msg_id, title } => {
                    if !title.trim().is_empty() {
                        self.pending_todo_append_prompt = Some(msg_id);
                    }
                }
                InteractiveCardAction::OpenHtmlWidget(msg_id, url) => {
                    if crate::views::stage::cards_interactive::is_safe_html_widget_url(&url) {
                        let bot_id = self
                            .message_meta
                            .get(&msg_id)
                            .and_then(|m| m.html_widget_bot_id)
                            .or_else(|| {
                                self.messages
                                    .iter()
                                    .find(|m| m.id == msg_id)
                                    .map(|m| m.sender_id)
                                    .filter(|&id| id > 0)
                            });
                        self.pending_open_html_widget = Some((msg_id, url, bot_id));
                    }
                }
                InteractiveCardAction::CallBack(_msg_id, video) => {
                    if video { self.pending_video_call = true; } else { self.pending_call_request = true; }
                }
                InteractiveCardAction::OpenStory(_msg_id, user_name) => {
                    self.pending_bot_action = Some(format!("Story: {}", user_name));
                }
                InteractiveCardAction::PayInvoice(msg_id, _title, _stars) => {
                    if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                        if let MessageContent::Invoice { ref mut status, .. } = m.content {
                            *status = match *status {
                                InvoiceStatus::Pending => InvoiceStatus::Paid,
                                InvoiceStatus::Paid => InvoiceStatus::Paid,
                                InvoiceStatus::Refunded => InvoiceStatus::Paid,
                            };
                        }
                    }
                }
                InteractiveCardAction::BotButton(msg_id, btn) => {
                    self.pending_bot_button_action = Some((msg_id, btn));
                }
                InteractiveCardAction::GenerativeButton(msg_id, _btn_id, payload) => {
                    self.pending_bot_action_msg_id = Some(msg_id);
                    self.pending_bot_action = Some(payload);
                }
                InteractiveCardAction::BotAssist(ba) => match ba {
                    BotAssistCardAction::FocusLoginField { card_id, field } => {
                        self.focus_bot_card_field(&card_id, field);
                    }
                    BotAssistCardAction::ToggleShowPassword { card_id } => {
                        self.toggle_bot_card_show_password(&card_id);
                    }
                    BotAssistCardAction::ToggleAutoReuse { card_id } => {
                        self.toggle_bot_card_auto_reuse(&card_id);
                    }
                    BotAssistCardAction::ClickCaptchaPoint { card_id, point } => {
                        let max_clicks = self
                            .find_bot_assist_card(&card_id)
                            .and_then(|c| match &c.payload {
                                bot_browser::AssistCardPayload::ClickCaptcha {
                                    max_clicks,
                                    status:
                                        bot_browser::AssistCardStatus::AwaitingUser
                                        | bot_browser::AssistCardStatus::TimedOutResumable,
                                    ..
                                } => Some(*max_clicks),
                                _ => None,
                            });
                        if let Some(cap) = max_clicks {
                            self.bot_assist_click_drafts
                                .entry(card_id)
                                .or_default()
                                .push_point(point, cap);
                        }
                    }
                    BotAssistCardAction::ResetCaptchaClicks { card_id } => {
                        if let Some(draft) = self.bot_assist_click_drafts.get_mut(&card_id) {
                            draft.clear();
                        }
                    }
                    BotAssistCardAction::ToggleSubagentActivityExpanded { card_id } => {
                        self.toggle_subagent_activity_expanded(&card_id);
                    }
                    BotAssistCardAction::SetDomainApprovalDenyNote { card_id, note } => {
                        self.set_domain_approval_deny_note(&card_id, note);
                    }
                    BotAssistCardAction::SubmitLogin { .. }
                    | BotAssistCardAction::ApproveReuse { .. }
                    | BotAssistCardAction::CancelCard { .. }
                    | BotAssistCardAction::SubmitCaptchaClicks { .. }
                    | BotAssistCardAction::OpenBrowserPreview { .. }
                    | BotAssistCardAction::CompleteBrowserTakeover { .. }
                    | BotAssistCardAction::CancelBrowserTakeover { .. }
                    | BotAssistCardAction::OpenConnectorPage { .. }
                    | BotAssistCardAction::RefreshOrReauthConnector { .. }
                    | BotAssistCardAction::ExportSubagentDownload { .. }
                    | BotAssistCardAction::ResolveDomainApproval { .. }
                    | BotAssistCardAction::FillFromCredentialVault { .. }
                    | BotAssistCardAction::MiniAppReviewConsent { .. }
                    | BotAssistCardAction::MiniAppReviewRetry { .. }
                    | BotAssistCardAction::MiniAppReviewAskBotFix { .. }
                    | BotAssistCardAction::MiniAppReviewOpenApp { .. }
                    | BotAssistCardAction::MiniAppReviewOpenStore
                    | BotAssistCardAction::MiniAppReviewOpenSettings
                    | BotAssistCardAction::MiniAppReviewVerifyDomain { .. }
                    | BotAssistCardAction::MiniAppReviewCopyText { .. } => {
                        self.pending_bot_assist_action = Some(ba);
                    }
                },
                InteractiveCardAction::OpenLinkContextMenu(msg_id, url, pos) => {
                    self.open_message_context_menu(msg_id, pos, Some(url), cx);
                }
            },
            BubbleUiAction::Context(ca) => {
                self.handle_context_action(ca, cx);
                return;
            }
            BubbleUiAction::RichText(rt) => self.handle_rich_text_action(rt, cx),
            BubbleUiAction::DownloadDoc(_msg_id, url, file_name) => {
                self.pending_download_url = Some((url, file_name));
            }
            BubbleUiAction::OpenContact(uid) => self.pending_open_profile_peer_id = Some(uid),
            BubbleUiAction::OpenWebUrl(url) => {
                self.pending_open_url = Some(url);
                self.pending_open_url_external = false;
                self.pending_open_url_force_builtin = false;
            }
            BubbleUiAction::OpenInstantView(url, title) => self.pending_iv_url = Some((url, title)),
            BubbleUiAction::ToggleErrorDetails(msg_id) => {
                if !self.expanded_error_msg_ids.insert(msg_id) {
                    self.expanded_error_msg_ids.remove(&msg_id);
                }
                self.row_height_cache.mark_dirty();
            }
            BubbleUiAction::ToggleAgentSteps(msg_id) => {
                if !self.expanded_steps_msg_ids.insert(msg_id) {
                    self.expanded_steps_msg_ids.remove(&msg_id);
                }
                self.row_height_cache.mark_dirty();
            }
            BubbleUiAction::OpenTurnTrace(msg_id) => {
                if !self.open_turn_trace_modal(msg_id) {
                    if !self.expanded_steps_msg_ids.insert(msg_id) {
                        self.expanded_steps_msg_ids.remove(&msg_id);
                    }
                    self.row_height_cache.mark_dirty();
                }
            }
            BubbleUiAction::TogglePlanCard(msg_id) => {
                self.toggle_plan_card(msg_id);
            }
            BubbleUiAction::ToggleLongMessage(msg_id) => {
                if !self.expanded_long_msg_ids.insert(msg_id) {
                    self.expanded_long_msg_ids.remove(&msg_id);
                }
                self.row_height_cache.mark_dirty();
            }
            BubbleUiAction::CopyMessageText(msg_id) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else if let Some(t) = self
                    .selected_text_for_message(msg_id)
                    .or_else(|| self.copy_message_text(msg_id))
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Copied to clipboard").to_string();
                    self.show_toast_banner(msg, cx);
                }
            }
            BubbleUiAction::CopyRawText(raw) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(raw));
                    let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Copied to clipboard").to_string();
                    self.show_toast_banner(msg, cx);
                }
            }
            BubbleUiAction::OpenSenderDm {
                user_id,
                sender_name,
            } => {
                self.pending_stage_action =
                    Some(crate::views::conversation_stage::StageAction::OpenSenderDm {
                        user_id,
                        sender_name,
                    });
            }
            BubbleUiAction::RetryFailedMessage(msg_id) => {
                if let Some(m) = self.messages.iter_mut().find(|m| m.id == msg_id) {
                    if m.delivery_status == crate::views::stage::cards::models::DeliveryStatus::Failed
                    {
                        m.delivery_status =
                            crate::views::stage::cards::models::DeliveryStatus::Sending;
                        let toast = crate::i18n::tr_str(
                            &self.lang_id,
                            "正在重新发送消息…",
                            "Retrying message...",
                        )
                        .to_string();
                        self.show_toast_banner(toast, cx);
                    }
                }
            }
            BubbleUiAction::ReauthenticateProvider {
                provider_id,
                kind_hint,
            } => {
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::ReauthenticateAiProvider {
                        provider_id,
                        kind_hint,
                    },
                );
            }
            BubbleUiAction::RefreshAndActivateProvider(pid) => {
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::RefreshAndActivateAiProvider(pid),
                );
            }
            BubbleUiAction::RefreshAiProviders => {
                self.pending_stage_action = Some(
                    crate::views::conversation_stage::StageAction::RefreshAllAiProviders,
                );
            }
            BubbleUiAction::OpenAiProvidersSettings(pid_opt) => {
                self.pending_stage_action = Some(match pid_opt.filter(|p| !p.trim().is_empty()) {
                    Some(pid) => {
                        crate::views::conversation_stage::StageAction::InspectAiProviderSettings(pid)
                    }
                    None => crate::views::conversation_stage::StageAction::OpenAiProvidersSettings,
                });
            }
            BubbleUiAction::OpenReactionVoters(msg_id, emoji_filter) => {
                self.pending_reaction_voters = Some((msg_id, emoji_filter));
            }
            BubbleUiAction::ClickViaBot(bot_id, handle) => {
                self.pending_via_bot_click = Some((bot_id, handle));
            }
            BubbleUiAction::OpenPostComments(msg_id) => {
                if let Some(cid) = self.active_chat_id {
                    self.pending_stage_action = Some(
                        crate::views::conversation_stage::StageAction::OpenPostComments {
                            channel_chat_id: cid,
                            post_message_id: msg_id,
                        },
                    );
                }
            }
        }
        cx.notify();
    }

    pub fn handle_rich_text_action(&mut self, action: RichTextAction, cx: &mut Context<Self>) {
        match action {
            RichTextAction::ToggleSpoiler(msg_id, idx) => {
                if !self.revealed_spoilers.insert((msg_id, idx)) {
                    self.revealed_spoilers.remove(&(msg_id, idx));
                }
            }
            RichTextAction::ToggleBlockquote(msg_id, idx) => {
                if !self.expanded_quotes.insert((msg_id, idx)) {
                    self.expanded_quotes.remove(&(msg_id, idx));
                }
            }
            RichTextAction::CopyCode(code) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(code));
                    let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Code copied").to_string();
                    self.show_toast_banner(msg, cx);
                }
            }
            RichTextAction::OpenUrl(url) => {
                self.pending_open_url = Some(url);
                self.pending_open_url_external = false;
                self.pending_open_url_force_builtin = false;
                cx.notify();
            }
            RichTextAction::OpenUrlExternal(url) => {
                self.pending_open_url = Some(url);
                self.pending_open_url_external = true;
                self.pending_open_url_force_builtin = false;
                cx.notify();
            }
            RichTextAction::ClickHashtag(tag) => {
                self.pending_hashtag_search = Some(tag);
                cx.notify();
            }
            RichTextAction::ClickMention(mention) => {
                self.pending_mention_click = Some(mention);
                cx.notify();
            }
            RichTextAction::ClickBotCommand(cmd) => {
                self.pending_bot_action_msg_id = None;
                self.pending_bot_action = Some(cmd);
            }
        }
    }

    pub(crate) fn open_message_context_menu(
        &mut self,
        msg_id: u64,
        pos: Point<Pixels>,
        explicit_link: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (is_system_local_card, webpage_fallback_url, is_outgoing, is_pinned, text_snippet, is_local_only) =
            self.messages
                .iter()
                .find(|m| m.id == msg_id)
                .map(|m| {
                    let is_sys_card = matches!(
                        m.content,
                        MessageContent::LocalBotAssistCard(_)
                            | MessageContent::AgentPlanCard(_)
                            | MessageContent::ContextCompactionMarker(_)
                    );
                    let webpage_url = match &m.content {
                        MessageContent::WebPage { url, .. } if !url.trim().is_empty() => {
                            Some(url.trim().to_string())
                        }
                        _ => None,
                    };
                    let snippet = match &m.content {
                        MessageContent::Text { text, .. } => Some(text.clone()),
                        MessageContent::Media { caption, .. }
                        | MessageContent::Album { caption, .. } => caption.clone(),
                        MessageContent::WebPage { url, .. } => Some(url.clone()),
                        _ => None,
                    };
                    (
                        is_sys_card,
                        webpage_url,
                        m.is_outgoing(),
                        m.is_pinned,
                        snippet,
                        m.is_local_only(),
                    )
                })
                .unwrap_or((false, None, false, false, None, false));
        let resolved_link = explicit_link
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .or_else(|| self.link_url_at_position(msg_id, pos))
            .or(webpage_fallback_url);
        // Pure local system cards (vault prompts, plan checklists, compaction dividers) do not open
        // a generic message menu unless the user specifically right-clicked a hyperlink on them.
        if is_system_local_card && resolved_link.is_none() {
            cx.notify();
            return;
        }
        self.reaction_picker_msg_id = None;
        self.hovered_reaction_bar_id = None;
        self.hovered_reaction_bridge_id = None;
        self.quick_strip_msg_id = None;
        self.clear_hover_grace();
        let local_pos = if let Some(b) = self.resolved_stage_bounds() {
            Point::new(pos.x - b.origin.x, pos.y - b.origin.y)
        } else {
            pos
        };
        self.context_menu_reactions_expanded = false;
        self.active_context_menu = Some(MessageContextMenuState {
            message_id: msg_id,
            position: local_pos,
            is_outgoing,
            is_pinned,
            text_snippet,
            link_url: resolved_link,
            is_local_only,
        });
    }

    pub fn handle_context_action(&mut self, action: ContextMenuAction, cx: &mut Context<Self>) {
        match action {
            ContextMenuAction::ToggleExpandReactions => {
                if self.active_context_menu.is_some() {
                    self.context_menu_reactions_expanded = !self.context_menu_reactions_expanded;
                }
                cx.notify();
                return;
            }
            ContextMenuAction::OpenLinkInBuiltinBrowser(url) => {
                self.pending_open_url = Some(url);
                self.pending_open_url_external = false;
                self.pending_open_url_force_builtin = true;
            }
            ContextMenuAction::OpenLinkInSystemBrowser(url) => {
                self.pending_open_url = Some(url);
                self.pending_open_url_external = true;
                self.pending_open_url_force_builtin = false;
            }
            ContextMenuAction::CopyLink(url) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else {
                    let clean = url.trim().to_string();
                    if !clean.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(clean));
                        let msg = crate::i18n::tr_str(
                            &self.lang_id,
                            "已复制链接",
                            "Link copied",
                        )
                        .to_string();
                        self.show_toast_banner(msg, cx);
                    }
                }
            }
            ContextMenuAction::React(msg_id, emoji) => {
                self.toggle_reaction(msg_id, &emoji);
                self.reaction_picker_msg_id = None;
                self.hovered_reaction_bar_id = None;
                self.enqueue_reaction_toggle(msg_id, emoji);
            }
            ContextMenuAction::Reply(msg_id) => {
                if let Some(m) = self.messages.iter().find(|m| m.id == msg_id) {
                    let is_zh = self.lang_id.starts_with("zh");
                    let raw_snippet = match &m.content {
                        MessageContent::Text { text, .. } => text
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .unwrap_or(text.trim())
                            .to_string(),
                        MessageContent::Media { caption, .. }
                        | MessageContent::Album { caption, .. } => caption
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                if is_zh { "附件".to_string() } else { "Attachment".to_string() }
                            }),
                        MessageContent::Voice { .. } => {
                            if is_zh { "语音消息".to_string() } else { "Voice message".to_string() }
                        }
                        MessageContent::VideoNote { .. } => {
                            if is_zh { "视频消息".to_string() } else { "Video message".to_string() }
                        }
                        MessageContent::Poll { question, .. } => question.trim().to_string(),
                        MessageContent::Location { title, .. } => {
                            if !title.trim().is_empty() {
                                title.trim().to_string()
                            } else if is_zh {
                                "位置".to_string()
                            } else {
                                "Location".to_string()
                            }
                        }
                        MessageContent::LocalBotAssistCard(_) => {
                            if is_zh { "[安全存储卡片]".to_string() } else { "[Secure Vault Card]".to_string() }
                        }
                        MessageContent::AgentPlanCard(plan) => plan.summary_text(is_zh),
                        MessageContent::ContextCompactionMarker(marker) => {
                            marker.summary_text(is_zh)
                        }
                        MessageContent::Document { file_name, caption, .. } => {
                            caption.clone().unwrap_or_else(|| format!("📄 {file_name}"))
                        }
                        MessageContent::Audio {
                            title,
                            performer,
                            caption,
                            ..
                        } => caption.clone().unwrap_or_else(|| {
                            format!(
                                "🎵 {}",
                                title.as_deref().or(performer.as_deref()).unwrap_or("Audio")
                            )
                        }),
                        MessageContent::Sticker { emoji, .. } => format!("{emoji} Sticker"),
                        MessageContent::Animation { caption, .. } => {
                            caption.clone().unwrap_or_else(|| "GIF".to_string())
                        }
                        MessageContent::Contact { first_name, .. } => format!("👤 {first_name}"),
                        MessageContent::LiveLocation { .. } => {
                            if is_zh { "📍 实时位置".to_string() } else { "📍 Live Location".to_string() }
                        }
                        MessageContent::Venue { title, .. } => format!("📍 {title}"),
                        MessageContent::WebPage { title, url, .. } => {
                            title.clone().unwrap_or_else(|| url.clone())
                        }
                        MessageContent::Dice { emoji, value } => format!("{emoji} ({value})"),
                        MessageContent::Todo(todo) => format!("☑️ {}", todo.title),
                        MessageContent::HtmlWidget { title, .. } => {
                            title.clone().unwrap_or_else(|| "Widget".to_string())
                        }
                        _ => if is_zh { "消息".to_string() } else { "Message".to_string() },
                    };
                    let collapsed: String = raw_snippet
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let snippet = if collapsed.chars().count() > 120 {
                        let truncated: String = collapsed.chars().take(120).collect();
                        format!("{truncated}…")
                    } else if collapsed.is_empty() {
                        if is_zh { "消息".to_string() } else { "Message".to_string() }
                    } else {
                        collapsed
                    };
                    let sender_name = if !m.sender_name.trim().is_empty() {
                        m.sender_name.trim().to_string()
                    } else if m.direction == MessageDirection::Outgoing {
                        if is_zh { "我".to_string() } else { "Me".to_string() }
                    } else if !self.chat_title.trim().is_empty() {
                        self.chat_title.trim().to_string()
                    } else if is_zh {
                        "助手".to_string()
                    } else {
                        "Assistant".to_string()
                    };
                    self.reaction_picker_msg_id = None;
                    self.hovered_reaction_bar_id = None;
                    self.pending_reply = Some(ReplyReference {
                        message_id: msg_id,
                        sender_name,
                        snippet,
                    });
                }
            }
            ContextMenuAction::Edit(msg_id) => {
                if let Some(text) = self.editable_message_text(msg_id) {
                    self.pending_edit_message = Some((msg_id, text));
                }
            }
            ContextMenuAction::TogglePin(msg_id) => {
                if !self
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .is_some_and(MessageItemModel::is_local_only)
                {
                    let will_pin = self.messages.iter().find(|m| m.id == msg_id).map(|m| !m.is_pinned).unwrap_or(true);
                    self.toggle_pin_message(msg_id);
                    self.sync_pinned_tracker();
                    self.pending_pin_toggle = Some((msg_id, will_pin));
                }
            }
            ContextMenuAction::CopySelectedText(msg_id) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else if let Some(t) = self
                    .selected_text_for_message(msg_id)
                    .or_else(|| self.selected_text_for_copy())
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Copied to clipboard").to_string();
                    self.show_toast_banner(msg, cx);
                }
            }
            ContextMenuAction::CopyText(msg_id) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else if let Some(t) = self.copy_message_text(msg_id) {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    let msg = tr_key_or(&self.lang_id, "lng_copied_to_clipboard", "Copied to clipboard").to_string();
                    self.show_toast_banner(msg, cx);
                }
            }
            ContextMenuAction::Forward(msg_id) => {
                if self.no_forwards {
                    let toast = crate::i18n::tr_str(
                        &self.lang_id,
                        "此会话禁止转发和复制内容",
                        "Forwarding and copying are restricted in this chat",
                    )
                    .to_string();
                    self.show_toast_banner(toast, cx);
                } else if !self
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .is_some_and(MessageItemModel::is_local_only)
                {
                    self.pending_forward_message_ids = Some(vec![msg_id]);
                }
            }
            ContextMenuAction::Translate(msg_id) => {
                if let Some(meta) = self.message_meta.get_mut(&msg_id) {
                    meta.show_translation = !meta.show_translation;
                }
                self.pending_translate_message_id = Some(msg_id);
            }
            ContextMenuAction::Select(msg_id) => {
                self.clear_text_selection();
                self.toggle_select_message(msg_id);
            }
            ContextMenuAction::ViewReactionVoters(msg_id) => {
                self.pending_reaction_voters = Some((msg_id, None));
            }
            ContextMenuAction::AddSavedTag(msg_id) => {
                self.pending_saved_tag_action = Some(
                    crate::views::conversation_stage::SavedTagUiAction::PromptAdd(msg_id),
                );
            }
            ContextMenuAction::RemoveSavedTag(msg_id, emoji) => {
                self.pending_saved_tag_action = Some(
                    crate::views::conversation_stage::SavedTagUiAction::Remove { msg_id, emoji },
                );
            }
            ContextMenuAction::Delete(msg_id) => {
                let is_local = self
                    .messages
                    .iter()
                    .find(|m| m.id == msg_id)
                    .is_some_and(MessageItemModel::is_local_only);
                self.delete_message(msg_id);
                self.sync_pinned_tracker();
                if !is_local {
                    self.pending_delete_message_ids = Some(vec![msg_id]);
                }
            }
            ContextMenuAction::CloseMenu => {}
        }
        self.active_context_menu = None;
        self.context_menu_reactions_expanded = false;
        cx.notify();
    }

    pub(crate) fn render_sticky_date_pill(&self, date_lbl: String) -> AnyElement {
        div()
            .absolute()
            .top(px(8.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(12.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(self.palette.service_pill_rgba())
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(self.palette.service_pill_fg))
                    .child(date_lbl),
            )
            .into_any_element()
    }

    pub(crate) fn render_toast_banner_pill(
        &self,
        toast: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("stage-toast-pill")
            .absolute()
            .bottom(px(16.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(14.0))
                    .py(px(6.0))
                    .rounded_full()
                    .bg(rgb(self.palette.tooltip_bg))
                    .text_size(px(12.0))
                    .text_color(rgb(self.palette.tooltip_fg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.dismiss_toast_banner();
                            cx.notify();
                        }),
                    )
                    .child(toast),
            )
            .into_any_element()
    }

    pub(crate) fn render_drag_area_overlay(&self) -> AnyElement {
        let target_files = matches!(self.drag_area.hovered_zone(), Some(DragTargetZone::Document));
        div()
            .absolute()
            .inset(px(16.0))
            .rounded(px(16.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(self.palette.card_bg, 0.90))
            .border_2()
            .border_color(rgb(self.palette.accent))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(self.palette.text_primary))
                    .child(if target_files {
                        tr_key_or(&self.lang_id, "lng_drag_files_here", "Drop files to send uncompressed")
                    } else {
                        tr_key_or(&self.lang_id, "lng_drag_photos_here", "Drop photos or videos to send")
                    }),
            )
            .into_any_element()
    }

    pub(crate) fn render_active_context_menu_overlay(
        &self,
        menu: MessageContextMenuState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_edit = menu.is_outgoing
            && self
                .messages
                .iter()
                .find(|m| m.id == menu.message_id)
                .map(|m| matches!(m.content, MessageContent::Text { .. }))
                .unwrap_or(false);
        let is_translated = self
            .message_meta
            .get(&menu.message_id)
            .map(|m| m.show_translation)
            .unwrap_or(false);
        let has_selected_text = self.selected_text_for_message(menu.message_id).is_some();
        let chosen_emojis: Vec<String> = self
            .messages
            .iter()
            .find(|m| m.id == menu.message_id)
            .map(|m| {
                m.reactions
                    .iter()
                    .filter(|r| r.user_reacted)
                    .map(|r| r.emoji.clone())
                    .collect()
            })
            .unwrap_or_default();
        let target_msg = self.messages.iter().find(|m| m.id == menu.message_id);
        let has_reactions = target_msg.is_some_and(|m| !m.reactions.is_empty());
        let saved_tag_on_msg = if self.is_saved_messages {
            self.saved_tags
                .iter()
                .find(|t| t.message_ids.contains(&(menu.message_id as i64)))
                .map(|t| t.emoji.as_str())
        } else {
            None
        };
        let stage_size = self.resolved_stage_bounds().map(|b| b.size);
        render_message_context_menu_with_link(
            menu.message_id,
            menu.position,
            stage_size,
            menu.is_outgoing,
            menu.is_pinned,
            can_edit,
            is_translated,
            has_selected_text,
            self.context_menu_reactions_expanded,
            &chosen_emojis,
            self.no_forwards,
            has_reactions,
            self.is_saved_messages,
            saved_tag_on_msg,
            menu.link_url.as_deref(),
            menu.is_local_only,
            &self.palette,
            &self.lang_id,
            cx,
            |this, action, cx| this.handle_context_action(action, cx),
        )
    }
}
