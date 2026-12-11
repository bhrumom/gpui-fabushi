use std::path::PathBuf;

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_proto::contracts::chats::CreateChatRequest;
use gpui_telegram_proto::message::MessageContent as ProtoMessageContent;

use crate::i18n::tr_str;
use crate::views::app_shell::peer_avatar_color;
use crate::views::app_shell::shell_actions::resolve_active_target_chat_id;
use crate::views::app_shell::shell_truth::{
    ComposeSendDecision, derive_initials, evaluate_compose_send_decision,
    try_consume_composer_for_send,
};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::chat_sidebar::{
    ComposeCreationError, ComposeRecipientChip, DialogDeliveryStatus, DialogItemModel,
    PendingComposeCreation,
};
use crate::views::composer::voice_gesture::VoiceGestureState;
use crate::views::shell::AppShell;

impl AppShell {
    /// Routes a message submitted from the bottom composer while Apple/Grok compose mode is active.
    /// Guarantees zero leakage into any previously selected chat:
    /// - 0 recipients -> restores draft safely & emits toast
    /// - 1 recipient  -> opens/creates 1:1 DM and dispatches the message there
    /// - 2+ recipients -> mounts transient `"创建中…"` stand-in, creates group atomically,
    ///   selects the real group, and dispatches the opening message (triggering server bot routing).
    pub(crate) fn dispatch_compose_submitted_message(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if !self.is_authenticated || self.session_sync.session_token.is_none() {
            self.composer.update(cx, |c, ccx| {
                if c.text().trim().is_empty() {
                    c.set_text(trimmed);
                }
                ccx.notify();
            });
            self.open_login_modal(
                Some(tr_str(lang, "登录后即可发送云端消息", "Sign in to send messages").to_string()),
                Some(
                    tr_str(
                        lang,
                        "输入内容已保留，登录 Fabushi 后即可继续发送",
                        "Your draft is preserved — sign in to Fabushi to continue",
                    )
                    .to_string(),
                ),
                cx,
            );
            return;
        }

        let decision = {
            let sb = self.sidebar.read(cx);
            evaluate_compose_send_decision(sb, None)
        };

        match decision {
            ComposeSendDecision::BlockedEmptyRecipients => {
                self.composer.update(cx, |c, ccx| {
                    if c.text().trim().is_empty() {
                        c.set_text(trimmed);
                    }
                    c.is_input_focused = false;
                    ccx.notify();
                });
                self.sidebar.update(cx, |sb, scx| {
                    sb.compose_draft.menu_open = true;
                    sb.compose_title_focused = false;
                    scx.notify();
                });
                self.show_non_chat_toast(
                    tr_str(
                        lang,
                        "请先选择至少一位联系人或 AI Bot",
                        "Please select at least one contact or AI Bot first",
                    ),
                    2600,
                    cx,
                );
                self.sync_compose_state_to_composer(true, cx);
            }
            ComposeSendDecision::BlockedPendingCreation => {
                self.composer.update(cx, |c, ccx| {
                    if c.text().trim().is_empty() {
                        c.set_text(trimmed);
                    }
                    ccx.notify();
                });
                self.show_non_chat_toast(
                    tr_str(
                        lang,
                        "正在创建群聊，请稍候…",
                        "Creating group, please wait…",
                    ),
                    2200,
                    cx,
                );
            }
            ComposeSendDecision::DirectMessage { recipient } => {
                self.dispatch_compose_single_dm_send(recipient, trimmed, cx);
            }
            ComposeSendDecision::CreateGroup {
                title,
                recipients,
                member_ids,
                member_usernames,
            } => {
                self.dispatch_compose_group_creation_and_send(
                    title,
                    recipients,
                    member_ids,
                    member_usernames,
                    trimmed,
                    cx,
                );
            }
        }
    }

