//! Outgoing text message dispatch, WebSocket inbound stream processing, ACK/PTS reconciliation,
//! and gap-recovery diff application for `AppShell`.

use std::sync::Arc;

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::SyncOutcome;
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_core::types::ChatId;
use gpui_telegram_proto::sync::{
    PtsUpdate, SyncGetDifferenceRequest, SyncGetDifferenceResponse, UpdateEvent,
};
use gpui_telegram_proto::ws::{WsClientFrame, WsServerFrame};

use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::peer_avatar_color;
use crate::views::app_shell::shell_state::reconcile_stage_message_list;
use crate::views::app_shell::shell_truth::{
    derive_initials, format_authoritative_timestamp, validate_selected_send_target,
};
use crate::views::chat_sidebar::DialogDeliveryStatus;
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel, ReplyReference,
};

impl AppShell {
    /// Synchronizes the pending offline outbox badge count on `WindowConnectingWidget`.
    pub(crate) fn sync_connecting_widget_outbox_count(&mut self) {
        let pending = self.client.outbox_worker().store().pending_count()
            + self.session_sync.pending_outgoing_nonces.len();
        self.window_runtime
            .connecting_widget
            .set_pending_outbox_count(pending);
    }

    /// Appends an optimistic outgoing text message to the stage/sidebar and dispatches `send_message_rich`,
    /// clearing any active composer draft for the chat.
    pub fn append_outgoing_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.append_outgoing_text_inner(text, true, None, cx);
    }

    /// Appends an optimistic outgoing text message while silently attaching structured
    /// `agent_context` (e.g. selected browser element locators) only to the AI prompt / server
    /// context payload, keeping the visible chat bubble clean and human-readable.
    pub fn append_outgoing_text_with_agent_context(
        &mut self,
        text: String,
        agent_context: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.append_outgoing_text_inner(text, true, agent_context, cx);
    }

    /// Appends an optimistic outgoing text message triggered outside the composer text input
    /// (e.g. ReplyKeyboard button, sticker/dice/GIF, inspector/profile bot command, `/start`),
    /// preserving any unsent user draft in the composer and local/server draft stores.
    pub fn append_non_composer_outgoing_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.append_outgoing_text_inner(text, false, None, cx);
    }

    fn append_outgoing_text_inner(
        &mut self,
        text: String,
        clear_composer_draft: bool,
        extra_agent_context: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.try_handle_local_vault_command(&text, cx) {
            return;
        }
        let verified_target = {
            let sb = self.sidebar.read(cx);
            let st = self.stage.read(cx);
            validate_selected_send_target(
                self.is_authenticated,
                self.session_sync.session_token.as_deref(),
                self.session_sync.user_id,
                sb,
                st,
            )
        };
        let Some(target) = verified_target else {
            return;
        };
        let active_chat_id = target.chat_id;
        let my_user_id = target.user_id;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };

        let msg_id = self.client.next_client_nonce();
        self.session_sync
            .pending_outgoing_nonces
            .insert(msg_id, active_chat_id);
        self.sync_connecting_widget_outbox_count();

        let peer_name = self.stage.read(cx).chat_title.clone();
        let my_name = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Me".to_string());
        let my_initials = derive_initials(&my_name);
        let my_color = peer_avatar_color(my_user_id);
        let now_ts = format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));

        let reply_ref: Option<ReplyReference> = if clear_composer_draft {
            let mut from_composer = None;
            self.composer.update(cx, |c, c_cx| {
                if let Some((rid, sender, snippet)) = c.replying_to.take() {
                    from_composer = Some(ReplyReference {
                        message_id: rid,
                        sender_name: sender,
                        snippet,
                    });
                }
                if c.bot_keyboard.single_use && !c.bot_keyboard.persistent {
                    c.is_bot_keyboard_open = false;
                }
                if c.bot_keyboard.force_reply && !c.bot_keyboard.has_markup() {
                    c.bot_keyboard.placeholder = None;
                    c.bot_keyboard.force_reply = false;
                }
                c_cx.notify();
            });
            let mut from_stage = None;
            self.stage.update(cx, |st, st_cx| {
                if let Some(pending) = st.pending_reply.take() {
                    from_stage = Some(pending);
                    st_cx.notify();
                }
            });
            from_composer.or(from_stage)
        } else {
            self.composer.update(cx, |c, c_cx| {
                if c.bot_keyboard.single_use && !c.bot_keyboard.persistent {
                    c.is_bot_keyboard_open = false;
                    c_cx.notify();
                }
            });
            None
        };
        let reply_to_id = reply_ref
            .as_ref()
            .and_then(|r| i64::try_from(r.message_id).ok())
            .filter(|&id| id > 0);
        let quote_text = reply_ref
            .as_ref()
            .map(|r| r.snippet.trim().to_string())
            .filter(|s| !s.is_empty());

        let (wire_text, proto_entities) =
            crate::views::stage::entities::parse_composer_markup_to_entities(&text);
        let rich_entities: Vec<_> = proto_entities
            .iter()
            .map(crate::views::stage::entities::proto_entity_to_rich)
            .collect();

        if self.try_dispatch_encrypted_outgoing_text(
            active_chat_id,
            my_user_id,
            wire_text.clone(),
            clear_composer_draft,
            reply_ref.clone(),
            cx,
        ) {
            return;
        }

        self.stage.update(cx, |st, st_cx| {
            let meta = st.message_meta.entry(msg_id).or_default();
            meta.timestamp_unix = chrono::Utc::now().timestamp();
            if !rich_entities.is_empty() {
                meta.entities = rich_entities;
            }
            st.add_message(MessageItemModel {
                id: msg_id,
                sender_id: my_user_id,
                sender_name: my_name.clone(),
                avatar_initials: my_initials,
                avatar_color: my_color,
                direction: MessageDirection::Outgoing,
                timestamp: now_ts.clone(),
                delivery_status: DeliveryStatus::Sending,
                reply_to: reply_ref.clone(),
                reactions: vec![],
                content: MessageContent::Text {
                    text: wire_text.clone(),
                    is_edited: false,
                },
                bot_keyboard: None,
                is_pinned: false,
            });
            st_cx.notify();
        });

        let (target_thread_id, active_thread_label) = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(active_chat_id) && !st.draft_side_chat {
                (
                    st.active_thread_id.clone(),
                    st.active_thread_label().map(str::to_string),
                )
            } else {
                (None, None)
            }
        };
        let is_side_chat_send = target_thread_id.is_some();
        if is_side_chat_send {
            self.composer.update(cx, |c, ccx| {
                c.set_side_chat_placeholder(active_thread_label);
                ccx.notify();
            });
        }

        let is_bot_dialog = {
            let sb = self.sidebar.read(cx);
            sb.bot_ids.contains(&active_chat_id)
                || sb
                    .dialogs
                    .iter()
                    .any(|d| d.id == active_chat_id && d.folder == "Bots")
        };
        let is_group_or_channel = self
            .session_sync
            .rich_chats_by_id
            .get(&active_chat_id)
            .is_some_and(|rc| rc.is_group || rc.is_channel)
            || self.sidebar.read(cx).dialogs.iter().any(|d| {
                d.id == active_chat_id
                    && (d.folder.eq_ignore_ascii_case("Groups")
                        || d.folder.eq_ignore_ascii_case("Channels"))
            })
            || (self.stage.read(cx).active_chat_id == Some(active_chat_id)
                && self.stage.read(cx).is_group_chat);
        if !is_side_chat_send {
            self.sidebar.update(cx, |sb, sb_cx| {
                if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == active_chat_id) {
                    d.last_message = super::shell_pts_updates::format_sidebar_preview(&wire_text);
                    d.timestamp = now_ts.clone();
                    d.delivery_status = DialogDeliveryStatus::Sending;
                }
                sb_cx.notify();
            });
        }

        // Clear any pending Main Chat draft for this chat upon sending from the composer
        if clear_composer_draft && !is_side_chat_send {
            self.session_sync
                .bump_draft_op_gen_and_clear_in_flight(active_chat_id);
            self.session_sync
                .last_draft_text_by_chat
                .insert(active_chat_id, String::new());
            self.session_sync
                .last_saved_draft_by_chat
                .remove(&active_chat_id);
            self.session_sync.draft_debounce_gen =
                self.session_sync.draft_debounce_gen.wrapping_add(1);
            self.sidebar
                .update(cx, |sb, _| sb.set_draft(active_chat_id, String::new()));
        }

        let send_as_peer_id = self
            .session_sync
            .send_as_peers
            .chosen(active_chat_id)
            .or_else(|| self.composer.read(cx).selected_send_as_peer_id);

        let fabushi_target = self.resolve_fabushi_bot_target(active_chat_id, cx);
        let local_ready = self.can_run_local_fabushi_turn(cx);
        let local_bootstrapping =
            fabushi_target.is_some() && !local_ready && self.is_local_fabushi_bootstrap_pending(cx);
        let run_local_fabushi = fabushi_target.is_some() && (local_ready || local_bootstrapping);
        let run_local_group = !run_local_fabushi
            && is_group_or_channel
            && self.should_run_local_group_orchestration(active_chat_id, cx);
        let skip_server_bot_reply = self.should_skip_server_bot_reply(active_chat_id, cx)
            || run_local_fabushi
            || run_local_group;

        let build_bot_prompt = || {
            let base = if let Some(ref r) = reply_ref {
                let snippet = r.snippet.trim();
                let sender = r.sender_name.trim();
                if !snippet.is_empty() {
                    format!(
                        "[Replying to {} (message #{}): \"{}\"]\n{}",
                        if sender.is_empty() { "message" } else { sender },
                        r.message_id,
                        snippet,
                        text
                    )
                } else {
                    text.clone()
                }
            } else {
                text.clone()
            };
            match extra_agent_context
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(ctx) => format!("{base}\n\n{ctx}"),
                None => base,
            }
        };

        // Local-First Fabushi Bot Side Chats (`旁聊`) are strictly locally isolated:
        // never POST them into the flat server Main Chat timeline (which has no side-chat column
        // and would otherwise concatenate Side Chat and Main Chat on the next history fetch).
        if let Some(ref tid) = target_thread_id {
            if let Some(target) = fabushi_target.clone().filter(|_| run_local_fabushi) {
                self.session_sync.pending_outgoing_nonces.remove(&msg_id);
                self.sync_connecting_widget_outbox_count();
                self.stage.update(cx, |st, st_cx| {
                    if st.is_viewing_thread(active_chat_id, Some(tid)) {
                        if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                            m.delivery_status = DeliveryStatus::Sent;
                        }
                    }
                    if let Some(hist) = st
                        .thread_messages
                        .get_mut(&(active_chat_id, tid.clone()))
                    {
                        if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                            m.delivery_status = DeliveryStatus::Sent;
                        }
                    }
                    st_cx.notify();
                });
                self.persist_side_chat_threads_for_chat(active_chat_id, cx);
                self.persist_side_chat_messages_for_thread(active_chat_id, tid, cx);
                let bot_prompt = build_bot_prompt();
                self.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                    active_chat_id,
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
            } else {
                self.session_sync
                    .pending_side_chat_nonces
                    .insert(msg_id, (active_chat_id, tid.clone()));
                self.persist_side_chat_threads_for_chat(active_chat_id, cx);
                self.persist_side_chat_messages_for_thread(active_chat_id, tid, cx);
            }
        }

        let active_topic_id = self.active_topic_id_for_chat(active_chat_id);
        let comment_target = self
            .stage
            .read(cx)
            .active_comments_thread
            .as_ref()
            .filter(|t| t.channel_chat_id == active_chat_id && t.discussion_chat_id > 0)
            .map(|t| {
                (
                    t.discussion_chat_id,
                    t.discussion_message_id,
                    t.post_message_id,
                )
            });
        let wire_chat_id = comment_target
            .map(|(dc, _, _)| dc)
            .unwrap_or(active_chat_id);
        let wire_reply_to = comment_target
            .and_then(|(_, dm, _)| (dm > 0).then_some(dm as i64))
            .or(reply_to_id);
        let wire_topic_id = if comment_target.is_some() {
            None
        } else {
            active_topic_id
        };
        let floating_tabs_base = if !skip_server_bot_reply {
            let base = self.collect_chat_floating_tabs_context(active_chat_id, cx);
            match (
                base,
                extra_agent_context
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(mut existing), Some(extra)) => {
                    if !existing.is_empty() {
                        existing.push_str("\n\n");
                    }
                    existing.push_str(extra);
                    Some(existing)
                }
                (None, Some(extra)) => Some(extra.to_string()),
                (other, None) => other,
            }
        } else {
            None
        };
        let floating_live_backends = if !skip_server_bot_reply {
            self.collect_chat_floating_tab_live_backends(active_chat_id, cx)
        } else {
            Vec::new()
        };
        {
            let mut http_req = RichSendMessageRequest {
                chat_id: wire_chat_id as i64,
                text: Some(wire_text.clone()),
                content: Some(gpui_telegram_proto::message::MessageContent::Text {
                    text: wire_text.clone(),
                    entities: proto_entities.clone(),
                }),
                entities: proto_entities,
                reply_to: wire_reply_to,
                quote_text,
                topic_id: wire_topic_id,
                client_nonce: Some(msg_id),
                forward_from_chat_id: None,
                forward_from_msg_id: None,
                silent: false,
                scheduled_at_ms: None,
                inline_keyboard: None,
                send_as_peer_id,
                skip_server_bot_reply,
                floating_tabs_context: floating_tabs_base.clone(),
                ..Default::default()
            };
            let sent_msg_id = msg_id;
            let sent_side_thread = target_thread_id.clone();
            let mut commit_ticket = self.session_sync.enqueue_chat_commit(active_chat_id);

            cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak_shell, app).await {
                    drop(commit_ticket);
                    return;
                }
                if !floating_live_backends.is_empty() {
                    let live_parts = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            let mut parts = Vec::new();
                            for (win_id, title, backend) in floating_live_backends {
                                if let Some(snap) =
                                    crate::views::app_shell::shell_floating_tabs::capture_live_backend_text_snapshot(
                                        backend,
                                    )
                                    .await
                                {
                                    parts.push(format!(
                                        "### Live Snapshot ({title}, window_id={win_id})\n{snap}"
                                    ));
                                }
                            }
                            parts
                        })
                        .await
                        .unwrap_or_default();
                    if !live_parts.is_empty() {
                        let mut merged = http_req.floating_tabs_context.take().unwrap_or_default();
                        if !merged.is_empty() {
                            merged.push_str("\n\n");
                        }
                        merged.push_str(&live_parts.join("\n\n"));
                        http_req.floating_tabs_context = Some(merged);
                    }
                }
                let commit_ticket = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        commit_ticket.wait_turn().await;
                        commit_ticket
                    })
                    .await
                    .ok();
                let res = fence
                    .client
                    .send_message_durable_with_token(&fence.token, fence.client_epoch, http_req)
                    .await;
                drop(commit_ticket);
                let is_e2ee_chat = weak_shell
                    .read_with(app, |shell, _| shell.is_e2ee_chat(active_chat_id))
                    .unwrap_or(false);
                if clear_composer_draft
                    && sent_side_thread.is_none()
                    && !is_e2ee_chat
                    && res.is_ok()
                    && fence.preflight_ui(&weak_shell, app).await
                {
                    let clear_draft = gpui_telegram_proto::contracts::DraftDto {
                        chat_id: active_chat_id as i64,
                        text: String::new(),
                        entities: Vec::new(),
                        reply_to_msg_id: None,
                        topic_id: active_topic_id,
                        date_ms: chrono::Utc::now().timestamp_millis(),
                    };
                    let _ = fence
                        .client
                        .save_draft_with_token(
                            &fence.token,
                            fence.client_epoch,
                            active_chat_id as i64,
                            &clear_draft,
                        )
                        .await;
                }
                let _ = weak_shell.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell.session_sync.pending_outgoing_nonces.remove(&sent_msg_id);
                    match res {
                        Ok(resp) => {
                            if clear_composer_draft && sent_side_thread.is_none() {
                                shell
                                    .client
                                    .local_store
                                    .set_draft(ChatId(active_chat_id as i64), None);
                            }
                            let server_id = u64::try_from(resp.message_id).unwrap_or(0);
                            if server_id > 0 {
                                shell
                                    .session_sync
                                    .resolved_outgoing_nonces
                                    .insert(sent_msg_id, server_id);
                            }
                            if let Some((_, _, post_mid)) = comment_target {
                                shell.open_comments_thread(active_chat_id, post_mid, cx);
                            } else {
                                shell.reconcile_outgoing_message(
                                    active_chat_id,
                                    sent_msg_id,
                                    server_id,
                                    DeliveryStatus::Sent,
                                    resp.pts,
                                    cx,
                                );
                            }
                            if let Some(secs) = shell
                                .session_sync
                                .chat_details_by_id
                                .get(&wire_chat_id)
                                .map(|d| d.slowmode_seconds)
                                .filter(|&s| s > 0)
                            {
                                if !shell.inspector.read(cx).viewer_is_admin {
                                    shell.arm_slowmode_timer(wire_chat_id, secs, cx);
                                }
                            }
                        }
                        Err(err) => {
                            shell.session_sync.pending_nonce_reactions.remove(&sent_msg_id);
                            let failed_side_thread = shell
                                .session_sync
                                .pending_side_chat_nonces
                                .remove(&sent_msg_id)
                                .map(|(_, tid)| tid)
                                .or_else(|| sent_side_thread.clone());
                            shell.stage.update(cx, |st, st_cx| {
                                let mut updated_visible = false;
                                if st.is_viewing_thread(
                                    active_chat_id,
                                    failed_side_thread.as_deref(),
                                ) {
                                    if let Some(m) =
                                        st.messages.iter_mut().find(|m| m.id == sent_msg_id)
                                    {
                                        m.delivery_status = DeliveryStatus::Failed;
                                        updated_visible = true;
                                    }
                                }
                                if let Some(ref tid) = failed_side_thread {
                                    if let Some(hist) = st
                                        .thread_messages
                                        .get_mut(&(active_chat_id, tid.clone()))
                                    {
                                        if let Some(m) =
                                            hist.iter_mut().find(|m| m.id == sent_msg_id)
                                        {
                                            m.delivery_status = DeliveryStatus::Failed;
                                        }
                                    }
                                } else if let Some(hist) = st.chat_histories.get_mut(&active_chat_id)
                                {
                                    if let Some(m) = hist.iter_mut().find(|m| m.id == sent_msg_id) {
                                        m.delivery_status = DeliveryStatus::Failed;
                                    }
                                }
                                if updated_visible {
                                    st.row_height_cache.rebuild_prefix_sums(&st.messages);
                                }
                                st_cx.notify();
                            });
                            if let Some(ref tid) = failed_side_thread {
                                shell.persist_side_chat_messages_for_thread(
                                    active_chat_id,
                                    tid,
                                    cx,
                                );
                            } else {
                                shell.sidebar.update(cx, |sb, sb_cx| {
                                    if let Some(d) =
                                        sb.dialogs.iter_mut().find(|d| d.id == active_chat_id)
                                    {
                                        d.delivery_status = DialogDeliveryStatus::Failed;
                                    }
                                    sb_cx.notify();
                                });
                            }
                            let err_s = err.to_string();
                            if let Some(wait_s) =
                                crate::views::boxes::modal_render_admin::parse_slowmode_retry_after_secs(&err_s)
                            {
                                shell.arm_slowmode_timer(wire_chat_id, wait_s, cx);
                            } else {
                                let err_text = format!(
                                    "{}: {}",
                                    tr_str(shell.active_lang_id(), "发送失败", "Message send failed"),
                                    err_s
                                );
                                if shell.stage.read(cx).active_chat_id == Some(active_chat_id) {
                                    shell.show_chat_toast(active_chat_id, err_text, 3500, cx);
                                }
                            }
                        }
                    }
                    shell.sync_connecting_widget_outbox_count();
                    cx.notify();
                });
            })
            .detach();
        }

        let is_ai_bot = !is_group_or_channel
            && (is_bot_dialog
                || self.is_chat_bot(active_chat_id, cx)
                || peer_name.contains("Autonomous Agent")
                || peer_name.contains("Bot"));

        if let Some(target) = fabushi_target.filter(|_| run_local_fabushi) {
            let bot_prompt = build_bot_prompt();
            self.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                active_chat_id,
                target_thread_id,
                target,
                None,
                bot_prompt,
                Vec::new(),
                Vec::new(),
                cx,
            );
        } else if run_local_group {
            self.dispatch_local_group_turn(
                active_chat_id,
                Some(msg_id),
                reply_to_id,
                text,
                Vec::new(),
                cx,
            );
        } else if is_ai_bot {
            let lang = self.active_lang_id();
            let thinking_txt =
                tr_str(lang, "AI 助手正在思考...", "Assistant is thinking...").to_string();
            if !is_side_chat_send {
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_typing(active_chat_id, Some(thinking_txt.clone()));
                    sb.set_bot_execution_state(active_chat_id, "working");
                    sb_cx.notify();
                });
            }
            self.stage.update(cx, |st, st_cx| {
                if st.is_viewing_thread(active_chat_id, target_thread_id.as_deref()) {
                    st.is_bot_chat = true;
                    st.set_bot_activity("thinking", Some(thinking_txt));
                    st_cx.notify();
                }
            });
        } else if is_group_or_channel {
            let has_cached_ai_bot = self
                .session_sync
                .chat_members_by_chat
                .get(&active_chat_id)
                .is_some_and(|mems| {
                    !self
                        .resolve_group_bot_members_from_items(active_chat_id, mems)
                        .0
                        .is_empty()
                });
            if has_cached_ai_bot {
                let lang = self.active_lang_id();
                let routing_txt =
                    tr_str(lang, "群助手正在思考...", "Agents are thinking...").to_string();
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_typing(active_chat_id, Some(routing_txt));
                    sb.set_bot_execution_state(active_chat_id, "working");
                    sb_cx.notify();
                });
            }
        }
    }

    /// Starts the session-fenced WebSocket inbound frame receiver loop upon authentication.
    pub fn start_ws_inbound_stream(&mut self, cx: &mut Context<Self>) {
        if self.session_sync.ws_stream_started {
            return;
        }
        self.session_sync.ws_stream_started = true;

        let stream_client = self.client.clone();
        let stream_auth_gen = self.session_sync.auth_generation;
        let mut frame_rx = stream_client.ws_channel.subscribe();

        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                match frame_rx.recv().await {
                    Ok(frame) => {
                        let keep_running = weak_shell
                            .update(app, |shell, cx| {
                                if !shell.is_authenticated
                                    || shell.session_sync.auth_generation != stream_auth_gen
                                    || !Arc::ptr_eq(&shell.client, &stream_client)
                                {
                                    if shell.session_sync.auth_generation == stream_auth_gen
                                        && Arc::ptr_eq(&shell.client, &stream_client)
                                    {
                                        shell.session_sync.ws_stream_started = false;
                                    }
                                    return false;
                                }
                                shell.handle_ws_server_frame(frame, cx);
                                true
                            })
                            .unwrap_or(false);
                        if !keep_running {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        let keep_running = weak_shell
                            .update(app, |shell, cx| {
                                if !shell.is_authenticated
                                    || shell.session_sync.auth_generation != stream_auth_gen
                                    || !Arc::ptr_eq(&shell.client, &stream_client)
                                {
                                    if shell.session_sync.auth_generation == stream_auth_gen
                                        && Arc::ptr_eq(&shell.client, &stream_client)
                                    {
                                        shell.session_sync.ws_stream_started = false;
                                    }
                                    return false;
                                }
                                eprintln!(
                                    "[ws-sync] WARN: WebSocket broadcast lagged by {skipped} frames; triggering PTS catch-up"
                                );
                                shell.window_runtime.connecting_widget.set_last_error(Some(
                                    format!("Catching up {skipped} missed events..."),
                                ));
                                if let Some(cid) = shell.stage.read(cx).active_chat_id {
                                    let chat_id = ChatId(cid as i64);
                                    let last_pts = shell.client.sync_coordinator.last_pts(chat_id);
                                    let req = SyncGetDifferenceRequest::new(chat_id, last_pts, 100);
                                    shell.client.ws_channel.send(WsClientFrame::Sync(req));
                                    shell.load_historical_messages(cid, cx);
                                }
                                shell.refresh_chats(cx);
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !keep_running {
                            break;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let _ = weak_shell.update(app, |shell, _| {
                            if shell.session_sync.auth_generation == stream_auth_gen
                                && Arc::ptr_eq(&shell.client, &stream_client)
                            {
                                shell.session_sync.ws_stream_started = false;
                            }
                        });
                        break;
                    }
                }
            }
            let _ = weak_shell.update(app, |shell, _| {
                if shell.session_sync.auth_generation == stream_auth_gen
                    && Arc::ptr_eq(&shell.client, &stream_client)
                {
                    shell.session_sync.ws_stream_started = false;
                }
            });
        })
        .detach();
    }

    /// Dispatches an inbound `WsServerFrame` from the WebSocket channel to the appropriate handler.
    pub fn handle_ws_server_frame(&mut self, frame: WsServerFrame, cx: &mut Context<Self>) {
        match frame {
            WsServerFrame::Ack {
                client_nonce,
                message_id,
                pts,
                ..
            } => {
                self.handle_ws_ack(client_nonce, message_id, pts, cx);
            }
            WsServerFrame::PtsPush(pts_update) => {
                self.handle_ws_pts_push(pts_update, cx);
            }
            WsServerFrame::SyncDiff(diff_response) => {
                self.handle_ws_sync_diff(diff_response, cx);
            }
            WsServerFrame::Update(update_event) => {
                if let Some(active_chat) = self.stage.read(cx).active_chat_id {
                    self.apply_update_event(ChatId(active_chat as i64), update_event, cx);
                } else {
                    self.apply_update_event(ChatId(0), update_event, cx);
                }
            }
            WsServerFrame::Pong { .. } => {}
            WsServerFrame::Error {
                code,
                message,
                details,
            } => {
                if code == 401 {
                    self.logout(cx);
                    self.auth_wizard.update(cx, |w, wcx| {
                        w.set_login_error(Some(
                            "Session expired (401). Please sign in again.".to_string(),
                        ));
                        wcx.notify();
                    });
                    return;
                }
                let lang = self.active_lang_id();
                let trimmed_msg = message.trim();
                let extra_detail = details
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty() && !trimmed_msg.contains(*d));
                let detail_body = match (trimmed_msg.is_empty(), extra_detail) {
                    (false, Some(d)) => format!("{trimmed_msg} ({d})"),
                    (false, None) => trimmed_msg.to_string(),
                    (true, Some(d)) => d.to_string(),
                    (true, None) => String::new(),
                };
                match code {
                    402 => {
                        let title = tr_str(
                            lang,
                            "额度不足或需要有效订阅，请前往订阅中心升级",
                            "Subscription or credits required — upgrade in Billing",
                        );
                        let toast = if detail_body.is_empty() {
                            title.to_string()
                        } else {
                            format!("{title}: {detail_body}")
                        };
                        self.show_non_chat_toast(toast, 4500, cx);
                    }
                    403 => {
                        let title = tr_str(lang, "权限不足", "Permission denied");
                        let toast = if detail_body.is_empty() {
                            title.to_string()
                        } else {
                            format!("{title}: {detail_body}")
                        };
                        self.show_non_chat_toast(toast, 3800, cx);
                    }
                    429 => {
                        let title = tr_str(
                            lang,
                            "请求过于频繁或已达速率上限，请稍后再试",
                            "Rate or quota limit exceeded — please wait before retrying",
                        );
                        let toast = if detail_body.is_empty() {
                            title.to_string()
                        } else {
                            format!("{title}: {detail_body}")
                        };
                        self.show_non_chat_toast(toast, 4200, cx);
                    }
                    500..=599 => {
                        let title = tr_str(lang, "服务端错误", "Server error");
                        let summary = if detail_body.is_empty() {
                            format!("{title} ({code})")
                        } else {
                            format!("{title} ({code}): {detail_body}")
                        };
                        self.window_runtime
                            .connecting_widget
                            .set_last_error(Some(summary.clone()));
                        self.show_non_chat_toast(summary, 4200, cx);
                    }
                    c if c >= 400 => {
                        let title = tr_str(lang, "实时通道错误", "Realtime error");
                        let toast = if detail_body.is_empty() {
                            format!("{title} ({c})")
                        } else {
                            format!("{title} ({c}): {detail_body}")
                        };
                        self.show_non_chat_toast(toast, 3600, cx);
                    }
                    _ => {}
                }
                cx.notify();
            }
        }
    }

    /// Reconciles an optimistic outgoing `local_id` to authoritative `server_id`, updating stage/sidebar and flushing queued reactions.
    pub fn reconcile_outgoing_message(
        &mut self,
        chat_id: u64,
        local_id: u64,
        server_id: u64,
        min_status: DeliveryStatus,
        pts: u64,
        cx: &mut Context<Self>,
    ) {
        if pts > 0 {
            self.client
                .sync_coordinator
                .set_pts(ChatId(chat_id as i64), pts);
        }
        let side_chat_tid = self
            .session_sync
            .pending_side_chat_nonces
            .remove(&local_id)
            .filter(|(cid, _)| *cid == chat_id)
            .map(|(_, tid)| tid)
            .or_else(|| {
                let st = self.stage.read(cx);
                if server_id > 0 {
                    if let Some(tid) = st.side_chat_server_msg_owners.get(&(chat_id, server_id)) {
                        return Some(tid.clone());
                    }
                }
                st.thread_messages
                    .iter()
                    .find(|((cid, _), msgs)| {
                        *cid == chat_id
                            && msgs
                                .iter()
                                .any(|m| m.id == local_id || (server_id > 0 && m.id == server_id))
                    })
                    .map(|((_, tid), _)| tid.clone())
            });

        if let Some(tid) = side_chat_tid {
            self.stage.update(cx, |st, st_cx| {
                let mut changed = false;
                let mut remapped = false;
                if server_id > 0 {
                    st.side_chat_server_msg_owners
                        .insert((chat_id, server_id), tid.clone());
                }
                if st.is_viewing_thread(chat_id, Some(&tid))
                    && reconcile_stage_message_list(
                        &mut st.messages,
                        local_id,
                        server_id,
                        min_status,
                    )
                {
                    st.remap_message_id(local_id, server_id);
                    st.row_height_cache.rebuild_prefix_sums(&st.messages);
                    changed = true;
                    remapped = true;
                }
                if let Some(history) = st.thread_messages.get_mut(&(chat_id, tid.clone())) {
                    if reconcile_stage_message_list(history, local_id, server_id, min_status)
                        && !remapped
                    {
                        st.remap_message_id(local_id, server_id);
                    }
                }
                if changed {
                    st_cx.notify();
                }
            });
            self.persist_side_chat_messages_for_thread(chat_id, &tid, cx);
            if server_id > 0 {
                if let Some(queued) = self.session_sync.pending_nonce_reactions.remove(&local_id) {
                    for (emoji, is_added) in queued {
                        self.dispatch_reaction_mutation(chat_id, server_id, emoji, is_added, cx);
                    }
                }
            }
            cx.notify();
            return;
        }

        self.stage.update(cx, |st, st_cx| {
            let mut changed = false;
            let mut remapped = false;
            if st.is_viewing_main_chat(chat_id)
                && reconcile_stage_message_list(&mut st.messages, local_id, server_id, min_status)
            {
                st.remap_message_id(local_id, server_id);
                st.row_height_cache.rebuild_prefix_sums(&st.messages);
                changed = true;
                remapped = true;
            }
            if let Some(history) = st.chat_histories.get_mut(&chat_id) {
                if reconcile_stage_message_list(history, local_id, server_id, min_status)
                    && !remapped
                {
                    st.remap_message_id(local_id, server_id);
                }
            }
            if changed {
                st_cx.notify();
            }
        });
        self.client
            .local_store
            .remap_local_message_anchor(chat_id, local_id, server_id);
        let confirmed_meta = {
            let st = self.stage.read(cx);
            let target_id = if server_id > 0 { server_id } else { local_id };
            let found = if st.is_viewing_main_chat(chat_id) {
                st.messages.iter().find(|m| m.id == target_id)
            } else {
                None
            }
            .or_else(|| {
                st.chat_histories
                    .get(&chat_id)
                    .and_then(|h| h.iter().find(|m| m.id == target_id))
            });
            let is_latest = st.is_latest_message_in_chat(chat_id, target_id);
            found.map(|m| {
                let text_opt = match &m.content {
                    MessageContent::Text { text, .. } => Some(text.clone()),
                    _ => None,
                };
                (m.sender_id, m.is_outgoing(), is_latest, text_opt)
            })
        };
        let msg_is_outgoing = confirmed_meta.as_ref().map_or(true, |(_, out, _, _)| *out);
        let msg_is_latest = confirmed_meta.as_ref().map_or(true, |(_, _, lat, _)| *lat);
        if msg_is_outgoing && msg_is_latest {
            self.sidebar.update(cx, |sb, sb_cx| {
                if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                    d.delivery_status = match min_status {
                        DeliveryStatus::Read => DialogDeliveryStatus::Read,
                        DeliveryStatus::Failed => DialogDeliveryStatus::Failed,
                        DeliveryStatus::Sending => DialogDeliveryStatus::Sending,
                        DeliveryStatus::Sent => DialogDeliveryStatus::Sent,
                    };
                }
                sb_cx.notify();
            });
        }
        if server_id > 0 {
            if let Some((sender_id, is_out, is_latest, Some(text))) = confirmed_meta {
                let now_ms = chrono::Utc::now().timestamp_millis();
                self.client.local_store.upsert_cached_historical_message(
                    chat_id,
                    gpui_telegram_client::HistoricalMessage {
                        message_id: server_id,
                        sender_id,
                        text: text.clone(),
                        content: None,
                        date: Some(now_ms),
                        reply_to: None,
                        is_outgoing: Some(is_out),
                        reply_to_info: None,
                        reactions: Vec::new(),
                        ttl_seconds: None,
                        expires_at_ms: None,
                        send_as_peer_id: None,
                        reactions_authoritative: false,
                        ..Default::default()
                    },
                );
                if is_latest {
                    self.client.local_store.update_cached_dialog_preview(
                        chat_id,
                        super::shell_pts_updates::format_sidebar_preview(&text),
                        now_ms,
                        None,
                    );
                }
            }
            if let Some(queued) = self.session_sync.pending_nonce_reactions.remove(&local_id) {
                for (emoji, is_added) in queued {
                    self.dispatch_reaction_mutation(chat_id, server_id, emoji, is_added, cx);
                }
            }
        }
        cx.notify();
    }

    fn handle_ws_ack(
        &mut self,
        client_nonce: u64,
        message_id: i64,
        pts: u64,
        cx: &mut Context<Self>,
    ) {
        let tracked_chat = self
            .session_sync
            .pending_outgoing_nonces
            .remove(&client_nonce);
        self.sync_connecting_widget_outbox_count();
        let server_id = u64::try_from(message_id).unwrap_or(0);
        if server_id > 0 {
            self.session_sync
                .resolved_outgoing_nonces
                .insert(client_nonce, server_id);
        }
        if let Some(cid) = tracked_chat.or(self.stage.read(cx).active_chat_id) {
            self.reconcile_outgoing_message(
                cid,
                client_nonce,
                server_id,
                DeliveryStatus::Sent,
                pts,
                cx,
            );
        }
    }

    fn handle_ws_pts_push(&mut self, pts_update: PtsUpdate, cx: &mut Context<Self>) {
        let chat_id = pts_update.chat_id;
        match self.client.sync_coordinator.evaluate_update(&pts_update) {
            SyncOutcome::Contiguous => {
                self.apply_update_event_with_pts(
                    chat_id,
                    Some(pts_update.pts),
                    pts_update.event,
                    cx,
                );
                let drained = self
                    .client
                    .sync_coordinator
                    .drain_contiguous_buffer(chat_id);
                for buffered in drained {
                    self.apply_update_event_with_pts(
                        chat_id,
                        Some(buffered.pts),
                        buffered.event,
                        cx,
                    );
                }
            }
            SyncOutcome::Duplicate => {}
            SyncOutcome::GapDetected { last_seen, .. } => {
                self.client.sync_coordinator.buffer_gap_update(pts_update);
                let req = SyncGetDifferenceRequest::new(chat_id, last_seen, 100);
                self.client.ws_channel.send(WsClientFrame::Sync(req));
            }
        }
    }

    fn handle_ws_sync_diff(&mut self, diff: SyncGetDifferenceResponse, cx: &mut Context<Self>) {
        let chat_id = diff.chat_id;
        let diff_pts = diff.pts.max(diff.current_pts);
        let diff_pts_opt = (diff_pts > 0).then_some(diff_pts);

        for msg in diff.new_messages {
            self.apply_update_event_with_pts(
                chat_id,
                diff_pts_opt,
                UpdateEvent::NewMessage(msg),
                cx,
            );
        }

        for update in diff.other_updates {
            self.apply_update_event_with_pts(chat_id, None, update, cx);
        }

        for pts_up in diff.updates {
            let cid = if pts_up.chat_id.0 > 0 {
                pts_up.chat_id
            } else {
                chat_id
            };
            self.apply_update_event_with_pts(cid, Some(pts_up.pts), pts_up.event, cx);
        }

        self.client.sync_coordinator.set_pts(chat_id, diff_pts);

        if diff.has_more {
            let req = SyncGetDifferenceRequest::new(chat_id, diff_pts, 100);
            self.client.ws_channel.send(WsClientFrame::Sync(req));
        } else {
            let drained = self
                .client
                .sync_coordinator
                .drain_contiguous_buffer(chat_id);
            for buffered in drained {
                self.apply_update_event_with_pts(chat_id, Some(buffered.pts), buffered.event, cx);
            }
        }
        cx.notify();
    }
}
