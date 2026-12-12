//! Streaming event mirroring, live tool approval resolution, stop/cancel, and seamless
//! main-window handoff (`OpenInFabushi` / `OpenProviderSettings`) for **Fabushi Point and Chat (指向提问)**.

use fabushi_ui_specs::point_and_chat::PointAndChatMode;
use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_proto::message::MessageContent as ProtoMessageContent;

use crate::components::tool_permission_dock::ToolApprovalDecision;
use crate::views::app_shell::shell_actions::peer_avatar_color;
use crate::views::app_shell::shell_point_and_chat_turn::FLAGSHIP_BOT_USERNAME;
use crate::views::app_shell::shell_state::{PointAndChatCapturedRaw, reconcile_stage_message_list};
use crate::views::app_shell::shell_truth::{derive_initials, format_authoritative_timestamp};
use crate::views::chat_sidebar::DialogDeliveryStatus;
use crate::views::point_and_chat::PointPendingApproval;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::stage::cards::models::MediaType;
use crate::views::stage::cards::{
    DeliveryStatus, MessageContent as StageMessageContent, MessageDirection, MessageItemModel,
};

/// Identifies provider/credential/vision-model errors so the popover exposes `Open Provider Settings`.
pub(crate) fn error_indicates_provider_setup(message: &str) -> bool {
    let low = message.to_ascii_lowercase();
    low.contains("provider")
        || low.contains("api key")
        || low.contains("api_key")
        || low.contains("no usable local")
        || low.contains("unauthorized")
        || low.contains("vision")
        || low.contains("模型设置")
        || low.contains("供应商")
        || low.contains("暂无可用")
}

impl AppShell {
    /// Persists the outgoing Point and Chat user prompt (and primary cropped PNG screenshot when
    /// attached) optimistically in `stage`/`sidebar` and durably via FIFO `chat_commit_chain`.
    pub(crate) fn persist_point_and_chat_user_message(
        &mut self,
        chat_id: u64,
        prompt: &str,
        primary_photo_raw: Option<PointAndChatCapturedRaw>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let my_user_id = self.session_sync.user_id.unwrap_or(1);
        let my_name = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Me".to_string());
        let client_nonce = (self.client.next_client_nonce() & (i64::MAX as u64)).max(1);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let now_ts = format_authoritative_timestamp(Some(now_ms));

        let local_file_id = format!("pt-capture-{chat_id}-{client_nonce}");
        let mut stored_local_path: Option<std::path::PathBuf> = None;
        let stage_content = if let Some(ref photo) = primary_photo_raw {
            if let Ok(Some(path)) = self.client.local_store.put_media_cas(
                &local_file_id,
                &photo.target_png,
                Some("image/png"),
            ) {
                crate::views::stage::rich_meta::register_local_media_path(
                    &local_file_id,
                    path.clone(),
                );
                stored_local_path = Some(path.clone());
                StageMessageContent::Media {
                    media_type: MediaType::Photo,
                    url: path.display().to_string(),
                    width: photo.target_width.max(1),
                    height: photo.target_height.max(1),
                    duration_secs: None,
                    file_size_bytes: photo.target_png.len() as u64,
                    caption: Some(prompt.to_string()),
                    is_streaming: false,
                }
            } else {
                StageMessageContent::Text {
                    text: prompt.to_string(),
                    is_edited: false,
                }
            }
        } else {
            StageMessageContent::Text {
                text: prompt.to_string(),
                is_edited: false,
            }
        };

        let model = MessageItemModel {
            id: client_nonce,
            sender_id: my_user_id,
            sender_name: my_name.clone(),
            avatar_initials: derive_initials(&my_name),
            avatar_color: peer_avatar_color(my_user_id),
            direction: MessageDirection::Outgoing,
            timestamp: now_ts.clone(),
            delivery_status: DeliveryStatus::Sending,
            reply_to: None,
            reactions: Vec::new(),
            content: stage_content,
            bot_keyboard: None,
            is_pinned: false,
        };

        self.session_sync
            .pending_outgoing_nonces
            .insert(client_nonce, chat_id);
        self.stage.update(cx, |st, st_cx| {
            st.chat_histories
                .entry(chat_id)
                .or_default()
                .push(model.clone());
            if st.is_viewing_main_chat(chat_id) {
                st.messages.push(model);
                st.row_height_cache.rebuild_prefix_sums(&st.messages);
                st_cx.notify();
            }
        });
        let preview = super::shell_pts_updates::format_sidebar_preview(prompt);
        self.sidebar.update(cx, |sb, sb_cx| {
            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                d.last_message = preview;
                d.timestamp = now_ts;
                d.delivery_status = DialogDeliveryStatus::Sending;
            }
            sb_cx.notify();
        });