    fn mark_compose_bot_chat_started(
        &mut self,
        chat_id: u64,
        recipient: &ComposeRecipientChip,
        cx: &mut Context<Self>,
    ) {
        if !recipient.is_bot && !self.is_chat_bot(chat_id, cx) {
            return;
        }
        self.miniapps.pending_prestart_bot = None;
        let mut keys: Vec<String> = Vec::new();
        if let Some(ref un) = recipient.username {
            let clean = un.trim().trim_start_matches('@').to_ascii_lowercase();
            if !clean.is_empty() {
                keys.push(clean);
            }
        }
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if let Some(un) = rc.peer_username.as_deref().or(rc.username.as_deref()) {
                let clean = un.trim().trim_start_matches('@').to_ascii_lowercase();
                if !clean.is_empty() && !keys.contains(&clean) {
                    keys.push(clean);
                }
            }
        }
        for key in keys {
            if let Some(prof) = self.miniapps.bot_profiles_cache.get_mut(&key) {
                prof.has_started_chat = true;
                prof.existing_chat_id = Some(chat_id as i64);
            }
        }
        if recipient.user_id > 0 {
            for prof in self.miniapps.bot_profiles_cache.values_mut() {
                if prof.bot.bot_user_id == recipient.user_id as i64 {
                    prof.has_started_chat = true;
                    prof.existing_chat_id = Some(chat_id as i64);
                }
            }
        }
        self.stage.update(cx, |st, st_cx| {
            st.pending_bot_start = false;
            st.show_bot_start_bar = false;
            st_cx.notify();
        });
    }

    fn dispatch_compose_single_dm_send(
        &mut self,
        recipient: ComposeRecipientChip,
        initial_message: String,
        cx: &mut Context<Self>,
    ) {
        let existing_chat = recipient
            .chat_id
            .or_else(|| self.resolve_existing_dm_chat_id_for_user(recipient.user_id, cx));
        let has_local_dialog = existing_chat
            .is_some_and(|cid| self.sidebar.read(cx).dialogs.iter().any(|d| d.id == cid));

        if let Some(cid) = existing_chat.filter(|_| has_local_dialog) {
            self.sidebar.update(cx, |sb, scx| {
                sb.exit_compose_mode();
                sb.select_dialog_from_user(cid);
                scx.notify();
            });
            self.mark_compose_bot_chat_started(cid, &recipient, cx);
            self.sync_selected_chat_inspector_and_stage(cid, cx);
            self.finish_compose_isolation_for_switched_chat(cid, cx);
            self.mark_compose_bot_chat_started(cid, &recipient, cx);
            let focus_composer = self.can_focus_chat_composer(cx);
            self.composer.update(cx, |c, ccx| {
                c.clear();
                c.is_input_focused = focus_composer;
                ccx.notify();
            });
            self.append_outgoing_text(initial_message, cx);
            cx.notify();
            return;
        }

        let seq = self.client.next_client_nonce();
        let client_nonce = format!("dm-{}-{}", chrono::Utc::now().timestamp_millis(), seq);
        let title = recipient.display_name.clone();
        let compose_epoch = self.sidebar.update(cx, |sb, scx| {
            sb.compose_draft.menu_open = false;
            sb.compose_draft.creation_error = None;
            sb.compose_draft.pending_creation = Some(PendingComposeCreation {
                title: title.clone(),
                recipients: vec![recipient.clone()],
                initial_message: initial_message.clone(),
                client_nonce: client_nonce.clone(),
            });
            let epoch = sb.compose_draft.compose_epoch;
            scx.notify();
            epoch
        });
        self.composer.update(cx, |c, ccx| {
            c.clear();
            ccx.notify();
        });
        self.sync_compose_state_to_composer(true, cx);

        let req = CreateChatRequest {
            title: title.clone(),
            chat_type: Some(serde_json::json!(if recipient.is_bot { 4 } else { 0 })),
            peer_user_id: (recipient.user_id > 0).then_some(recipient.user_id),
            member_usernames: if recipient.user_id == 0 {
                recipient.username.clone().into_iter().collect()
            } else {
                Vec::new()
            },
            client_nonce: Some(client_nonce.clone()),
            ..Default::default()
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let (matches_pending, plus_open, epoch_matches) = {
                    let sb = shell.sidebar.read(cx);
                    (
                        sb.compose_draft
                            .pending_creation
                            .as_ref()
                            .is_some_and(|p| p.client_nonce == client_nonce),
                        sb.is_plus_menu_open,
                        sb.compose_draft.compose_epoch == compose_epoch,
                    )
                };
                if !matches_pending || !plus_open || !epoch_matches {
                    if matches_pending {
                        shell.sidebar.update(cx, |sb, scx| {
                            if sb
                                .compose_draft
                                .pending_creation
                                .as_ref()
                                .is_some_and(|p| p.client_nonce == client_nonce)
                            {
                                sb.compose_draft.pending_creation = None;
                                scx.notify();
                            }
                        });
                    }
                    if res.is_ok() {
                        shell.refresh_chats(cx);
                    }
                    return;
                }
                match res {
                    Ok(created) => {
                        let cid = created.chat_id.max(0) as u64;
                        let final_title = if created.title.trim().is_empty() {
                            title.clone()
                        } else {
                            created.title.clone()
                        };
                        let now_label =
                            tr_str(shell.active_lang_id(), "刚刚", "Just now").to_string();
                        shell.sidebar.update(cx, |sb, scx| {
                            sb.compose_draft.pending_creation = None;
                            sb.exit_compose_mode();
                            if !sb.dialogs.iter().any(|d| d.id == cid) {
                                sb.dialogs.insert(
                                    0,
                                    DialogItemModel {
                                        id: cid,
                                        peer_name: final_title.clone(),
                                        avatar_initials: if recipient.initials.is_empty() {
                                            derive_initials(&final_title)
                                        } else {
                                            recipient.initials.clone()
                                        },
                                        avatar_color: recipient.avatar_color,
                                        last_message: String::new(),
                                        timestamp: now_label,
                                        unread_count: 0,
                                        is_muted: false,
                                        is_pinned: false,
                                        is_online: true,
                                        typing_indicator: None,
                                        delivery_status: DialogDeliveryStatus::Read,
                                        folder: if recipient.is_bot {
                                            "Bots".to_string()
                                        } else {
                                            "All".to_string()
                                        },
                                    },
                                );
                                if recipient.is_bot {
                                    sb.bot_ids.insert(cid);
                                }
                                sb.recompute_folder_badges();
                            }
                            sb.select_dialog_from_user(cid);
                            scx.notify();
                        });
                        if recipient.user_id > 0 {
                            shell
                                .session_sync
                                .chat_peer_user_ids
                                .insert(cid, recipient.user_id);
                        }
                        shell.mark_compose_bot_chat_started(cid, &recipient, cx);
                        shell.sync_selected_chat_inspector_and_stage(cid, cx);
                        shell.finish_compose_isolation_for_switched_chat(cid, cx);
                        shell.mark_compose_bot_chat_started(cid, &recipient, cx);
                        let focus_composer = shell.can_focus_chat_composer(cx);
                        shell.composer.update(cx, |c, ccx| {
                            c.clear();
                            c.is_input_focused = focus_composer;
                            ccx.notify();
                        });
                        shell.append_outgoing_text(initial_message, cx);
                        shell.refresh_chats(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        let err_msg = format!(
                            "{}: {}",
                            tr_str(
                                shell.active_lang_id(),
                                "创建对话失败",
                                "Failed to start chat"
                            ),
                            err
                        );
                        shell.sidebar.update(cx, |sb, scx| {
                            sb.compose_draft.pending_creation = None;
                            sb.is_plus_menu_open = true;
                            if sb.compose_draft.selected_recipients.is_empty() {
                                sb.compose_draft.selected_recipients = vec![recipient.clone()];
                            }
                            sb.compose_draft.creation_error = Some(ComposeCreationError {
                                message: err_msg.clone(),
                                failed_draft: initial_message.clone(),
                                recipients: vec![recipient.clone()],
                                title: title.clone(),
                            });
                            scx.notify();
                        });
                        shell.composer.update(cx, |c, ccx| {
                            if c.text().trim().is_empty() {
                                c.set_text(initial_message);
                            }
                            ccx.notify();
                        });
                        shell.sync_compose_state_to_composer(true, cx);
                        shell.show_non_chat_toast(err_msg, 3400, cx);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn dispatch_compose_group_creation_and_send(
        &mut self,
        title: String,
        recipients: Vec<ComposeRecipientChip>,
        member_ids: Vec<u64>,
        member_usernames: Vec<String>,
        initial_message: String,
        cx: &mut Context<Self>,
    ) {
        let seq = self.client.next_client_nonce();
        let client_nonce = format!("grp-{}-{}", chrono::Utc::now().timestamp_millis(), seq);

        // Mount transient `"创建中…"` sidebar stand-in only after submit commit.
        let compose_epoch = self.sidebar.update(cx, |sb, scx| {
            sb.compose_draft.menu_open = false;
            sb.compose_draft.creation_error = None;
            sb.compose_draft.pending_creation = Some(PendingComposeCreation {
                title: title.clone(),
                recipients: recipients.clone(),
                initial_message: initial_message.clone(),
                client_nonce: client_nonce.clone(),
            });
            let epoch = sb.compose_draft.compose_epoch;
            scx.notify();
            epoch
        });
        self.composer.update(cx, |c, ccx| {
            c.clear();
            ccx.notify();
        });
        self.sync_compose_state_to_composer(true, cx);

        let req = CreateChatRequest {
            title: title.clone(),
            chat_type: Some(serde_json::json!(1)),
            member_ids,
            member_usernames,
            client_nonce: Some(client_nonce.clone()),
            ..Default::default()
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let (matches_pending, plus_open, epoch_matches) = {
                    let sb = shell.sidebar.read(cx);
                    (
                        sb.compose_draft
                            .pending_creation
                            .as_ref()
                            .is_some_and(|p| p.client_nonce == client_nonce),
                        sb.is_plus_menu_open,
                        sb.compose_draft.compose_epoch == compose_epoch,
                    )
                };
                if !matches_pending || !plus_open || !epoch_matches {
                    if matches_pending {
                        shell.sidebar.update(cx, |sb, scx| {
                            if sb
                                .compose_draft
                                .pending_creation
                                .as_ref()
                                .is_some_and(|p| p.client_nonce == client_nonce)
                            {
                                sb.compose_draft.pending_creation = None;
                                scx.notify();
                            }
                        });
                    }
                    if res.is_ok() {
                        shell.refresh_chats(cx);
                    }
                    return;
                }
                match res {
                    Ok(created) => {
                        let cid = created.chat_id.max(0) as u64;
                        let final_title = if created.title.trim().is_empty() {
                            title.clone()
                        } else {
                            created.title.clone()
                        };
                        let now_label =
                            tr_str(shell.active_lang_id(), "刚刚", "Just now").to_string();
                        shell.sidebar.update(cx, |sb, scx| {
                            sb.compose_draft.pending_creation = None;
                            sb.exit_compose_mode();
                            if !sb.dialogs.iter().any(|d| d.id == cid) {
                                sb.dialogs.insert(
                                    0,
                                    DialogItemModel {
                                        id: cid,
                                        peer_name: final_title.clone(),
                                        avatar_initials: derive_initials(&final_title),
                                        avatar_color: peer_avatar_color(cid),
                                        last_message: String::new(),
                                        timestamp: now_label,
                                        unread_count: 0,
                                        is_muted: false,
                                        is_pinned: false,
                                        is_online: true,
                                        typing_indicator: None,
                                        delivery_status: DialogDeliveryStatus::Read,
                                        folder: "Groups".to_string(),
                                    },
                                );
                            }
                            sb.group_chat_ids.insert(cid);
                            sb.recompute_folder_badges();
                            sb.select_dialog_from_user(cid);
                            scx.notify();
                        });
                        shell.sync_selected_chat_inspector_and_stage(cid, cx);
                        shell.finish_compose_isolation_for_switched_chat(cid, cx);
                        let focus_composer = shell.can_focus_chat_composer(cx);
                        shell.composer.update(cx, |c, ccx| {
                            c.clear();
                            c.is_input_focused = focus_composer;
                            ccx.notify();
                        });
                        // Immediately dispatch the user's opening message into the newly created group
                        // so server-side multi-bot routing wakes any included AI Bots.
                        shell.append_outgoing_text(initial_message, cx);
                        shell.refresh_chats(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        let err_msg = format!(
                            "{}: {}",
                            tr_str(
                                shell.active_lang_id(),
                                "创建群组失败",
                                "Failed to create group"
                            ),
                            err
                        );
                        shell.sidebar.update(cx, |sb, scx| {
                            sb.compose_draft.pending_creation = None;
                            sb.is_plus_menu_open = true;
                            sb.compose_draft.is_group_mode = true;
                            if sb.compose_draft.selected_recipients.is_empty() {
                                sb.compose_draft.selected_recipients = recipients.clone();
                            }
                            sb.compose_draft.creation_error = Some(ComposeCreationError {
                                message: err_msg.clone(),
                                failed_draft: initial_message.clone(),
                                recipients: recipients.clone(),
                                title: title.clone(),
                            });
                            scx.notify();
                        });
                        shell.composer.update(cx, |c, ccx| {
                            if c.text().trim().is_empty() {
                                c.set_text(initial_message);
                            }
                            ccx.notify();
                        });
                        shell.sync_compose_state_to_composer(true, cx);
                        shell.show_non_chat_toast(err_msg, 3600, cx);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Retries a failed group/DM creation directly from the inline `izn` error recovery banner.
    pub(crate) fn retry_compose_group_creation(&mut self, cx: &mut Context<Self>) {
        let Some(err) = self.sidebar.update(cx, |sb, scx| {
            let e = sb.compose_draft.creation_error.take();
            if let Some(ref info) = e {
                if sb.compose_draft.selected_recipients.is_empty() {
                    sb.compose_draft.selected_recipients = info.recipients.clone();
                }
            }
            scx.notify();
            e
        }) else {
            return;
        };
        let current_composer_text = self.composer.read(cx).text().trim().to_string();
        let retry_text = if !current_composer_text.is_empty() {
            current_composer_text
        } else {
            err.failed_draft
        };
        if retry_text.trim().is_empty() {
            let lang = self.active_lang_id();
            self.show_non_chat_toast(
                tr_str(lang, "请输入首条消息后重试", "Enter a message to retry"),
                2400,
                cx,
            );
            self.set_composer_focused(true, cx);
            return;
        }
        self.dispatch_compose_submitted_message(retry_text, cx);
    }

    pub fn send_rich_text_options(
        &mut self,
        text: String,
        silent: bool,
        scheduled_at_ms: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        if self.theme_state.palette.is_apple_style() && self.sidebar.read(cx).is_plus_menu_open {
            self.dispatch_compose_submitted_message(text, cx);
            return;
        }
        if self.try_handle_local_vault_command(&text, cx) {
            return;
        }
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some(chat_id) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) else {
            return;
        };
        let send_as_peer_id = self
            .session_sync
            .send_as_peers
            .chosen(chat_id)
            .or_else(|| self.composer.read(cx).selected_send_as_peer_id);
        let mut reply_tuple: Option<(u64, String)> = None;
        self.composer.update(cx, |c, c_cx| {
            if let Some((rid, _sender, snippet)) = c.replying_to.take() {
                reply_tuple = Some((rid, snippet));
                c_cx.notify();
            }
        });
        self.stage.update(cx, |st, st_cx| {
            if let Some(pending) = st.pending_reply.take() {
                if reply_tuple.is_none() {
                    reply_tuple = Some((pending.message_id, pending.snippet));
                }
                st_cx.notify();
            }
        });
        let reply_to = reply_tuple
            .as_ref()
            .and_then(|(rid, _)| i64::try_from(*rid).ok())
            .filter(|&id| id > 0);
        let quote_text = reply_tuple
            .as_ref()
            .map(|(_, s)| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if self.try_dispatch_encrypted_rich_text(
            chat_id,
            trimmed.clone(),
            silent,
            scheduled_at_ms,
            reply_to,
            cx,
        ) {
            return;
        }
        let (wire_text, proto_entities) =
            crate::views::stage::entities::parse_composer_markup_to_entities(&trimmed);
        let local_bot_target = if scheduled_at_ms.is_none()
            && (self.can_run_local_fabushi_turn(cx) || self.is_local_fabushi_bootstrap_pending(cx))
        {
            self.resolve_fabushi_bot_target(chat_id, cx)
        } else {
            None
        };
        let run_local_group = local_bot_target.is_none()
            && scheduled_at_ms.is_none()
            && self.is_group_chat_by_id(chat_id, cx)
            && self.should_run_local_group_orchestration(chat_id, cx);
        let skip_server_bot_reply = self.should_skip_server_bot_reply(chat_id, cx)
            || local_bot_target.is_some()
            || run_local_group;
        let target_thread_id = if scheduled_at_ms.is_none() {
            self.resolve_or_materialize_target_side_chat(chat_id, Some(&wire_text), cx)
        } else {
            None
        };
        let bot_prompt = if let Some((rid, ref snippet)) = reply_tuple {
            let s = snippet.trim();
            if !s.is_empty() {
                format!("[Replying to message #{rid}: \"{s}\"]\n{trimmed}")
            } else {
                trimmed.clone()
            }
        } else {
            trimmed.clone()
        };
        let client_nonce = self.client.next_client_nonce();
        let rich_entities: Vec<_> = proto_entities
            .iter()
            .map(crate::views::stage::entities::proto_entity_to_rich)
            .collect();
        if let Some(ref tid) = target_thread_id {
            let my_user_id = self.session_sync.user_id.unwrap_or(1);
            let my_name = self
                .session_sync
                .username
                .clone()
                .unwrap_or_else(|| "Me".to_string());
            let now_ms = chrono::Utc::now().timestamp_millis();
            let now_ts =
                crate::views::app_shell::shell_truth::format_authoritative_timestamp(Some(now_ms));
            let mut rich_meta = crate::views::stage::rich_meta::MessageRichMeta::default();
            rich_meta.timestamp_unix = now_ms / 1000;
            if !rich_entities.is_empty() {
                rich_meta.entities = rich_entities;
            }
            let reply_ref = reply_tuple.as_ref().map(|(rid, snippet)| {
                crate::views::stage::cards::ReplyReference {
                    message_id: *rid,
                    sender_name: String::new(),
                    snippet: snippet.clone(),
                }
            });
            if let Some(target) = local_bot_target {
                let model = crate::views::stage::cards::MessageItemModel {
                    id: client_nonce,
                    sender_id: my_user_id,
                    sender_name: my_name.clone(),
                    avatar_initials: derive_initials(&my_name),
                    avatar_color: peer_avatar_color(my_user_id),
                    direction: crate::views::stage::cards::MessageDirection::Outgoing,
                    timestamp: now_ts,
                    delivery_status: crate::views::stage::cards::DeliveryStatus::Sent,
                    reply_to: reply_ref,
                    reactions: Vec::new(),
                    content: crate::views::stage::cards::MessageContent::Text {
                        text: wire_text,
                        is_edited: false,
                    },
                    bot_keyboard: None,
                    is_pinned: false,
                };
                self.append_and_persist_side_chat_message(chat_id, tid, model, Some(rich_meta), cx);
                self.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                    chat_id,
                    Some(tid.clone()),
                    target,
                    None,
                    bot_prompt,
                    Vec::new(),
                    Vec::new(),
                    cx,
                );
                cx.notify();
                return;
            }
            let model = crate::views::stage::cards::MessageItemModel {
                id: client_nonce,
                sender_id: my_user_id,
                sender_name: my_name.clone(),
                avatar_initials: derive_initials(&my_name),
                avatar_color: peer_avatar_color(my_user_id),
                direction: crate::views::stage::cards::MessageDirection::Outgoing,
                timestamp: now_ts,
                delivery_status: crate::views::stage::cards::DeliveryStatus::Sending,
                reply_to: reply_ref,
                reactions: Vec::new(),
                content: crate::views::stage::cards::MessageContent::Text {
                    text: wire_text.clone(),
                    is_edited: false,
                },
                bot_keyboard: None,
                is_pinned: false,
            };
            self.session_sync
                .pending_side_chat_nonces
                .insert(client_nonce, (chat_id, tid.clone()));
            self.append_and_persist_side_chat_message(chat_id, tid, model, Some(rich_meta), cx);
        }
        let trimmed_for_group = wire_text.clone();
        let active_topic_id = self.active_topic_id_for_chat(chat_id);
        let comment_target = self
            .stage
            .read(cx)
            .active_comments_thread
            .as_ref()
            .filter(|t| t.channel_chat_id == chat_id && t.discussion_chat_id > 0)
            .map(|t| {
                (
                    t.discussion_chat_id,
                    t.discussion_message_id,
                    t.post_message_id,
                )
            });
        let wire_chat_id = comment_target.map(|(dc, _, _)| dc).unwrap_or(chat_id);
        let wire_reply_to = comment_target
            .and_then(|(_, dm, _)| (dm > 0).then_some(dm as i64))
            .or(reply_to);
        let wire_topic_id = if comment_target.is_some() {
            None
        } else {
            active_topic_id
        };
        let req = RichSendMessageRequest {
            chat_id: wire_chat_id as i64,
            text: Some(wire_text.clone()),
            content: Some(ProtoMessageContent::Text {
                text: wire_text,
                entities: proto_entities.clone(),
            }),
            entities: proto_entities,
            reply_to: wire_reply_to,
            quote_text,
            topic_id: wire_topic_id,
            client_nonce: Some(client_nonce),
            forward_from_chat_id: None,
            forward_from_msg_id: None,
            silent,
            scheduled_at_ms,
            inline_keyboard: None,
            send_as_peer_id,
            skip_server_bot_reply,
            ..Default::default()
        };
        let Some(fence) = self.capture_client_fence() else {
            self.session_sync
                .pending_side_chat_nonces
                .remove(&client_nonce);
            return;
        };
        let composer_cleared = target_thread_id.is_none()
            && self.composer.read(cx).text().trim().is_empty()
            && !self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx);
        let send_draft_gen = if composer_cleared {
            self.session_sync
                .last_draft_text_by_chat
                .insert(chat_id, String::new());
            self.session_sync.draft_debounce_gen =
                self.session_sync.draft_debounce_gen.wrapping_add(1);
            self.sidebar
                .update(cx, |sb, _| sb.set_draft(chat_id, String::new()));
            Some(self.session_sync.begin_in_flight_send_draft(chat_id))
        } else {
            None
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let task_client = fence.client.clone();
            let exp_tok = fence.token.clone();
            let exp_epoch = fence.client_epoch;
            let send_res: Result<Option<u64>, (bool, String)> = fence
                .client
                .runtime()
                .spawn(async move {
                    task_client
                        .send_message_durable_with_token(&exp_tok, exp_epoch, req)
                        .await
                        .map(|resp| u64::try_from(resp.message_id).ok().filter(|&id| id > 0))
                        .map_err(|e| {
                            let is_unauth = matches!(
                                &e,
                                gpui_telegram_client::HttpClientError::Unauthorized(_)
                                    | gpui_telegram_client::HttpClientError::Api {
                                        status: 401,
                                        ..
                                    }
                            );
                            (is_unauth, e.to_string())
                        })
                })
                .await
                .unwrap_or_else(|e| Err((false, format!("send task join error: {e}"))));
            let mut cleared_server_draft = false;
            if composer_cleared && send_res.is_ok() && fence.preflight_ui(&weak, app).await {
                let should_clear_server_draft = weak
                    .read_with(app, |s, _| {
                        fence.is_valid(s)
                            && !s.is_e2ee_chat(chat_id)
                            && send_draft_gen
                                .is_some_and(|g| s.session_sync.is_current_draft_op_gen(chat_id, g))
                            && s.session_sync
                                .last_draft_text_by_chat
                                .get(&chat_id)
                                .is_none_or(|d| d.trim().is_empty())
                    })
                    .unwrap_or(false);
                if should_clear_server_draft {
                    let clear_draft = gpui_telegram_proto::contracts::DraftDto {
                        chat_id: chat_id as i64,
                        text: String::new(),
                        entities: Vec::new(),
                        reply_to_msg_id: None,
                        topic_id: active_topic_id,
                        date_ms: chrono::Utc::now().timestamp_millis(),
                    };
                    let task_client2 = fence.client.clone();
                    let exp_tok2 = fence.token.clone();
                    cleared_server_draft = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            task_client2
                                .save_draft_with_token(
                                    &exp_tok2,
                                    exp_epoch,
                                    chat_id as i64,
                                    &clear_draft,
                                )
                                .await
                                .is_ok()
                        })
                        .await
                        .unwrap_or(false);
                }
            }
            let _ = weak.update(app, |s, cx| {
                if !fence.is_valid(s) {
                    return;
                }
                s.session_sync
                    .pending_side_chat_nonces
                    .remove(&client_nonce);
                let owns_draft = send_draft_gen
                    .is_some_and(|g| s.session_sync.finish_in_flight_send_draft(chat_id, g));
                match send_res {
                    Ok(server_msg_id) => {
                        if owns_draft
                            && s.session_sync
                                .last_draft_text_by_chat
                                .get(&chat_id)
                                .is_none_or(|d| d.trim().is_empty())
                        {
                            s.client.local_store.set_draft(
                                gpui_telegram_core::types::ChatId(chat_id as i64),
                                None,
                            );
                            s.session_sync.last_saved_draft_by_chat.remove(&chat_id);
                            s.sidebar
                                .update(cx, |sb, _| sb.set_draft(chat_id, String::new()));
                        } else if cleared_server_draft
                            && !s.session_sync.has_unmodified_in_flight_send_draft(chat_id)
                            && !s.is_e2ee_chat(chat_id)
                        {
                            s.session_sync.last_saved_draft_by_chat.remove(&chat_id);
                            let cur_text = s
                                .session_sync
                                .last_draft_text_by_chat
                                .get(&chat_id)
                                .cloned()
                                .unwrap_or_default();
                            let dto = (!cur_text.trim().is_empty()).then(|| {
                                gpui_telegram_proto::contracts::DraftDto {
                                    chat_id: chat_id as i64,
                                    text: cur_text,
                                    entities: Vec::new(),
                                    reply_to_msg_id: None,
                                    topic_id: active_topic_id,
                                    date_ms: chrono::Utc::now().timestamp_millis(),
                                }
                            });
                            s.client.local_store.set_draft(
                                gpui_telegram_core::types::ChatId(chat_id as i64),
                                dto,
                            );
                        }
                        if let Some(ref tid) = target_thread_id {
                            if let Some(sid) = server_msg_id {
                                s.stage.update(cx, |st, st_cx| {
                                    st.side_chat_server_msg_owners
                                        .insert((chat_id, sid), tid.clone());
                                    let mut remapped = false;
                                    if st.is_viewing_thread(chat_id, Some(tid))
                                        && super::shell_state::reconcile_stage_message_list(
                                            &mut st.messages,
                                            client_nonce,
                                            sid,
                                            crate::views::stage::cards::DeliveryStatus::Sent,
                                        )
                                    {
                                        st.remap_message_id(client_nonce, sid);
                                        st.row_height_cache.rebuild_prefix_sums(&st.messages);
                                        remapped = true;
                                    }
                                    if let Some(hist) =
                                        st.thread_messages.get_mut(&(chat_id, tid.clone()))
                                    {
                                        if super::shell_state::reconcile_stage_message_list(
                                            hist,
                                            client_nonce,
                                            sid,
                                            crate::views::stage::cards::DeliveryStatus::Sent,
                                        ) && !remapped
                                        {
                                            st.remap_message_id(client_nonce, sid);
                                        }
                                    }
                                    st_cx.notify();
                                });
                            }
                            s.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                        } else if let Some((_, _, post_mid)) = comment_target {
                            s.open_comments_thread(chat_id, post_mid, cx);
                        } else if s.stage.read(cx).active_chat_id == Some(chat_id) {
                            s.load_historical_messages(chat_id, cx);
                        }
                        if let Some(secs) = s
                            .session_sync
                            .chat_details_by_id
                            .get(&wire_chat_id)
                            .map(|d| d.slowmode_seconds)
                            .filter(|&sec| sec > 0)
                        {
                            if !s.inspector.read(cx).viewer_is_admin {
                                s.arm_slowmode_timer(wire_chat_id, secs, cx);
                            }
                        }
                        if let Some(target) = local_bot_target {
                            s.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                                chat_id,
                                target_thread_id,
                                target,
                                None,
                                bot_prompt,
                                Vec::new(),
                                Vec::new(),
                                cx,
                            );
                        } else if run_local_group {
                            s.dispatch_local_group_turn(
                                chat_id,
                                server_msg_id,
                                reply_to,
                                trimmed_for_group,
                                Vec::new(),
                                cx,
                            );
                        }
                    }
                    Err((is_unauthorized, err)) => {
                        if let Some(ref tid) = target_thread_id {
                            s.stage.update(cx, |st, st_cx| {
                                if st.is_viewing_thread(chat_id, Some(tid)) {
                                    if let Some(m) =
                                        st.messages.iter_mut().find(|m| m.id == client_nonce)
                                    {
                                        m.delivery_status =
                                            crate::views::stage::cards::DeliveryStatus::Failed;
                                    }
                                }
                                if let Some(hist) =
                                    st.thread_messages.get_mut(&(chat_id, tid.clone()))
                                {
                                    if let Some(m) =
                                        hist.iter_mut().find(|m| m.id == client_nonce)
                                    {
                                        m.delivery_status =
                                            crate::views::stage::cards::DeliveryStatus::Failed;
                                    }
                                }
                                st_cx.notify();
                            });
                            s.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                        }
                        if let Some(wait_s) =
                            crate::views::boxes::modal_render_admin::parse_slowmode_retry_after_secs(&err)
                        {
                            s.arm_slowmode_timer(wire_chat_id, wait_s, cx);
                        }
                        if owns_draft
                            && s.session_sync
                                .last_draft_text_by_chat
                                .get(&chat_id)
                                .is_none_or(|d| d.trim().is_empty())
                        {
                            let restored_dto = gpui_telegram_proto::contracts::DraftDto {
                                chat_id: chat_id as i64,
                                text: trimmed.clone(),
                                entities: Vec::new(),
                                reply_to_msg_id: None,
                                topic_id: active_topic_id,
                                date_ms: chrono::Utc::now().timestamp_millis(),
                            };
                            s.session_sync
                                .last_draft_text_by_chat
                                .insert(chat_id, trimmed.clone());
                            s.sidebar.update(cx, |sb, sb_cx| {
                                sb.set_draft(chat_id, trimmed.clone());
                                sb_cx.notify();
                            });
                            let is_e2ee_chat = s.is_e2ee_chat(chat_id);
                            if !is_e2ee_chat {
                                s.client.local_store.set_draft(
                                    gpui_telegram_core::types::ChatId(chat_id as i64),
                                    Some(restored_dto.clone()),
                                );
                            }
                            if s.stage.read(cx).active_chat_id == Some(chat_id)
                                && !s.composer.read(cx).is_compose_isolated
                                && !s.is_compose_or_creation_modal_active(cx)
                            {
                                s.composer.update(cx, |c, ccx| {
                                    if c.text().trim().is_empty() {
                                        c.set_text(trimmed.clone());
                                        ccx.notify();
                                    }
                                });
                            }
                            if !is_unauthorized
                                && !is_e2ee_chat
                                && s.session_sync.last_saved_draft_by_chat.get(&chat_id)
                                    != Some(&trimmed)
                            {
                                let retry_gen = s.session_sync.draft_op_gen(chat_id);
                                let retry_fence = fence.clone();
                                let retry_trimmed = trimmed.clone();
                                cx.spawn(
                                    async move |weak2: WeakEntity<Self>, app2: &mut AsyncApp| {
                                        if !retry_fence.preflight_ui(&weak2, app2).await {
                                            return;
                                        }
                                        let task_c = retry_fence.client.clone();
                                        let tok = retry_fence.token.clone();
                                        let ep = retry_fence.client_epoch;
                                        let ok = retry_fence
                                            .client
                                            .runtime()
                                            .spawn(async move {
                                                task_c
                                                    .save_draft_with_token(
                                                        &tok,
                                                        ep,
                                                        chat_id as i64,
                                                        &restored_dto,
                                                    )
                                                    .await
                                                    .is_ok()
                                            })
                                            .await
                                            .unwrap_or(false);
                                        let _ = weak2.update(app2, |shell, _| {
                                            if !retry_fence.is_valid(shell) {
                                                return;
                                            }
                                            if shell.is_e2ee_chat(chat_id) {
                                                shell.client.local_store.set_draft(
                                                    gpui_telegram_core::types::ChatId(
                                                        chat_id as i64,
                                                    ),
                                                    None,
                                                );
                                            } else if ok
                                                && shell
                                                    .session_sync
                                                    .is_current_draft_op_gen(chat_id, retry_gen)
                                            {
                                                shell
                                                    .session_sync
                                                    .last_saved_draft_by_chat
                                                    .insert(chat_id, retry_trimmed);
                                            } else if !shell
                                                .session_sync
                                                .is_current_draft_op_gen(chat_id, retry_gen)
                                                && !shell
                                                    .session_sync
                                                    .has_unmodified_in_flight_send_draft(chat_id)
                                            {
                                                let cur_text = shell
                                                    .session_sync
                                                    .last_draft_text_by_chat
                                                    .get(&chat_id)
                                                    .cloned()
                                                    .unwrap_or_default();
                                                let dto = (!cur_text.trim().is_empty()).then(|| {
                                                    gpui_telegram_proto::contracts::DraftDto {
                                                        chat_id: chat_id as i64,
                                                        text: cur_text,
                                                        entities: Vec::new(),
                                                        reply_to_msg_id: None,
                                                        topic_id: active_topic_id,
                                                        date_ms: chrono::Utc::now().timestamp_millis(),
                                                    }
                                                });
                                                shell.client.local_store.set_draft(
                                                    gpui_telegram_core::types::ChatId(
                                                        chat_id as i64,
                                                    ),
                                                    dto,
                                                );
                                            }
                                        });
                                    },
                                )
                                .detach();
                            }
                        }
                        let err_text = format!(
                            "{}: {}",
                            tr_str(s.active_lang_id(), "发送失败", "Message send failed"),
                            err
                        );
                        if s.is_chat_visible_for_toast(chat_id, cx) {
                            s.show_chat_toast(chat_id, err_text, 3500, cx);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn upload_and_send_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.upload_and_send_paths_with_caption(paths, None, cx);
    }

    pub fn upload_and_send_paths_with_caption(
        &mut self,
        paths: Vec<PathBuf>,
        caption: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        if !self.require_auth_or_prompt_login(
            "登录后即可发送文件与图片",
            "Sign in to send files and images",
            cx,
        ) {
            return;
        }
        if self.theme_state.palette.is_apple_style() && self.sidebar.read(cx).is_plus_menu_open {
            let lang = self.active_lang_id();
            self.show_non_chat_toast(
                tr_str(
                    lang,
                    "请先发送首条消息创建对话后再发送附件",
                    "Create the chat with a message first before uploading attachments",
                ),
                2600,
                cx,
            );
            return;
        }
        let Some(chat_id) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) else {
            return;
        };
        if self.block_if_e2ee_plaintext_unsupported(
            chat_id,
            "端到端加密聊天暂不支持发送未加密附件",
            "Unencrypted attachments are disabled in E2EE Secret Chats",
            cx,
        ) {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let send_as_peer_id = self
            .session_sync
            .send_as_peers
            .chosen(chat_id)
            .or_else(|| self.composer.read(cx).selected_send_as_peer_id);
        let clean_caption = caption
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());

        let local_bot_target = if self.can_run_local_fabushi_turn(cx)
            || self.is_local_fabushi_bootstrap_pending(cx)
        {
            self.resolve_fabushi_bot_target(chat_id, cx)
        } else {
            None
        };
        let run_local_group = local_bot_target.is_none()
            && self.is_group_chat_by_id(chat_id, cx)
            && self.should_run_local_group_orchestration(chat_id, cx);
        let skip_server_bot_reply = self.should_skip_server_bot_reply(chat_id, cx)
            || local_bot_target.is_some()
            || run_local_group;

        // Prepare multimodal image attachments for local Fabushi AI bot turns (up to 4 images, <= 6 MiB each).
        let mut vision_images: Vec<gpui_telegram_agent::hermes::HermesImageAttachment> = Vec::new();
        if local_bot_target.is_some() || run_local_group {
            use base64::Engine as _;
            for p in paths.iter().take(4) {
                if !crate::views::composer::clipboard_image::is_image_path(p) {
                    continue;
                }
                if let Ok(raw_bytes) = std::fs::read(p) {
                    if raw_bytes.is_empty() || raw_bytes.len() > 6 * 1024 * 1024 {
                        continue;
                    }
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("png")
                        .to_ascii_lowercase();
                    let mime = match ext.as_str() {
                        "png" => "image/png",
                        "jpg" | "jpeg" => "image/jpeg",
                        "webp" => "image/webp",
                        "gif" => "image/gif",
                        _ => "image/png",
                    };
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
                    vision_images.push(gpui_telegram_agent::hermes::HermesImageAttachment {
                        mime_type: mime.to_string(),
                        data_base64: b64,
                        filename: p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(ToString::to_string),
                    });
                }
            }
        }

        let (media_spoiler, invert_caption) = self.composer.update(cx, |c, _| {
            let flags = (c.attachment_media_spoiler, c.attachment_invert_caption);
            c.attachment_media_spoiler = false;
            c.attachment_invert_caption = false;
            flags
        });
        let media_file_count = paths
            .iter()
            .filter(|p| {
                matches!(
                    p.extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "mp4" | "mov" | "webm"
                )
            })
            .count();
        let album_grouped_id: Option<i64> = if media_file_count >= 2 {
            Some(self.client.next_client_nonce() as i64)
        } else {
            None
        };

        let caption_for_bot = clean_caption.clone();
        let active_topic_id = self.active_topic_id_for_chat(chat_id);
        let side_chat_seed = clean_caption.as_deref().or_else(|| {
            paths
                .first()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
        });
        let target_thread_id =
            self.resolve_or_materialize_target_side_chat(chat_id, side_chat_seed, cx);
        let is_local_only_side_chat = target_thread_id.is_some() && local_bot_target.is_some();
        let floating_tabs_ctx_for_server = if !skip_server_bot_reply && !is_local_only_side_chat {
            self.collect_chat_floating_tabs_context(chat_id, cx)
        } else {
            None
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut remaining_caption = clean_caption;
            let mut bot_attachments: Vec<super::shell_bot_browser::LocalTurnAttachment> = Vec::new();
            let mut failed_names: Vec<String> = Vec::new();
            let mut sent_server_ids: Vec<u64> = Vec::new();
            let mut sent_count: usize = 0;
            for path in paths {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let upload_client = fence.client.clone();
                let exp_epoch = fence.client_epoch;
                let exp_tok = fence.token.clone();
                let raw_caption_for_item = remaining_caption.take();
                let (caption_for_item, caption_entities) = match raw_caption_for_item.as_deref() {
                    Some(raw) => {
                        let (w, ents) =
                            crate::views::stage::entities::parse_composer_markup_to_entities(raw);
                        (Some(w), ents)
                    }
                    None => (None, Vec::new()),
                };
                let path_for_upload = path.clone();
                let filename = path_for_upload
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment.bin")
                    .to_string();
                let ext = path_for_upload
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let (mime, kind): (&'static str, &'static str) = match ext.as_str() {
                    "png" => ("image/png", "photo"),
                    "jpg" | "jpeg" => ("image/jpeg", "photo"),
                    "webp" => ("image/webp", "photo"),
                    "gif" => ("image/gif", "photo"),
                    "bmp" => ("image/bmp", "photo"),
                    "mp4" => ("video/mp4", "video"),
                    "mov" => ("video/quicktime", "video"),
                    "webm" => ("video/webm", "video"),
                    "mp3" => ("audio/mpeg", "audio"),
                    "ogg" | "opus" => ("audio/ogg", "audio"),
                    "wav" => ("audio/wav", "audio"),
                    "flac" => ("audio/flac", "audio"),
                    "m4a" => ("audio/mp4", "audio"),
                    "aac" => ("audio/aac", "audio"),
                    "zip" => ("application/zip", "document"),
                    "tar" => ("application/x-tar", "document"),
                    "gz" | "tgz" => ("application/gzip", "document"),
                    "7z" => ("application/x-7z-compressed", "document"),
                    "rar" => ("application/vnd.rar", "document"),
                    "pdf" => ("application/pdf", "document"),
                    "txt" | "log" => ("text/plain", "document"),
                    "md" | "markdown" => ("text/markdown", "document"),
                    "json" => ("application/json", "document"),
                    "csv" => ("text/csv", "document"),
                    "xml" => ("application/xml", "document"),
                    "html" | "htm" => ("text/html", "document"),
                    "css" => ("text/css", "document"),
                    "js" | "mjs" | "cjs" => ("text/javascript", "document"),
                    "ts" | "tsx" => ("text/typescript", "document"),
                    "py" => ("text/x-python", "document"),
                    "sh" | "bash" | "zsh" => ("text/x-shellscript", "document"),
                    "rs" => ("text/x-rust", "document"),
                    "yaml" | "yml" => ("application/yaml", "document"),
                    "toml" => ("application/toml", "document"),
                    "sql" => ("application/sql", "document"),
                    "doc" => ("application/msword", "document"),
                    "docx" => (
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                        "document",
                    ),
                    "xls" => ("application/vnd.ms-excel", "document"),
                    "xlsx" => (
                        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                        "document",
                    ),
                    "ppt" => ("application/vnd.ms-powerpoint", "document"),
                    "pptx" => (
                        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                        "document",
                    ),
                    _ => ("application/octet-stream", "document"),
                };
                const RESUMABLE_UPLOAD_THRESHOLD_BYTES: u64 = 512 * 1024;
                let file_len = std::fs::metadata(&path_for_upload)
                    .map(|m| m.len())
                    .unwrap_or(0);

                if is_local_only_side_chat {
                    let Some(ref tid) = target_thread_id else {
                        continue;
                    };
                    let local_msg_id = upload_client.next_client_nonce();
                    let local_file_id = format!("sidechat-{chat_id}-{local_msg_id}");
                    let filename_for_spawn = filename.clone();
                    let local_prepared = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            if !path_for_upload.is_file() {
                                return None;
                            }
                            let probed_dims = if kind == "photo" {
                                image::image_dimensions(&path_for_upload).ok()
                            } else {
                                None
                            };
                            let stored_path = if file_len > 0 && file_len <= 64 * 1024 * 1024 {
                                if let Ok(bytes) = tokio::fs::read(&path_for_upload).await {
                                    upload_client
                                        .local_store
                                        .put_media_cas(&local_file_id, &bytes, Some(mime))
                                        .ok()
                                        .flatten()
                                        .unwrap_or_else(|| path_for_upload.clone())
                                } else {
                                    path_for_upload.clone()
                                }
                            } else {
                                path_for_upload.clone()
                            };
                            crate::views::stage::rich_meta::register_local_media_path(
                                &local_file_id,
                                stored_path.clone(),
                            );
                            let (w, h) = probed_dims.unwrap_or((640, 480));
                            let is_visual = kind == "photo" || kind == "video";
                            let content = match kind {
                                "photo" => crate::views::stage::cards::MessageContent::Media {
                                    media_type:
                                        crate::views::stage::cards::models::MediaType::Photo,
                                    url: stored_path.display().to_string(),
                                    width: w.max(1),
                                    height: h.max(1),
                                    duration_secs: None,
                                    file_size_bytes: file_len,
                                    caption: caption_for_item.clone(),
                                    is_streaming: false,
                                },
                                "video" => crate::views::stage::cards::MessageContent::Media {
                                    media_type:
                                        crate::views::stage::cards::models::MediaType::Video,
                                    url: stored_path.display().to_string(),
                                    width: w.max(1),
                                    height: h.max(1),
                                    duration_secs: None,
                                    file_size_bytes: file_len,
                                    caption: caption_for_item.clone(),
                                    is_streaming: false,
                                },
                                "audio" => crate::views::stage::cards::MessageContent::Audio {
                                    file_id: local_file_id.clone(),
                                    duration_secs: 0,
                                    title: Some(filename_for_spawn.clone()),
                                    performer: None,
                                    mime_type: mime.to_string(),
                                    size_bytes: file_len,
                                    playback_position_secs: 0.0,
                                    is_playing: false,
                                    playback_speed: 1.0,
                                    caption: caption_for_item.clone(),
                                },
                                _ => crate::views::stage::cards::MessageContent::Document {
                                    file_id: local_file_id.clone(),
                                    file_name: filename_for_spawn.clone(),
                                    mime_type: mime.to_string(),
                                    size_bytes: file_len,
                                    caption: caption_for_item.clone(),
                                },
                            };
                            Some((stored_path, local_file_id, content, is_visual))
                        })
                        .await
                        .ok()
                        .flatten();
                    let Some((stored_path, local_file_id, stage_content, is_visual_media)) =
                        local_prepared
                    else {
                        if remaining_caption.is_none() {
                            remaining_caption = raw_caption_for_item;
                        }
                        failed_names.push(filename);
                        continue;
                    };
                    let rich_entities: Vec<_> = caption_entities
                        .iter()
                        .map(crate::views::stage::entities::proto_entity_to_rich)
                        .collect();
                    let tid_ui = tid.clone();
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        let my_user_id = s.session_sync.user_id.unwrap_or(1);
                        let my_name = s
                            .session_sync
                            .username
                            .clone()
                            .unwrap_or_else(|| "Me".to_string());
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let now_ts =
                            crate::views::app_shell::shell_truth::format_authoritative_timestamp(
                                Some(now_ms),
                            );
                        let mut rich_meta =
                            crate::views::stage::rich_meta::MessageRichMeta::default();
                        rich_meta.timestamp_unix = now_ms / 1000;
                        if !rich_entities.is_empty() {
                            rich_meta.entities = rich_entities;
                        }
                        rich_meta.is_spoiler_media = media_spoiler && is_visual_media;
                        rich_meta.invert_caption = invert_caption && is_visual_media;
                        let model = crate::views::stage::cards::MessageItemModel {
                            id: local_msg_id,
                            sender_id: my_user_id,
                            sender_name: my_name.clone(),
                            avatar_initials: derive_initials(&my_name),
                            avatar_color: peer_avatar_color(my_user_id),
                            direction: crate::views::stage::cards::MessageDirection::Outgoing,
                            timestamp: now_ts,
                            delivery_status: crate::views::stage::cards::DeliveryStatus::Sent,
                            reply_to: None,
                            reactions: Vec::new(),
                            content: stage_content,
                            bot_keyboard: None,
                            is_pinned: false,
                        };
                        s.append_and_persist_side_chat_message(
                            chat_id,
                            &tid_ui,
                            model,
                            Some(rich_meta),
                            cx,
                        );
                    });
                    sent_count += 1;
                    bot_attachments.push(super::shell_bot_browser::LocalTurnAttachment {
                        local_path: stored_path,
                        file_name: filename,
                        mime_type: mime.to_string(),
                        size_bytes: file_len,
                        kind,
                        file_id: Some(local_file_id),
                        duration_secs: None,
                        transcript: None,
                    });
                    continue;
                }

                let use_resumable = file_len > RESUMABLE_UPLOAD_THRESHOLD_BYTES;
                let resumable_tid = use_resumable
                    .then(|| format!("up_{}", uuid::Uuid::new_v4().simple()));

                if let Some(ref tid) = resumable_tid {
                    let tid_ui = tid.clone();
                    let fname_ui = filename.clone();
                    let mime_ui = mime.to_string();
                    let local_ui = path_for_upload.clone();
                    let _ = weak.update(app, |s, cx| {
                        s.downloads_manager.update(cx, |dm, dcx| {
                            dm.upsert_transfer(
                                crate::views::drawer::downloads_manager::ManagedTransferItem {
                                    transfer_id: tid_ui,
                                    direction:
                                        crate::views::drawer::downloads_manager::TransferDirection::Upload,
                                    file_id: String::new(),
                                    file_name: fname_ui,
                                    mime_type: mime_ui,
                                    transferred_bytes: 0,
                                    total_bytes: file_len,
                                    speed_bytes_per_sec: 0,
                                    status:
                                        crate::views::drawer::downloads_manager::ManagedTransferStatus::Active,
                                    local_path: Some(local_ui),
                                    chat_id: Some(chat_id),
                                    message_id: None,
                                    error: None,
                                    updated_at_ms: chrono::Utc::now().timestamp_millis(),
                                },
                            );
                            dcx.notify();
                        });
                    });

                    let mut prog_rx = upload_client.chunked_transfers.subscribe_progress();
                    let tid_prog = tid.clone();
                    let weak_prog = weak.clone();
                    app.spawn(async move |app_prog: &mut AsyncApp| {
                        let started = std::time::Instant::now();
                        while let Ok(ev) = prog_rx.recv().await {
                            if ev.transfer_id != tid_prog {
                                continue;
                            }
                            let elapsed = started.elapsed().as_secs_f64().max(0.05);
                            let spd = (ev.uploaded_bytes as f64 / elapsed).round() as u64;
                            let status = match ev.status {
                                gpui_telegram_client::media_transfer::TransferStatus::Paused => {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Paused
                                }
                                gpui_telegram_client::media_transfer::TransferStatus::Completed => {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Completed
                                }
                                gpui_telegram_client::media_transfer::TransferStatus::Failed => {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Failed
                                }
                                gpui_telegram_client::media_transfer::TransferStatus::Cancelled => {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Cancelled
                                }
                                _ => {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Active
                                }
                            };
                            let done = matches!(
                                status,
                                crate::views::drawer::downloads_manager::ManagedTransferStatus::Completed
                                    | crate::views::drawer::downloads_manager::ManagedTransferStatus::Failed
                                    | crate::views::drawer::downloads_manager::ManagedTransferStatus::Cancelled
                            );
                            let _ = weak_prog.update(app_prog, |s, cx| {
                                s.downloads_manager.update(cx, |dm, dcx| {
                                    dm.update_progress(
                                        &tid_prog,
                                        ev.uploaded_bytes,
                                        ev.total_size,
                                        spd,
                                        status,
                                        None,
                                        None,
                                    );
                                    dcx.notify();
                                });
                            });
                            if done {
                                break;
                            }
                        }
                    })
                    .detach();
                }

                let tid_for_spawn = resumable_tid.clone();
                let filename_for_spawn = filename.clone();
                let uploaded = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        let probed_dims = if kind == "photo" {
                            image::image_dimensions(&path_for_upload).ok()
                        } else {
                            None
                        };
                        let up = if let Some(ref tid) = tid_for_spawn {
                            upload_client
                                .upload_file_resumable(
                                    &path_for_upload,
                                    mime,
                                    Some(chat_id as i64),
                                    Some(tid.as_str()),
                                )
                                .await
                                .ok()?
                        } else {
                            let bytes = tokio::fs::read(&path_for_upload).await.ok()?;
                            upload_client
                                .upload_media_with_token(
                                    &exp_tok,
                                    exp_epoch,
                                    &filename_for_spawn,
                                    mime,
                                    bytes,
                                )
                                .await
                                .ok()?
                        };
                        crate::views::stage::rich_meta::register_local_media_path(
                            &up.file_id,
                            path_for_upload.clone(),
                        );
                        let (w, h) = (
                            up.width
                                .filter(|&v| v > 0)
                                .or_else(|| probed_dims.map(|d| d.0))
                                .unwrap_or(0),
                            up.height
                                .filter(|&v| v > 0)
                                .or_else(|| probed_dims.map(|d| d.1))
                                .unwrap_or(0),
                        );
                        let text_field = caption_for_item.clone();
                        let file_id_out = up.file_id.clone();
                        let size_bytes_out = up.size_bytes.max(file_len);
                        let duration_out = up.duration_seconds;
                        let content = match kind {
                            "photo" => ProtoMessageContent::Photo {
                                file_id: up.file_id.clone(),
                                caption: caption_for_item,
                                width: w,
                                height: h,
                            },
                            "video" => ProtoMessageContent::Video {
                                file_id: up.file_id.clone(),
                                duration: up.duration_seconds.unwrap_or(0),
                                width: w,
                                height: h,
                                caption: caption_for_item,
                            },
                            "audio" => ProtoMessageContent::Audio {
                                file_id: up.file_id.clone(),
                                duration: up.duration_seconds.unwrap_or(0),
                                title: Some(filename_for_spawn.clone()),
                                performer: None,
                                caption: caption_for_item,
                            },
                            _ => ProtoMessageContent::Document {
                                file_id: up.file_id.clone(),
                                file_name: filename_for_spawn.clone(),
                                mime_type: mime.to_string(),
                                size_bytes: size_bytes_out,
                                caption: caption_for_item,
                            },
                        };
                        Some((
                            text_field,
                            content,
                            kind == "photo" || kind == "video",
                            file_id_out,
                            size_bytes_out,
                            duration_out,
                        ))
                    })
                    .await
                    .ok()
                    .flatten();

                if let Some(ref tid) = resumable_tid {
                    let ok = uploaded.is_some();
                    let tid_done = tid.clone();
                    let _ = weak.update(app, |s, cx| {
                        s.downloads_manager.update(cx, |dm, dcx| {
                            dm.update_progress(
                                &tid_done,
                                if ok { file_len } else { 0 },
                                file_len,
                                0,
                                if ok {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Completed
                                } else {
                                    crate::views::drawer::downloads_manager::ManagedTransferStatus::Failed
                                },
                                None,
                                (!ok).then(|| "Upload failed".to_string()),
                            );
                            dcx.notify();
                        });
                    });
                }

                let Some((
                    text_field,
                    content,
                    is_visual_media,
                    uploaded_file_id,
                    uploaded_size,
                    uploaded_duration,
                )) = uploaded
                else {
                    if remaining_caption.is_none() {
                        remaining_caption = raw_caption_for_item;
                    }
                    failed_names.push(filename);
                    continue;
                };
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let send_client = fence.client.clone();
                let exp_epoch = fence.client_epoch;
                let exp_tok = fence.token.clone();
                let item_nonce = send_client.next_client_nonce();
                if let Some(ref tid) = target_thread_id {
                    let tid_reg = tid.clone();
                    let _ = weak.update(app, |s, _| {
                        if fence.is_valid(s) {
                            s.session_sync
                                .pending_side_chat_nonces
                                .insert(item_nonce, (chat_id, tid_reg));
                        }
                    });
                }
                let item_grouped_id = if is_visual_media { album_grouped_id } else { None };
                let floating_ctx_for_item = floating_tabs_ctx_for_server.clone();
                let sent_server_id = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        if send_client
                            .ensure_pinned_session(exp_epoch, &exp_tok)
                            .is_err()
                        {
                            return None;
                        }
                        let mut req = RichSendMessageRequest {
                            chat_id: chat_id as i64,
                            text: text_field,
                            content: Some(content),
                            entities: caption_entities,
                            reply_to: None,
                            quote_text: None,
                            topic_id: active_topic_id,
                            client_nonce: Some(item_nonce),
                            forward_from_chat_id: None,
                            forward_from_msg_id: None,
                            silent: false,
                            scheduled_at_ms: None,
                            inline_keyboard: None,
                            send_as_peer_id,
                            skip_server_bot_reply,
                            floating_tabs_context: floating_ctx_for_item,
                            ..Default::default()
                        };
                        req.grouped_id = item_grouped_id;
                        req.media_spoiler = media_spoiler && is_visual_media;
                        req.invert_caption = invert_caption && is_visual_media;
                        send_client
                            .send_message_durable_with_token(&exp_tok, exp_epoch, req)
                            .await
                            .ok()
                            .map(|resp| u64::try_from(resp.message_id).unwrap_or(0))
                    })
                    .await
                    .ok()
                    .flatten();
                if target_thread_id.is_some() {
                    let _ = weak.update(app, |s, _| {
                        if fence.is_valid(s) {
                            s.session_sync.pending_side_chat_nonces.remove(&item_nonce);
                        }
                    });
                }
                if let Some(sid) = sent_server_id {
                    sent_count += 1;
                    if sid > 0 {
                        sent_server_ids.push(sid);
                    }
                    bot_attachments.push(super::shell_bot_browser::LocalTurnAttachment {
                        local_path: path,
                        file_name: filename,
                        mime_type: mime.to_string(),
                        size_bytes: uploaded_size,
                        kind,
                        file_id: Some(uploaded_file_id),
                        duration_secs: uploaded_duration,
                        transcript: None,
                    });
                } else {
                    if remaining_caption.is_none() {
                        remaining_caption = raw_caption_for_item;
                    }
                    failed_names.push(filename);
                }
            }
            let _ = weak.update(app, |s, cx| {
                if !fence.is_valid(s) {
                    return;
                }
                let is_zh = s.active_lang_id().starts_with("zh");
                if !failed_names.is_empty() {
                    let joined = failed_names.join(", ");
                    let msg = if is_zh {
                        format!("文件上传或发送失败：{joined}")
                    } else {
                        format!("Failed to upload/send file(s): {joined}")
                    };
                    s.show_chat_toast(chat_id, msg, 3600, cx);
                }
                if sent_count == 0 {
                    return;
                }
                if let Some(ref tid) = target_thread_id {
                    if !sent_server_ids.is_empty() {
                        s.stage.update(cx, |st, _| {
                            for sid in &sent_server_ids {
                                st.side_chat_server_msg_owners
                                    .insert((chat_id, *sid), tid.clone());
                            }
                        });
                    }
                    s.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                } else if s.stage.read(cx).active_chat_id == Some(chat_id) {
                    s.load_historical_messages(chat_id, cx);
                }
                if let Some(target) = local_bot_target {
                    let prompt = caption_for_bot.unwrap_or_else(|| {
                        super::shell_bot_browser::default_attachment_prompt(&bot_attachments, is_zh)
                    });
                    s.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                        chat_id,
                        target_thread_id,
                        target,
                        None,
                        prompt,
                        vision_images,
                        bot_attachments,
                        cx,
                    );
                } else if run_local_group {
                    let prompt = caption_for_bot.unwrap_or_else(|| {
                        super::shell_bot_browser::default_attachment_prompt(&bot_attachments, is_zh)
                    });
                    s.dispatch_local_group_turn_with_attachments(
                        chat_id,
                        None,
                        None,
                        prompt,
                        vision_images,
                        bot_attachments,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub fn handle_composer_pending_actions(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id();
        let is_apple_compose_mode =
            self.theme_state.palette.is_apple_style() && self.sidebar.read(cx).is_plus_menu_open;
        if is_apple_compose_mode {
            let (
                compose_submitted,
                compose_silent,
                compose_sched,
                compose_sticker,
                compose_dice,
                compose_gif,
            ) = self.composer.update(cx, |c, _| {
                let _ = c.pending_attached_files.take();
                let _ = c.pending_attached_caption.take();
                (
                    c.submitted_message.take().filter(|s| !s.trim().is_empty()),
                    c.pending_send_silent.take(),
                    c.pending_schedule_message.take(),
                    c.pending_send_sticker_emoji.take(),
                    c.pending_send_dice.take(),
                    c.pending_send_gif.take(),
                )
            });
            if let Some(text) = compose_submitted
                .or(compose_silent)
                .or(compose_sched)
                .or(compose_sticker)
                .or(compose_dice)
                .or_else(|| compose_gif.map(|(_, t)| t))
            {
                self.dispatch_compose_submitted_message(text, cx);
            }
            return;
        }

        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let is_authenticated = self.is_authenticated;
        let session_token = self.session_sync.session_token.clone();
        let user_id = self.session_sync.user_id;
        if !is_authenticated {
            let (guest_submitted, guest_has_send_intent) = self.composer.update(cx, |c, ccx| {
                let text_sub = c
                    .submitted_message
                    .take()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| c.pending_send_silent.take().filter(|s| !s.trim().is_empty()))
                    .or_else(|| {
                        c.pending_schedule_message
                            .take()
                            .filter(|s| !s.trim().is_empty())
                    });
                let _ = c.pending_send_silent.take();
                let _ = c.pending_schedule_message.take();
                let other_sub = c.pending_edit_commit.take().is_some()
                    || c.pending_attached_files.take().is_some()
                    || c.pending_send_sticker_emoji.take().is_some()
                    || c.pending_send_dice.take().is_some()
                    || c.pending_send_gif.take().is_some()
                    || c.pending_send_sticker_typed.take().is_some()
                    || c.pending_send_gif_typed.take().is_some()
                    || std::mem::take(&mut c.pending_open_poll_modal)
                    || std::mem::take(&mut c.pending_open_location_modal)
                    || std::mem::take(&mut c.pending_open_contact_modal)
                    || std::mem::take(&mut c.pending_open_todo_modal)
                    || c.pending_open_schedule_modal.take().is_some()
                    || c.is_recording_voice();
                let _ = c.pending_attached_caption.take();
                if let Some(ref draft) = text_sub {
                    if c.text().trim().is_empty() {
                        c.set_text(draft.clone());
                    }
                    ccx.notify();
                } else if other_sub {
                    if c.is_recording_voice() {
                        c.voice_gesture.state = VoiceGestureState::Idle;
                        c.voice_press_started_at = None;
                    }
                    ccx.notify();
                }
                (text_sub.is_some(), other_sub)
            });
            if guest_submitted || guest_has_send_intent {
                let lang = self.active_lang_id();
                self.open_login_modal(
                    Some(
                        tr_str(lang, "登录后即可发送云端消息", "Sign in to send messages")
                            .to_string(),
                    ),
                    Some(
                        tr_str(
                            lang,
                            "登录 Fabushi 后即可与联系人、群聊及云端助手实时对话",
                            "Sign in to Fabushi to message contacts, groups, and cloud bots",
                        )
                        .to_string(),
                    ),
                    cx,
                );
            }
            return;
        }
        let submitted = self.sidebar.update(cx, |sb, sb_cx| {
            self.stage.update(sb_cx, |st, st_cx| {
                self.composer.update(st_cx, |c, _| {
                    try_consume_composer_for_send(
                        is_authenticated,
                        session_token.as_deref(),
                        user_id,
                        sb,
                        st,
                        c,
                    )
                    .map(|(_, text)| text)
                })
            })
        });
        let (
            silent_text,
            sched_text,
            edit_commit,
            attached_files,
            attached_caption,
            sticker,
            dice,
            gif,
            open_poll,
            open_loc,
            open_contact,
            is_rec_ui,
            is_rec_done,
        ) = self.composer.update(cx, |c, _| {
            let rec_ui = c.is_recording_voice();
            let rec_done = matches!(c.voice_gesture.state, VoiceGestureState::Completed { .. });
            if rec_done || matches!(c.voice_gesture.state, VoiceGestureState::Discarded) {
                c.voice_gesture.state = VoiceGestureState::Idle;
                c.voice_press_started_at = None;
            }
            (
                c.pending_send_silent.take(),
                c.pending_schedule_message.take(),
                c.pending_edit_commit.take(),
                c.pending_attached_files.take(),
                c.pending_attached_caption.take(),
                c.pending_send_sticker_emoji.take(),
                c.pending_send_dice.take(),
                c.pending_send_gif.take(),
                if c.pending_open_poll_modal {
                    c.pending_open_poll_modal = false;
                    true
                } else {
                    false
                },
                if c.pending_open_location_modal {
                    c.pending_open_location_modal = false;
                    true
                } else {
                    false
                },
                if c.pending_open_contact_modal {
                    c.pending_open_contact_modal = false;
                    true
                } else {
                    false
                },
                rec_ui,
                rec_done,
            )
        });

        let (
            sticker_typed,
            gif_typed,
            open_todo,
            refresh_stickers,
            install_sticker_set,
            open_create_sticker_set,
            refresh_gifs,
            open_upload_gif,
            open_schedule_modal,
        ) = self.composer.update(cx, |c, _| {
            (
                c.pending_send_sticker_typed.take(),
                c.pending_send_gif_typed.take(),
                std::mem::take(&mut c.pending_open_todo_modal),
                c.pending_refresh_stickers.take(),
                c.pending_install_sticker_set.take(),
                std::mem::take(&mut c.pending_open_create_sticker_set_modal),
                c.pending_refresh_gifs.take(),
                std::mem::take(&mut c.pending_open_upload_gif_modal),
                c.pending_open_schedule_modal.take(),
            )
        });

        if is_rec_ui && !self.rtc_talk.voice_recorder.is_recording() {
            self.toggle_voice_recording(true, cx);
        } else if !is_rec_ui && self.rtc_talk.voice_recorder.is_recording() {
            if is_rec_done {
                self.toggle_voice_recording(false, cx);
            } else {
                self.overlays.voice_recording_ticker_gen =
                    self.overlays.voice_recording_ticker_gen.wrapping_add(1);
                let _ = self.rtc_talk.voice_recorder.stop();
            }
        }
        if let Some(text) = submitted {
            if !self.try_handle_fapp_slash_command(&text, cx)
                && !self.try_handle_bot_fusion_dollar_command(&text, cx)
            {
                let active_thread_id = {
                    let st = self.stage.read(cx);
                    if st.active_chat_id == active_chat && !st.draft_side_chat {
                        st.active_thread_id.clone()
                    } else {
                        None
                    }
                };
                let resolved_approval = active_chat.is_some_and(|cid| {
                    self.try_resolve_pending_tool_approval_from_chat_text(
                        cid,
                        active_thread_id.as_deref(),
                        &text,
                        cx,
                    )
                });
                if !resolved_approval {
                    let should_queue_while_busy = active_chat.is_some_and(|cid| {
                        let running =
                            self.has_running_local_turn_in_thread(cid, active_thread_id.as_deref());
                        if !running {
                            return false;
                        }
                        let Some(active_bot) = self.active_fabushi_bot_for_fusion(cx) else {
                            return false;
                        };
                        let busy_mode = self
                            .ensure_fabushi_harness()
                            .bot_policies()
                            .get_persisted(active_bot.bot_user_id.max(0) as u64)
                            .map(|p| p.busy_mode)
                            .unwrap_or_else(|| self.inspector.read(cx).bot_busy_mode.clone());
                        busy_mode.eq_ignore_ascii_case("queue")
                    });
                    if should_queue_while_busy {
                        self.bot_fusion_queue_add(text, cx);
                    } else {
                        self.append_outgoing_text(text, cx);
                    }
                }
            }
        }
        if let Some(text) = silent_text {
            self.send_rich_text_options(text, true, None, cx);
        }
        if let Some(text) = sched_text {
            let sched_ms = chrono::Utc::now().timestamp_millis() + 60_000;
            self.send_rich_text_options(text, false, Some(sched_ms), cx);
        }
        if let Some(text) = open_schedule_modal {
            if !active_chat.is_some_and(|cid| {
                self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持未加密定时消息弹窗",
                    "Unencrypted scheduled message dialog is disabled in E2EE chats",
                    cx,
                )
            }) {
                self.open_modal_dialog(
                    tr_str(lang, "定时发送消息", "Schedule Message"),
                    ModalDialogKind::ScheduleMessage {
                        text,
                        editing_scheduled_id: None,
                    },
                    440.0,
                    420.0,
                    cx,
                );
            }
        }
        if let Some((mid, new_text)) = edit_commit {
            if let Some(cid) = active_chat {
                if self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持编辑消息",
                    "Message editing is disabled in E2EE chats",
                    cx,
                ) {
                    self.composer.update(cx, |c, ccx| {
                        c.cancel_reply_or_edit();
                        ccx.notify();
                    });
                } else {
                    let (wire_text, proto_entities) =
                        crate::views::stage::entities::parse_composer_markup_to_entities(&new_text);
                    let rich_entities: Vec<_> = proto_entities
                        .iter()
                        .map(crate::views::stage::entities::proto_entity_to_rich)
                        .collect();
                    self.stage.update(cx, |st, _| {
                        st.edit_message_text(mid, wire_text.clone());
                        st.message_meta.entry(mid).or_default().entities = rich_entities;
                    });
                    if let Some(fence) = self.capture_client_fence() {
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let task_client = fence.client.clone();
                            let exp_tok = fence.token.clone();
                            let exp_epoch = fence.client_epoch;
                            let _ = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    let _ = task_client
                                        .edit_message_with_token(
                                            &exp_tok,
                                            exp_epoch,
                                            cid as i64,
                                            mid as i64,
                                            wire_text,
                                            proto_entities,
                                        )
                                        .await;
                                })
                                .await;
                        })
                        .detach();
                    }
                }
            }
        }
        if let Some(paths) = attached_files {
            self.upload_and_send_paths_with_caption(paths, attached_caption, cx);
        }
        if let Some(emoji) = sticker {
            self.append_non_composer_outgoing_text(emoji, cx);
        }
        if let Some(st_payload) = sticker_typed {
            if let Some(cid) = active_chat {
                if self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持发送未加密贴纸、骰子或动图",
                    "Unencrypted stickers, dice, and GIFs are disabled in E2EE chats",
                    cx,
                ) {
                    // Blocked in E2EE chats.
                } else if let Some(fence) = self.capture_client_fence() {
                    let content =
                        ProtoMessageContent::Sticker(gpui_telegram_proto::message::StickerItem {
                            file_id: st_payload.file_id.clone(),
                            emoji: Some(st_payload.emoji.clone()),
                            set_name: st_payload.set_name.clone(),
                            width: st_payload.width,
                            height: st_payload.height,
                            is_animated: st_payload.is_animated,
                            is_video: st_payload.is_video,
                            mime_type: Some(st_payload.mime_type.clone()),
                            thumbnail: None,
                            size_bytes: 0,
                        });
                    let preview = format!("{} Sticker", st_payload.emoji);
                    let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let send_client = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let req = RichSendMessageRequest {
                                    chat_id: cid as i64,
                                    text: Some(preview),
                                    content: Some(content),
                                    client_nonce: Some(send_client.next_client_nonce()),
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = send_client
                                    .send_message_durable_with_token(&tok, ep, req)
                                    .await;
                            })
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) && s.stage.read(cx).active_chat_id == Some(cid) {
                                s.load_historical_messages(cid, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        }
        if let Some(d) = dice {
            if let Some(cid) = active_chat {
                if self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持发送未加密贴纸、骰子或动图",
                    "Unencrypted stickers, dice, and GIFs are disabled in E2EE chats",
                    cx,
                ) {
                    // Blocked in E2EE chats.
                } else if let Some(fence) = self.capture_client_fence() {
                    let content =
                        ProtoMessageContent::Dice(gpui_telegram_proto::message::DiceItem {
                            emoji: d.clone(),
                            value: 0,
                        });
                    let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let send_client = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let req = RichSendMessageRequest {
                                    chat_id: cid as i64,
                                    text: Some(d),
                                    content: Some(content),
                                    client_nonce: Some(send_client.next_client_nonce()),
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = send_client
                                    .send_message_durable_with_token(&tok, ep, req)
                                    .await;
                            })
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) && s.stage.read(cx).active_chat_id == Some(cid) {
                                s.load_historical_messages(cid, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        }
        let resolved_gif = gif_typed.or_else(|| {
            gif.map(
                |(doc_id, url)| crate::views::composer::selector_ui::PendingGifSend {
                    document_id: doc_id,
                    file_id: url,
                    title: None,
                    width: 320,
                    height: 240,
                    duration_secs: 3,
                    mime_type: "image/gif".to_string(),
                },
            )
        });
        if let Some(gf) = resolved_gif {
            if let Some(cid) = active_chat {
                if self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持发送未加密贴纸、骰子或动图",
                    "Unencrypted stickers, dice, and GIFs are disabled in E2EE chats",
                    cx,
                ) {
                    // Blocked in E2EE chats.
                } else if let Some(fence) = self.capture_client_fence() {
                    let content = ProtoMessageContent::Animation(
                        gpui_telegram_proto::message::AnimationItem {
                            file_id: gf.file_id.clone(),
                            file_name: None,
                            mime_type: gf.mime_type.clone(),
                            width: gf.width,
                            height: gf.height,
                            duration_seconds: gf.duration_secs,
                            size_bytes: 0,
                            thumbnail: None,
                            caption: gf.title.clone(),
                        },
                    );
                    let preview = gf.title.clone().unwrap_or_else(|| "GIF".to_string());
                    let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let send_client = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let req = RichSendMessageRequest {
                                    chat_id: cid as i64,
                                    text: Some(preview),
                                    content: Some(content),
                                    client_nonce: Some(send_client.next_client_nonce()),
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = send_client
                                    .send_message_durable_with_token(&tok, ep, req)
                                    .await;
                            })
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) && s.stage.read(cx).active_chat_id == Some(cid) {
                                s.load_historical_messages(cid, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        }
        if let Some(query_opt) = refresh_stickers {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client.clone();
                    let tok = fence.token.clone();
                    let sets = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            c.http_client
                                .list_sticker_sets(&tok, query_opt.as_deref())
                                .await
                        })
                        .await
                        .ok()
                        .and_then(Result::ok);
                    if let Some(dtos) = sets {
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.composer.update(cx, |comp, ccx| {
                                    comp.stickers_list.hydrate_from_dtos(&dtos);
                                    ccx.notify();
                                });
                            }
                        });
                    }
                })
                .detach();
            }
        }
        if let Some((set_id, installed)) = install_sticker_set {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client.clone();
                    let tok = fence.token.clone();
                    let refreshed = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            let _ = c
                                .http_client
                                .install_sticker_set(&tok, &set_id, installed)
                                .await;
                            c.http_client.list_sticker_sets(&tok, None).await.ok()
                        })
                        .await
                        .ok()
                        .flatten();
                    if let Some(dtos) = refreshed {
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.composer.update(cx, |comp, ccx| {
                                    comp.stickers_list.hydrate_from_dtos(&dtos);
                                    ccx.notify();
                                });
                            }
                        });
                    }
                })
                .detach();
            }
        }
        if let Some(gif_q) = refresh_gifs {
            if let Some(fence) = self.capture_client_fence() {
                let for_search = !gif_q.trim().is_empty();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client.clone();
                    let tok = fence.token.clone();
                    let gifs = fence
                        .client
                        .runtime()
                        .spawn(async move { c.http_client.search_gifs(&tok, &gif_q, 32).await })
                        .await
                        .ok()
                        .and_then(Result::ok);
                    if let Some(dtos) = gifs {
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.composer.update(cx, |comp, ccx| {
                                    comp.gifs_list.hydrate_from_dtos(&dtos, for_search);
                                    ccx.notify();
                                });
                            }
                        });
                    }
                })
                .detach();
            }
        }
        if open_create_sticker_set {
            self.open_modal_dialog(
                tr_str(lang, "创建贴纸包", "Create Sticker Pack"),
                ModalDialogKind::CreateStickerSet,
                420.0,
                380.0,
                cx,
            );
        }
        if open_upload_gif {
            self.open_modal_dialog(
                tr_str(lang, "上传 GIF", "Upload GIF"),
                ModalDialogKind::UploadGif,
                420.0,
                380.0,
                cx,
            );
        }
        if open_poll {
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
                    440.0,
                    540.0,
                    cx,
                );
            }
        }
        if open_todo {
            if !active_chat.is_some_and(|cid| {
                self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持创建未加密任务清单",
                    "Unencrypted checklists are disabled in E2EE chats",
                    cx,
                )
            }) {
                self.open_modal_dialog(
                    tr_str(lang, "创建任务清单", "Create Checklist"),
                    ModalDialogKind::CreateTodo,
                    440.0,
                    460.0,
                    cx,
                );
            }
        }
        if open_loc {
            if !active_chat.is_some_and(|cid| {
                self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持发送未加密位置",
                    "Unencrypted location sharing is disabled in E2EE chats",
                    cx,
                )
            }) {
                self.open_modal_dialog(
                    tr_str(lang, "发送位置", "Send Location"),
                    ModalDialogKind::SendLocation,
                    420.0,
                    420.0,
                    cx,
                );
            }
        }
        if open_contact {
            if !active_chat.is_some_and(|cid| {
                self.block_if_e2ee_plaintext_unsupported(
                    cid,
                    "端到端加密聊天暂不支持分享未加密联系人",
                    "Unencrypted contact sharing is disabled in E2EE chats",
                    cx,
                )
            }) {
                self.refresh_contacts(cx);
                self.open_modal_dialog(
                    tr_str(lang, "分享联系人", "Share Contact"),
                    ModalDialogKind::ShareContact,
                    420.0,
                    440.0,
                    cx,
                );
            }
        }

        let (
            ob_add_action,
            stop_turn,
            start_live_voice,
            toggle_model_picker,
            toggle_context_popover,
            open_ai_providers,
        ) = self.composer.update(cx, |c, _| {
            (
                c.take_openbot_add_action(),
                c.take_stop_active_turn(),
                c.take_live_voice_start(),
                c.take_toggle_model_picker(),
                c.take_toggle_context_popover(),
                c.take_open_ai_providers_settings(),
            )
        });
        if toggle_model_picker {
            let now_open = self.stage.update(cx, |st, scx| {
                st.handle_topbar_action(
                    crate::views::stage::stage_bars::TopBarUiAction::ToggleModelPicker,
                    scx,
                );
                st.model_picker_open
            });
            self.composer.update(cx, |c, ccx| {
                c.model_picker_open = now_open;
                c.context_popover_open = false;
                ccx.notify();
            });
        }
        if toggle_context_popover {
            let (active_cid, now_open) = self.stage.update(cx, |st, scx| {
                st.handle_topbar_action(
                    crate::views::stage::stage_bars::TopBarUiAction::ToggleContextUsagePopover,
                    scx,
                );
                (st.active_chat_id, st.context_popover_open)
            });
            if now_open {
                if let Some(cid) = active_cid {
                    self.refresh_chat_context_usage(cid, cx);
                }
            }
            self.composer.update(cx, |c, ccx| {
                c.context_popover_open = now_open;
                c.model_picker_open = false;
                ccx.notify();
            });
        }
        if open_ai_providers {
            self.open_ai_providers_settings(cx);
        }
        if stop_turn {
            let active_chat_id = self.stage.read(cx).active_chat_id;
            if let Some(cid) = active_chat_id {
                self.stop_active_local_turn(cid, cx);
                self.stop_active_group_turns(cid, cx);
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_typing(cid, None);
                    sb.set_bot_execution_state(cid, "idle");
                    sb_cx.notify();
                });
            }
            self.stage.update(cx, |st, scx| {
                st.set_bot_activity("idle", None);
                scx.notify();
            });
            self.composer.update(cx, |c, ccx| {
                c.set_agent_busy(false);
                ccx.notify();
            });
            if !self.bot_fusion.snapshot.queue_paused
                && !self.bot_fusion.snapshot.queue_items.is_empty()
            {
                self.bot_fusion_queue_toggle_pause(cx);
            }
            self.show_toast(
                tr_str(lang, "已停止当前回复", "Stopped active response"),
                1800,
                cx,
            );
        }
        if start_live_voice {
            self.activate_nav_destination(crate::views::nav_rail::NavDestination::TalkMode, cx);
        }
        if let Some(add_act) = ob_add_action {
            use crate::views::composer::popups_ui::ComposerOpenBotAddAction;
            match add_act {
                ComposerOpenBotAddAction::TeachTask => {
                    self.activate_nav_destination(
                        crate::views::nav_rail::NavDestination::Browser,
                        cx,
                    );
                }
                ComposerOpenBotAddAction::SideQuestion => {
                    let draft = self.composer.update(cx, |c, ccx| {
                        let t = c.text().trim().to_string();
                        if !t.is_empty() {
                            c.set_text(String::new());
                            ccx.notify();
                        }
                        t
                    });
                    if !draft.is_empty() {
                        self.bot_fusion_ask_side_question(draft, cx);
                    } else {
                        self.composer.update(cx, |c, ccx| {
                            c.set_text("$side ".to_string());
                            c.is_input_focused = true;
                            ccx.notify();
                        });
                    }
                }
                ComposerOpenBotAddAction::Workflows => {
                    self.toggle_bot_companion_panel(
                        Some(crate::views::drawer::BotCompanionTab::Workflow),
                        cx,
                    );
                }
                ComposerOpenBotAddAction::NewChat => {
                    if self.stage.read(cx).active_fabushi_bot.is_some()
                        || self.stage.read(cx).is_bot_chat
                    {
                        self.append_outgoing_text("/new".to_string(), cx);
                    } else {
                        self.composer.update(cx, |c, ccx| {
                            c.clear();
                            c.is_input_focused = true;
                            ccx.notify();
                        });
                    }
                }
                ComposerOpenBotAddAction::AttachFiles
                | ComposerOpenBotAddAction::InsertSkillTrigger
                | ComposerOpenBotAddAction::LiveVoice
                | ComposerOpenBotAddAction::Formatting
                | ComposerOpenBotAddAction::EmojiPicker => {}
            }
        }
    }
}