        let mut commit_ticket = self.session_sync.enqueue_chat_commit(chat_id);
        let prompt_for_cache = prompt.to_string();
        let prompt_for_net = prompt.to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let send_client = fence.client.clone();
            let tok = fence.token.clone();
            let epoch = fence.client_epoch;
            let sent_res = fence
                .client
                .runtime()
                .spawn(async move {
                    commit_ticket.wait_turn().await;
                    let content = if let Some(photo) = primary_photo_raw {
                        match send_client
                            .upload_media_with_token(
                                &tok,
                                epoch,
                                "point-and-chat.png",
                                "image/png",
                                photo.target_png,
                            )
                            .await
                        {
                            Ok(up) => {
                                if let Some(local_p) = stored_local_path {
                                    crate::views::stage::rich_meta::register_local_media_path(
                                        &up.file_id,
                                        local_p,
                                    );
                                }
                                ProtoMessageContent::Photo {
                                    file_id: up.file_id,
                                    caption: Some(prompt_for_net.clone()),
                                    width: up.width.unwrap_or(photo.target_width),
                                    height: up.height.unwrap_or(photo.target_height),
                                }
                            }
                            Err(_) => ProtoMessageContent::Text {
                                text: prompt_for_net.clone(),
                                entities: Vec::new(),
                            },
                        }
                    } else {
                        ProtoMessageContent::Text {
                            text: prompt_for_net.clone(),
                            entities: Vec::new(),
                        }
                    };
                    let req = RichSendMessageRequest {
                        chat_id: chat_id as i64,
                        text: Some(prompt_for_net),
                        content: Some(content),
                        client_nonce: Some(client_nonce),
                        skip_server_bot_reply: true,
                        ..Default::default()
                    };
                    let res = send_client
                        .send_message_durable_with_token(&tok, epoch, req)
                        .await
                        .ok()
                        .and_then(|r| u64::try_from(r.message_id).ok().filter(|&id| id > 0));
                    drop(commit_ticket);
                    res
                })
                .await
                .ok()
                .flatten();

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.session_sync.pending_outgoing_nonces.remove(&client_nonce);
                if let Some(server_id) = sent_res {
                    shell
                        .session_sync
                        .resolved_outgoing_nonces
                        .insert(client_nonce, server_id);
                    shell.stage.update(cx, |st, st_cx| {
                        let mut changed = false;
                        if st.is_viewing_main_chat(chat_id)
                            && reconcile_stage_message_list(
                                &mut st.messages,
                                client_nonce,
                                server_id,
                                DeliveryStatus::Sent,
                            )
                        {
                            st.remap_message_id(client_nonce, server_id);
                            st.row_height_cache.rebuild_prefix_sums(&st.messages);
                            changed = true;
                        }
                        if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                            let _ = reconcile_stage_message_list(
                                hist,
                                client_nonce,
                                server_id,
                                DeliveryStatus::Sent,
                            );
                        }
                        if changed {
                            st_cx.notify();
                        }
                    });
                    shell.client.local_store.upsert_cached_historical_message(
                        chat_id,
                        gpui_telegram_client::HistoricalMessage {
                            message_id: server_id,
                            sender_id: my_user_id,
                            text: prompt_for_cache,
                            date: Some(now_ms),
                            is_outgoing: Some(true),
                            ..Default::default()
                        },
                    );
                }
            });
        })
        .detach();
    }
    /// Cancels an active streaming Point and Chat turn cleanly.
    pub fn handle_point_and_chat_stop_streaming(&mut self, cx: &mut Context<Self>) {
        let chat_id = self
            .point_and_chat
            .active_turn_mirror
            .as_ref()
            .map(|(cid, _, _)| *cid)
            .or_else(|| {
                self.point_and_chat
                    .pending_bootstrap_turn
                    .as_ref()
                    .map(|(cid, _)| *cid)
            })
            .or(self.point_and_chat.active_chat_id);
        self.point_and_chat.pending_bootstrap_turn = None;
        if let Some(cid) = chat_id {
            let _ = self.stop_active_local_turn_in_thread(cid, None, cx);
            self.mirror_point_and_chat_turn_cancelled(cid);
        } else {
            self.finish_point_stream_ui_state(None);
        }
    }

    /// Resolves an inline tool approval card inside the floating popover via the real
    /// `LiveToolApprovalGate` / `decide_local_tool_approval` pipeline.
    pub fn handle_point_and_chat_resolve_approval(
        &mut self,
        approval_id: String,
        approved: bool,
        cx: &mut Context<Self>,
    ) {
        let decision = if approved {
            ToolApprovalDecision::AllowOnce
        } else {
            ToolApprovalDecision::Deny
        };
        let _ = self.decide_local_tool_approval(&approval_id, decision, None, cx);
        self.mirror_point_and_chat_approval_resolved(&approval_id);
    }

    fn reset_point_and_chat_ephemeral_ui_state(&mut self) {
        self.point_and_chat.clear_turn_tracking();
        self.point_and_chat.machine.reset();

        let mut guard = self.point_and_chat.shared.write();
        guard.mode = PointAndChatMode::Idle;
        guard.hovered = None;
        guard.hierarchy_depth = 0;
        guard.attachments.clear();
        guard.turns.clear();
        guard.active_progress_label = None;
        guard.pending_approval = None;
        guard.pinned = false;
        guard.error_message = None;
        guard.error_needs_provider_settings = false;
        guard.notify_changed();
    }

    /// Closes the floating popover, resets ephemeral overlay state, activates the main Fabushi
    /// window, and focuses the exact Bot DM chat where the full conversation persists.
    pub fn handle_point_and_chat_open_in_fabushi(&mut self, cx: &mut Context<Self>) {
        let target_chat_id = self.point_and_chat.active_chat_id;
        let selected_bot = self.point_and_chat.shared.read().selected_bot().cloned();
        self.close_point_overlays(cx);
        self.close_point_popover_window_only(cx);
        self.reset_point_and_chat_ephemeral_ui_state();

        cx.activate(true);
        self.active_panel = ActiveWorkspacePanel::Chats;
        if let Some(cid) = target_chat_id.filter(|&id| id > 0) {
            let title_hint = selected_bot.as_ref().map(|b| b.display_name.clone());
            self.open_or_select_chat(cid, title_hint, true, cx);
        } else if let Some(bot) = selected_bot {
            let uname = if bot.username.trim().is_empty() {
                FLAGSHIP_BOT_USERNAME.to_string()
            } else {
                bot.username
            };
            self.open_bot_chat_by_username(&uname, cx);
        }
        cx.notify();
    }

    /// Closes the popover, activates main Fabushi window, and opens AI Provider Settings.
    pub fn handle_point_and_chat_open_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.close_point_overlays(cx);
        self.close_point_popover_window_only(cx);
        cx.activate(true);
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
        cx.notify();
    }

    /// Handles explicit dismissal of the floating popover window (preserving Bot DM history).
    pub fn handle_point_and_chat_dismiss_popover(&mut self, cx: &mut Context<Self>) {
        if self.point_and_chat.popover_window.is_none()
            || matches!(
                self.point_and_chat.machine.mode(),
                PointAndChatMode::Pointing
                    | PointAndChatMode::DragSelecting
                    | PointAndChatMode::Capturing
            )
        {
            return;
        }
        self.close_point_overlays(cx);
        self.close_point_popover_window_only(cx);
        self.reset_point_and_chat_ephemeral_ui_state();
    }

    fn matches_point_turn(&self, chat_id: u64, turn_seq: u64) -> Option<String> {
        let (cid, seq, item_id) = self.point_and_chat.active_turn_mirror.as_ref()?;
        (*cid == chat_id && *seq == turn_seq).then(|| item_id.clone())
    }

    pub(crate) fn mirror_point_and_chat_progress(
        &mut self,
        chat_id: u64,
        turn_seq: u64,
        label: Option<String>,
    ) {
        if self.matches_point_turn(chat_id, turn_seq).is_none() {
            return;
        }
        let mut guard = self.point_and_chat.shared.write();
        guard.active_progress_label = label;
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_progress_unsequenced(
        &mut self,
        chat_id: u64,
        label: Option<String>,
    ) {
        let matches_pending = self
            .point_and_chat
            .pending_bootstrap_turn
            .as_ref()
            .is_some_and(|(cid, _)| *cid == chat_id);
        let matches_active = self
            .point_and_chat
            .active_turn_mirror
            .as_ref()
            .is_some_and(|(cid, _, _)| *cid == chat_id);
        if !matches_pending && !matches_active {
            return;
        }
        let mut guard = self.point_and_chat.shared.write();
        guard.active_progress_label = label;
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_text_delta(
        &mut self,
        chat_id: u64,
        turn_seq: u64,
        text: &str,
    ) {
        let Some(item_id) = self.matches_point_turn(chat_id, turn_seq) else {
            return;
        };
        let mut guard = self.point_and_chat.shared.write();
        if let Some(item) = guard.turns.iter_mut().rev().find(|t| t.id == item_id) {
            item.text = text.to_string();
            item.is_streaming = true;
        }
        guard.mode = PointAndChatMode::Streaming;
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_approval_required(
        &mut self,
        chat_id: u64,
        approval_id: &str,
        tool_name: &str,
        summary: &str,
        risk_level: &str,
    ) {
        let matches_turn = self
            .point_and_chat
            .active_turn_mirror
            .as_ref()
            .is_some_and(|(cid, _, _)| *cid == chat_id);
        if !matches_turn {
            return;
        }
        self.point_and_chat.machine.set_pending_approval(true);
        let mut guard = self.point_and_chat.shared.write();
        guard.pending_approval = Some(PointPendingApproval {
            approval_id: approval_id.to_string(),
            tool_name: tool_name.to_string(),
            summary: summary.to_string(),
            risk_level: risk_level.to_string(),
        });
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_approval_resolved(&mut self, approval_id: &str) {
        let cleared = {
            let mut guard = self.point_and_chat.shared.write();
            if guard
                .pending_approval
                .as_ref()
                .is_some_and(|p| p.approval_id == approval_id)
            {
                guard.pending_approval = None;
                guard.notify_changed();
                true
            } else {
                false
            }
        };
        if cleared {
            self.point_and_chat.machine.set_pending_approval(false);
        }
    }

    pub(crate) fn mirror_point_and_chat_turn_done(
        &mut self,
        chat_id: u64,
        turn_seq: u64,
        final_text: &str,
    ) {
        let Some(item_id) = self.matches_point_turn(chat_id, turn_seq) else {
            return;
        };
        self.point_and_chat.active_turn_mirror = None;
        self.point_and_chat.machine.set_streaming(false);
        self.point_and_chat.machine.set_pending_approval(false);
        let mut guard = self.point_and_chat.shared.write();
        if let Some(item) = guard.turns.iter_mut().rev().find(|t| t.id == item_id) {
            if !final_text.trim().is_empty() {
                item.text = final_text.to_string();
            }
            item.is_streaming = false;
        }
        guard.active_progress_label = None;
        guard.pending_approval = None;
        if guard.mode == PointAndChatMode::Streaming {
            guard.mode = PointAndChatMode::Composing;
        }
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_turn_error(
        &mut self,
        chat_id: u64,
        turn_seq: Option<u64>,
        message: &str,
        force_provider_settings: bool,
    ) {
        let item_id_opt = match turn_seq {
            Some(seq) => match self.matches_point_turn(chat_id, seq) {
                Some(id) => Some(id),
                None => return,
            },
            None => {
                if chat_id == 0 {
                    self.point_and_chat
                        .shared
                        .read()
                        .turns
                        .iter()
                        .rev()
                        .find(|t| !t.is_user && t.is_streaming)
                        .map(|t| t.id.clone())
                } else {
                    self.point_and_chat
                        .active_turn_mirror
                        .as_ref()
                        .filter(|(cid, _, _)| *cid == chat_id)
                        .map(|(_, _, id)| id.clone())
                        .or_else(|| {
                            self.point_and_chat
                                .pending_bootstrap_turn
                                .as_ref()
                                .filter(|(cid, _)| *cid == chat_id)
                                .map(|(_, id)| id.clone())
                        })
                }
            }
        };
        self.point_and_chat.active_turn_mirror = None;
        self.point_and_chat.pending_bootstrap_turn = None;
        self.point_and_chat.machine.set_streaming(false);
        self.point_and_chat.machine.set_pending_approval(false);
        self.point_and_chat.machine.set_error(message.to_string());

        let needs_provider = force_provider_settings || error_indicates_provider_setup(message);
        let mut guard = self.point_and_chat.shared.write();
        if let Some(item_id) = item_id_opt {
            if let Some(pos) = guard.turns.iter().rposition(|t| t.id == item_id) {
                if guard.turns[pos].text.trim().is_empty() {
                    guard.turns.remove(pos);
                } else {
                    guard.turns[pos].is_streaming = false;
                }
            }
        }
        guard.mode = PointAndChatMode::Error;
        guard.error_message = Some(message.to_string());
        guard.error_needs_provider_settings = needs_provider;
        guard.active_progress_label = None;
        guard.pending_approval = None;
        guard.notify_changed();
    }

    pub(crate) fn mirror_point_and_chat_turn_stopped(&mut self, chat_id: u64, turn_seq: u64) {
        let Some(item_id) = self.matches_point_turn(chat_id, turn_seq) else {
            return;
        };
        self.point_and_chat.active_turn_mirror = None;
        self.finish_point_stream_ui_state(Some(item_id));
    }

    pub(crate) fn mirror_point_and_chat_turn_cancelled(&mut self, chat_id: u64) {
        let matched = self
            .point_and_chat
            .active_turn_mirror
            .as_ref()
            .filter(|(cid, _, _)| *cid == chat_id)
            .map(|(_, _, id)| id.clone())
            .or_else(|| {
                self.point_and_chat
                    .pending_bootstrap_turn
                    .as_ref()
                    .filter(|(cid, _)| *cid == chat_id)
                    .map(|(_, id)| id.clone())
            });
        if matched.is_none() {
            return;
        }
        self.point_and_chat.active_turn_mirror = None;
        self.point_and_chat.pending_bootstrap_turn = None;
        self.finish_point_stream_ui_state(matched);
    }

    fn finish_point_stream_ui_state(&mut self, item_id_opt: Option<String>) {
        self.point_and_chat.machine.set_streaming(false);
        self.point_and_chat.machine.set_pending_approval(false);
        let mut guard = self.point_and_chat.shared.write();
        if let Some(item_id) = item_id_opt {
            if let Some(pos) = guard.turns.iter().rposition(|t| t.id == item_id) {
                if guard.turns[pos].text.trim().is_empty() {
                    guard.turns.remove(pos);
                } else {
                    guard.turns[pos].is_streaming = false;
                }
            }
        } else {
            for t in &mut guard.turns {
                t.is_streaming = false;
            }
        }
        guard.active_progress_label = None;
        guard.pending_approval = None;
        if guard.mode == PointAndChatMode::Streaming {
            guard.mode = PointAndChatMode::Composing;
        }
        guard.notify_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_error_classifier_detects_missing_provider_messages() {
        assert!(error_indicates_provider_setup("No local AI provider is configured"));
        assert!(error_indicates_provider_setup("本机暂无可用 AI 模型，请打开供应商设置"));
        assert!(!error_indicates_provider_setup("Timed out capturing display 0"));
    }
}
