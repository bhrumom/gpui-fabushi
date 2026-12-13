//! First-Class Bot Interactive UX Shell Orchestration (`TD-F63`, `TD-F64`, `TD-F67`..`TD-F71`).
//!
//! Houses real inline callback dispatch, `ReplyKeyboardMarkup`/`Remove`/`ForceReply` application,
//! group `/cmd@bot` command aggregation, debounced live `@bot <query>` inline result fetching &
//! `ExtendedSendMessageRequest` dispatch (`"via @bot"`), and the BotFather Developer Console opener.

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::m2_dtos::{
    ChosenInlineResultReportRequest, ExtendedSendMessageRequest, InlineBotQueryRequest,
    InlineBotResultItemDto,
};
use gpui_telegram_proto::message::{MessageContent as ProtoMessageContent, ReplyMarkup};

use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::{peer_avatar_color, resolve_active_target_chat_id};
use crate::views::app_shell::shell_truth::{
    derive_initials, format_authoritative_timestamp, is_safe_inline_external_url,
    proto_keyboard_to_stage,
};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::canonical_composer::BotSlashCommandItem;
use crate::views::composer::bot_keyboard::proto_reply_keyboard_to_composer;
use crate::views::composer::inline_bot_popup::inline_bot_result_to_proto_message;
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};

impl AppShell {
    /// Resolves a bot's `@username` (without leading `@`) by `bot_user_id` across all local bot caches.
    pub fn resolve_bot_username_by_id(&self, bot_id: i64) -> Option<String> {
        if bot_id <= 0 {
            return None;
        }
        if bot_id == gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID {
            return Some("BotFather".to_string());
        }
        if bot_id == gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USER_ID {
            return Some(gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USERNAME.to_string());
        }
        self.miniapps
            .bot_profiles_cache
            .values()
            .find(|p| p.bot.bot_user_id == bot_id)
            .map(|p| p.bot.username.clone())
            .or_else(|| {
                self.miniapps
                    .my_bots
                    .iter()
                    .chain(self.miniapps.attach_menu_bots.iter())
                    .find(|b| b.bot_user_id == bot_id)
                    .map(|b| b.username.clone())
            })
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|fb| fb.bot_user_id == bot_id)
                    .map(|fb| fb.username.clone())
            })
            .or_else(|| {
                self.session_sync
                    .rich_chats_by_id
                    .values()
                    .find(|rc| rc.peer_user_id == Some(bot_id as u64))
                    .and_then(|rc| rc.peer_username.clone().or_else(|| rc.username.clone()))
            })
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
    }

    /// Resolves a bot's `bot_user_id` by `@username` across all local bot caches.
    pub fn resolve_bot_id_by_username(&self, username: &str) -> Option<i64> {
        let clean = username.trim().trim_start_matches('@');
        if clean.is_empty() {
            return None;
        }
        if clean.eq_ignore_ascii_case("BotFather") {
            return Some(gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID);
        }
        if clean.eq_ignore_ascii_case(gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USERNAME) {
            return Some(gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USER_ID);
        }
        self.miniapps
            .bot_profiles_cache
            .get(&clean.to_ascii_lowercase())
            .map(|p| p.bot.bot_user_id)
            .filter(|&id| id > 0)
            .or_else(|| {
                self.miniapps
                    .my_bots
                    .iter()
                    .chain(self.miniapps.attach_menu_bots.iter())
                    .find(|b| b.username.eq_ignore_ascii_case(clean))
                    .map(|b| b.bot_user_id)
                    .filter(|&id| id > 0)
            })
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|fb| fb.username.eq_ignore_ascii_case(clean))
                    .map(|fb| fb.bot_user_id)
                    .filter(|&id| id > 0)
            })
    }

    /// Aggregates registered `/` commands from all bot members present in a group chat
    /// so typing `/cmd@bot` filters & inserts `/{cmd}@{bot_username} ` cleanly.
    pub fn collect_group_bot_slash_commands(
        &self,
        chat_id: u64,
        lang: &str,
    ) -> Vec<BotSlashCommandItem> {
        let Some(members) = self.session_sync.chat_members_by_chat.get(&chat_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::<(String, String)>::new();
        for m in members {
            if !m.is_bot {
                continue;
            }
            let uname_from_member = m
                .username
                .as_deref()
                .map(|s| s.trim().trim_start_matches('@').to_string())
                .filter(|s| !s.is_empty());
            let bot_entry = self
                .miniapps
                .bot_profiles_cache
                .values()
                .map(|p| &p.bot)
                .chain(self.miniapps.my_bots.iter())
                .chain(self.miniapps.attach_menu_bots.iter())
                .find(|b| {
                    b.bot_user_id == m.user_id as i64
                        || uname_from_member
                            .as_deref()
                            .is_some_and(|u| b.username.eq_ignore_ascii_case(u))
                });
            let bot_username = bot_entry
                .map(|b| b.username.trim().trim_start_matches('@').to_string())
                .filter(|s| !s.is_empty())
                .or(uname_from_member)
                .unwrap_or_default();
            if bot_username.is_empty() {
                continue;
            }
            let display = bot_entry
                .map(|b| b.display_name.clone())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| m.first_name.clone())
                .unwrap_or_else(|| bot_username.clone());
            let initials = {
                let d = derive_initials(&display);
                if d.is_empty() { "BT".to_string() } else { d }
            };
            let color = peer_avatar_color(m.user_id.max(1));
            let mut cmds: Vec<(String, String)> = bot_entry
                .map(|b| {
                    b.commands
                        .iter()
                        .map(|c| (c.command.clone(), c.description.clone()))
                        .collect()
                })
                .unwrap_or_default();
            if cmds.is_empty()
                && (m.user_id == gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USER_ID as u64
                    || bot_username.eq_ignore_ascii_case(
                        gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USERNAME,
                    ))
            {
                cmds.push((
                    "recommend".to_string(),
                    tr_str(lang, "推荐公开上架内容", "Recommend published creations").to_string(),
                ));
                cmds.push((
                    "help".to_string(),
                    tr_str(lang, "查看创作工作室帮助", "Creator Studio help").to_string(),
                ));
            }
            for (raw_cmd, desc) in cmds {
                let clean = raw_cmd.trim().trim_start_matches('/').to_string();
                if clean.is_empty() {
                    continue;
                }
                if seen.insert((
                    clean.to_ascii_lowercase(),
                    bot_username.to_ascii_lowercase(),
                )) {
                    out.push(BotSlashCommandItem {
                        command: clean,
                        description: desc,
                        bot_username: bot_username.clone(),
                        avatar_initials: initials.clone(),
                        avatar_color: color,
                    });
                }
            }
        }
        out
    }
}

impl AppShell {
    /// Applies an incoming message's `ReplyMarkup` (`ReplyKeyboard`, `ReplyKeyboardRemove`, `ForceReply`)
    /// to per-chat state and `CanonicalComposer` (honoring `selective`, `resize`, `one_time`, `persistent`,
    /// `input_field_placeholder`, and `ForceReply` auto-reply-arm + focus).
    pub fn apply_message_reply_markup(
        &mut self,
        chat_u64: u64,
        msg_id: u64,
        sender_name: &str,
        snippet: &str,
        markup: &ReplyMarkup,
        is_targeted_to_me: bool,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.stage.read(cx).active_chat_id == Some(chat_u64);
        match markup {
            ReplyMarkup::InlineKeyboard(_) => {}
            ReplyMarkup::ReplyKeyboard(rk) => {
                if rk.selective && !is_targeted_to_me {
                    return;
                }
                let (rows, flags_mask, placeholder) = proto_reply_keyboard_to_composer(rk);
                self.session_sync
                    .reply_markup_by_chat
                    .insert(chat_u64, markup.clone());
                if is_active {
                    self.composer.update(cx, |c, ccx| {
                        c.set_bot_reply_keyboard(rows, flags_mask, placeholder);
                        c.bot_keyboard.selective = rk.selective;
                        ccx.notify();
                    });
                }
            }
            ReplyMarkup::ReplyKeyboardRemove(rem) => {
                if rem.selective && !is_targeted_to_me {
                    return;
                }
                self.session_sync.reply_markup_by_chat.remove(&chat_u64);
                if is_active {
                    self.composer.update(cx, |c, ccx| {
                        c.clear_bot_reply_keyboard();
                        ccx.notify();
                    });
                }
            }
            ReplyMarkup::ForceReply(fr) => {
                if fr.selective && !is_targeted_to_me {
                    return;
                }
                self.session_sync
                    .reply_markup_by_chat
                    .insert(chat_u64, markup.clone());
                if is_active {
                    let focus_ok = self.can_focus_chat_composer(cx);
                    self.composer.update(cx, |c, ccx| {
                        c.begin_reply(
                            msg_id,
                            sender_name.to_string(),
                            snippet.chars().take(80).collect(),
                        );
                        c.bot_keyboard.force_reply = true;
                        c.bot_keyboard.selective = fr.selective;
                        if fr.input_field_placeholder.is_some() {
                            c.bot_keyboard.placeholder = fr.input_field_placeholder.clone();
                        }
                        c.is_input_focused = focus_ok;
                        ccx.notify();
                    });
                }
            }
        }
    }

    /// Dispatches a genuine Telegram Bot API inline callback query via `POST /api/v1/chats/{chat_id}/callback`
    /// (`send_chat_callback_with_token`), tracking per-button pending spinner state and NEVER leaking
    /// raw `callback_data` or button labels as visible chat messages.
    pub fn dispatch_real_bot_callback(
        &mut self,
        cid: u64,
        msg_id: u64,
        data: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = data.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if let Some(rest) = trimmed.strip_prefix("fabushi_proactive:") {
            self.handle_proactive_callback_button(cid, msg_id, rest.to_string(), cx);
            return;
        }
        if self.session_sync.session_token.is_none() {
            return;
        }
        // Server's `/callback` handler unconditionally runs cloud `handle_ai_bot_reply` for any
        // `data` starting with `/`. Intercept Local-First Fabushi bots locally so clicking an
        // inline slash command button NEVER silently triggers a cloud turn behind `• 本机`.
        if trimmed.starts_with('/') {
            if let Some(target) = self.resolve_fabushi_bot_target(cid, cx) {
                if self.can_run_local_fabushi_turn(cx) || self.is_local_fabushi_bootstrap_pending(cx)
                {
                    let lang = self.active_lang_id().to_string();
                    if self.stage.read(cx).active_chat_id == Some(cid) {
                        let toast = if lang.starts_with("zh") {
                            format!("已在本机执行 {trimmed}")
                        } else {
                            format!("Running {trimmed} locally")
                        };
                        self.show_chat_toast(cid, toast, 2200, cx);
                    }
                    let target_thread_id = {
                        let st = self.stage.read(cx);
                        if st.active_chat_id == Some(cid) && !st.draft_side_chat {
                            st.active_thread_id.clone()
                        } else {
                            None
                        }
                    };
                    self.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                        cid,
                        target_thread_id,
                        target,
                        None,
                        trimmed,
                        Vec::new(),
                        Vec::new(),
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let spinner_key = (msg_id, trimmed.clone());
        self.stage.update(cx, |st, st_cx| {
            st.pending_callback_buttons.insert(spinner_key.clone());
            st_cx.notify();
        });
        let data_for_task = trimmed.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                let _ = weak.update(app, |shell, cx| {
                    shell.stage.update(cx, |st, scx| {
                        st.pending_callback_buttons.remove(&spinner_key);
                        scx.notify();
                    });
                });
                return;
            }
            let res = fence
                .client
                .send_chat_callback_with_token(
                    &fence.token,
                    fence.client_epoch,
                    cid as i64,
                    msg_id as i64,
                    &data_for_task,
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(result) => {
                        let has_inline_kb_update = result.inline_keyboard.is_some();
                        let updated_kb = result
                            .inline_keyboard
                            .as_deref()
                            .and_then(proto_keyboard_to_stage);
                        let updated_txt = result.updated_text.clone();
                        let clear_now = result.toast.is_some()
                            || updated_txt.is_some()
                            || has_inline_kb_update
                            || result.companion_chat_id.is_some();
                        shell.stage.update(cx, |st, st_cx| {
                            if clear_now {
                                st.pending_callback_buttons.remove(&spinner_key);
                            }
                            if updated_txt.is_some() || has_inline_kb_update {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                                    if let Some(ref new_txt) = updated_txt {
                                        if let MessageContent::Text {
                                            ref mut text,
                                            ref mut is_edited,
                                        } = m.content
                                        {
                                            *text = new_txt.clone();
                                            *is_edited = true;
                                        }
                                    }
                                    if has_inline_kb_update {
                                        m.bot_keyboard = updated_kb.clone();
                                    }
                                }
                                if let Some(hist) = st.chat_histories.get_mut(&cid) {
                                    if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                        if let Some(ref new_txt) = updated_txt {
                                            if let MessageContent::Text {
                                                ref mut text,
                                                ref mut is_edited,
                                            } = m.content
                                            {
                                                *text = new_txt.clone();
                                                *is_edited = true;
                                            }
                                        }
                                        if has_inline_kb_update {
                                            m.bot_keyboard = updated_kb.clone();
                                        }
                                    }
                                }
                                st.row_heights_probe.borrow_mut().remove(&msg_id);
                                st.row_height_cache.measured_heights.remove(&msg_id);
                                st.row_height_cache.mark_dirty();
                            }
                            st_cx.notify();
                        });
                        if let Some(ref toast) = result.toast {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, toast, 2400, cx);
                            }
                        }
                        if let Some(next_cid) = result
                            .companion_chat_id
                            .filter(|&id| id > 0 && id as u64 != cid)
                        {
                            let title = result
                                .companion_bot
                                .as_ref()
                                .map(|b| b.display_name.clone());
                            shell.open_or_select_chat(next_cid as u64, title, true, cx);
                        } else if shell.stage.read(cx).active_chat_id == Some(cid)
                            && (result.reply_message_id.is_some()
                                || result.system_message.is_some()
                                || result.app.is_some())
                        {
                            shell.load_historical_messages(cid, cx);
                        }
                        if result.app.is_some()
                            || result.companion_bot.is_some()
                            || data_for_task.contains("newbot")
                            || data_for_task.contains("newapp")
                            || data_for_task.contains("deleteapp")
                        {
                            shell.refresh_miniapps_catalog(None, cx);
                            shell.refresh_chats(cx);
                        }
                    }
                    Err(e) => {
                        shell.stage.update(cx, |st, st_cx| {
                            st.pending_callback_buttons.remove(&spinner_key);
                            st_cx.notify();
                        });
                        if shell.stage.read(cx).active_chat_id == Some(cid) {
                            shell.show_chat_toast(cid, format!("Callback failed: {}", e), 2400, cx);
                        }
                    }
                }
                cx.notify();
            });
            // 10s safety timeout so pending spinner never hangs indefinitely if a third-party bot never calls answerCallbackQuery
            app.background_executor()
                .timer(std::time::Duration::from_secs(10))
                .await;
            let _ = weak.update(app, |shell, cx| {
                shell.stage.update(cx, |st, st_cx| {
                    if st.pending_callback_buttons.remove(&spinner_key) {
                        st_cx.notify();
                    }
                });
            });
        })
        .detach();
    }
}

impl AppShell {
    /// Debounced (300ms for new queries, 0ms for pagination) inline `@bot <query>` fetcher.
    pub fn handle_inline_bot_query_fetch(
        &mut self,
        bot_username: String,
        query: String,
        offset: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        if active_chat.is_some_and(|cid| self.is_e2ee_chat(cid)) {
            self.composer.update(cx, |c, ccx| {
                c.inline_bot_loading = false;
                ccx.notify();
            });
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        self.session_sync.inline_query_debounce_gen =
            self.session_sync.inline_query_debounce_gen.wrapping_add(1);
        let debounce_gen = self.session_sync.inline_query_debounce_gen;
        let append = offset.is_some();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !append {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(300))
                    .await;
            }
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let still_current = weak
                .read_with(app, |s, _| {
                    s.session_sync.inline_query_debounce_gen == debounce_gen
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let req = InlineBotQueryRequest {
                bot_username: bot_username.clone(),
                query: query.clone(),
                chat_id: active_chat.map(|id| id as i64),
                offset,
                limit: Some(25),
            };
            let res = fence.client.query_inline_bot(&req).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.session_sync.inline_query_debounce_gen != debounce_gen
                {
                    return;
                }
                match res {
                    Ok(resp) => {
                        shell.composer.update(cx, |c, ccx| {
                            c.apply_inline_bot_results(&bot_username, &query, resp, append);
                            ccx.notify();
                        });
                    }
                    Err(_) => {
                        shell.composer.update(cx, |c, ccx| {
                            c.inline_bot_loading = false;
                            ccx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends a chosen inline-bot result via `POST /api/v1/messages` (`send_message_extended`)
    /// with `via_bot_id`, `inline_result_id`, and `inline_query` so `"via @bot"` attribution renders cleanly.
    pub fn handle_inline_bot_result_choose(
        &mut self,
        bot_username: String,
        query_id: Option<String>,
        query: String,
        item: InlineBotResultItemDto,
        cx: &mut Context<Self>,
    ) {
        let Some(cid) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) else {
            return;
        };
        if self.block_if_e2ee_plaintext_unsupported(
            cid,
            "端到端加密私密聊天不支持发送未加密的内联机器人消息",
            "Unencrypted inline bot messages are disabled in E2EE Secret Chats",
            cx,
        ) {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let my_uid = self.session_sync.user_id.unwrap_or(0);
        let my_name = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Me".to_string());
        let my_initials = derive_initials(&my_name);
        let my_color = peer_avatar_color(my_uid.max(1));
        let now_ts = format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));

        let (proto_content, fallback_text, proto_kb) = inline_bot_result_to_proto_message(&item);
        let stage_kb = proto_kb.as_deref().and_then(proto_keyboard_to_stage);
        let resolved_bot_id = self.resolve_bot_id_by_username(&bot_username);
        let clean_bot_uname = bot_username.trim().trim_start_matches('@').to_string();

        let reply_to_id = self.composer.update(cx, |c, ccx| {
            let rid = c
                .replying_to
                .take()
                .and_then(|(id, _, _)| i64::try_from(id).ok())
                .filter(|&id| id > 0);
            c.clear();
            ccx.notify();
            rid
        });
        let topic_id = self.session_sync.active_topic_by_chat.get(&cid).copied();
        let nonce = self.client.next_client_nonce();
        self.session_sync.pending_outgoing_nonces.insert(nonce, cid);

        let stage_content = match &proto_content {
            ProtoMessageContent::Location(loc) => MessageContent::Location {
                latitude: loc.latitude,
                longitude: loc.longitude,
                title: "Location".to_string(),
                address: String::new(),
            },
            ProtoMessageContent::Venue(v) => MessageContent::Location {
                latitude: v.latitude,
                longitude: v.longitude,
                title: v.title.clone(),
                address: v.address.clone(),
            },
            _ => MessageContent::Text {
                text: fallback_text.clone(),
                is_edited: false,
            },
        };
        let optimistic = MessageItemModel {
            id: nonce,
            sender_id: my_uid,
            sender_name: my_name,
            avatar_initials: if my_initials.is_empty() {
                "ME".into()
            } else {
                my_initials
            },
            avatar_color: my_color,
            direction: MessageDirection::Outgoing,
            timestamp: now_ts,
            delivery_status: DeliveryStatus::Sending,
            reply_to: None,
            reactions: Vec::new(),
            content: stage_content,
            bot_keyboard: stage_kb,
            is_pinned: false,
        };
        self.stage.update(cx, |st, st_cx| {
            let meta = st.message_meta.entry(nonce).or_default();
            meta.timestamp_unix = chrono::Utc::now().timestamp();
            meta.via_bot_id = resolved_bot_id;
            meta.via_bot_username = Some(clean_bot_uname.clone());
            st.add_message(optimistic);
            st_cx.notify();
        });

        let result_id = item.id.clone();
        let query_for_req = query.clone();
        let bot_uname_for_task = clean_bot_uname.clone();
        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let via_bot_id = match resolved_bot_id {
                Some(id) => Some(id),
                None => fence
                    .client
                    .get_bot_public_profile_with_token(
                        &fence.token,
                        fence.client_epoch,
                        &bot_uname_for_task,
                    )
                    .await
                    .ok()
                    .map(|p| p.bot.bot_user_id)
                    .filter(|&id| id > 0),
            };
            let req = ExtendedSendMessageRequest {
                chat_id: cid as i64,
                text: Some(fallback_text),
                content: Some(proto_content),
                reply_to: reply_to_id,
                topic_id,
                client_nonce: Some(nonce),
                inline_keyboard: proto_kb,
                via_bot_id,
                inline_result_id: Some(result_id.clone()),
                inline_query: Some(query_for_req.clone()),
                skip_server_bot_reply,
                ..ExtendedSendMessageRequest::default()
            };
            let res = fence.client.send_message_extended(&req).await;
            // Server automatically records chosen_inline_result when via_bot_id AND inline_result_id are set;
            // only call report_chosen_inline_result when via_bot_id could not be resolved!
            if res.is_ok() && via_bot_id.is_none() {
                let _ = fence
                    .client
                    .report_chosen_inline_result(&ChosenInlineResultReportRequest {
                        bot_username: bot_uname_for_task.clone(),
                        query_id,
                        result_id,
                        query: query_for_req,
                        inline_message_id: None,
                        chat_id: Some(cid as i64),
                    })
                    .await;
            }
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(ack) => {
                        let sid = u64::try_from(ack.message_id).unwrap_or(0);
                        shell.stage.update(cx, |st, st_cx| {
                            if let Some(m) = st.messages.iter_mut().find(|m| m.id == nonce) {
                                if sid > 0 {
                                    m.id = sid;
                                }
                                m.delivery_status = DeliveryStatus::Sent;
                            }
                            if sid > 0 {
                                let prev_meta = st.message_meta.remove(&nonce).unwrap_or_default();
                                let entry = st.message_meta.entry(sid).or_insert(prev_meta);
                                entry.via_bot_id =
                                    ack.via_bot_id.or(via_bot_id).or(entry.via_bot_id);
                                entry.via_bot_username = Some(bot_uname_for_task.clone());
                            }
                            st_cx.notify();
                        });
                        if sid > 0 {
                            shell.session_sync.pending_outgoing_nonces.remove(&nonce);
                            shell
                                .session_sync
                                .resolved_outgoing_nonces
                                .insert(nonce, sid);
                        }
                    }
                    Err(err) => {
                        shell.stage.update(cx, |st, st_cx| {
                            if let Some(m) = st.messages.iter_mut().find(|m| m.id == nonce) {
                                m.delivery_status = DeliveryStatus::Failed;
                            }
                            st_cx.notify();
                        });
                        shell.show_chat_toast(
                            cid,
                            format!("Inline send failed: {}", err),
                            2600,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl AppShell {
    /// Handles inline query `switch_pm` / `button` CTA (opens bot DM or safe MiniApp WebView).
    pub fn handle_inline_bot_switch_pm(
        &mut self,
        bot_username: String,
        param: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref p) = param {
            if let Some(url) = p.strip_prefix("web_app:") {
                if !self.try_handle_or_swallow_apple_deep_link(url, false, cx)
                    && is_safe_inline_external_url(url)
                {
                    let active_chat = resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    );
                    let bot_uid = self
                        .resolve_bot_id_by_username(&bot_username)
                        .and_then(|id| u64::try_from(id).ok());
                    self.launch_miniapp_from_webapp_button(
                        url,
                        active_chat,
                        bot_uid,
                        gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::InlineKeyboard,
                        cx,
                    );
                }
                return;
            }
        }
        self.composer.update(cx, |c, ccx| {
            c.clear();
            ccx.notify();
        });
        self.open_bot_chat_by_username(&bot_username, cx);
        if let Some(p) = param.filter(|s| !s.trim().is_empty()) {
            let lang = self.active_lang_id();
            let msg = format!(
                "{} @{} (/start {})",
                tr_str(lang, "已跳转至", "Switched to"),
                bot_username.trim_start_matches('@'),
                p
            );
            self.show_toast(msg, 2400, cx);
        }
    }

    /// Opens the owner-only BotFather Developer Console modal for `bot_id`, pre-populating
    /// non-bot ownership-transfer candidates and hydrating localized info & media previews from server.
    pub fn open_bot_developer_console(&mut self, bot_id: u64, cx: &mut Context<Self>) {
        if bot_id == 0 {
            return;
        }
        let bot_entry = self
            .miniapps
            .my_bots
            .iter()
            .chain(self.miniapps.attach_menu_bots.iter())
            .find(|b| b.bot_user_id == bot_id as i64)
            .cloned()
            .or_else(|| {
                self.miniapps
                    .bot_profiles_cache
                    .values()
                    .find(|p| p.bot.bot_user_id == bot_id as i64)
                    .map(|p| p.bot.clone())
            });
        let bot_username = bot_entry
            .as_ref()
            .map(|b| b.username.clone())
            .or_else(|| self.resolve_bot_username_by_id(bot_id as i64))
            .unwrap_or_else(|| format!("bot{bot_id}"));
        let bot_display_name = bot_entry
            .as_ref()
            .map(|b| b.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| bot_username.clone());
        let can_read_all = self
            .session_sync
            .bot_privacy_mode_by_id
            .get(&bot_id)
            .copied()
            .unwrap_or(false);

        // Collect human non-bot transfer candidates (server rejects bot targets!).
        let my_uid = self.session_sync.user_id.unwrap_or(0);
        let mut candidates: Vec<(u64, String)> = self
            .session_sync
            .contacts_list
            .iter()
            .filter(|c| c.user_id > 0 && c.user_id != my_uid && c.user_id != bot_id)
            .map(|c| {
                let name = format!(
                    "{} {}",
                    c.first_name.trim(),
                    c.last_name.as_deref().unwrap_or("").trim()
                )
                .trim()
                .to_string();
                (
                    c.user_id,
                    if name.is_empty() {
                        c.username
                            .clone()
                            .unwrap_or_else(|| format!("User #{}", c.user_id))
                    } else {
                        name
                    },
                )
            })
            .collect();
        for rc in self.session_sync.rich_chats_by_id.values() {
            if !rc.is_bot && !rc.is_group && !rc.is_channel {
                if let Some(uid) = rc.peer_user_id {
                    if uid > 0
                        && uid != my_uid
                        && uid != bot_id
                        && !candidates.iter().any(|(id, _)| *id == uid)
                    {
                        candidates.push((uid, rc.title.clone()));
                    }
                }
            }
        }

        let lang = self.active_lang_id();
        self.modal_container.update(cx, |m, mcx| {
            m.dialog.bot_dev_can_read_all_group_messages = can_read_all;
            m.dialog.bot_dev_transfer_candidates = candidates;
            m.dialog.bot_dev_localized_entries.clear();
            m.dialog.bot_dev_media_previews.clear();
            mcx.notify();
        });
        self.open_modal_dialog(
            tr_str(lang, "机器人开发者控制台", "BotFather Developer Console"),
            ModalDialogKind::BotDeveloperConsole {
                bot_id,
                bot_username,
                bot_display_name,
            },
            540.0,
            560.0,
            cx,
        );
        self.load_bot_dev_localized_info(bot_id, String::new(), cx);
        self.refresh_bot_dev_media_previews(bot_id, None, cx);
    }

    pub fn load_bot_dev_localized_info(
        &mut self,
        bot_id: u64,
        language_code: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let lang_opt = (!language_code.trim().is_empty()).then(|| language_code.clone());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .get_bot_localized_info(bot_id as i64, lang_opt.as_deref())
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(entries) = res {
                    shell.modal_container.update(cx, |m, mcx| {
                        let target_entry = entries
                            .iter()
                            .find(|e| e.language_code == language_code)
                            .or_else(|| entries.first())
                            .cloned();
                        for e in entries {
                            if let Some(slot) = m
                                .dialog
                                .bot_dev_localized_entries
                                .iter_mut()
                                .find(|x| x.language_code == e.language_code)
                            {
                                *slot = e;
                            } else {
                                m.dialog.bot_dev_localized_entries.push(e);
                            }
                        }
                        if m.dialog.bot_dev_tab == 1 {
                            if let Some(entry) = target_entry {
                                m.dialog.primary_input = entry.name.unwrap_or_default();
                                m.dialog.secondary_input = entry.description.unwrap_or_default();
                                m.dialog.tertiary_input =
                                    entry.short_description.unwrap_or_default();
                            }
                        }
                        mcx.notify();
                    });
                }
            });
        })
        .detach();
    }

    pub fn refresh_bot_dev_media_previews(
        &mut self,
        bot_id: u64,
        language_code: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .list_bot_media_previews(bot_id as i64, language_code.as_deref())
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(previews) = res {
                    if let Some(ref prof_ent) = shell.miniapps.bot_profile_box {
                        let previews_clone = previews.clone();
                        prof_ent.update(cx, |bx, bcx| {
                            if bx.profile.bot.bot_user_id == bot_id as i64 {
                                bx.media_previews = previews_clone;
                                bcx.notify();
                            }
                        });
                    }
                    shell.modal_container.update(cx, |m, mcx| {
                        m.dialog.bot_dev_media_previews = previews;
                        mcx.notify();
                    });
                }
            });
        })
        .detach();
    }
}

impl AppShell {
    pub fn bot_dev_rotate_token(&mut self, bot_id: u64, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence.client.rotate_bot_token(bot_id as i64).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.modal_container.update(cx, |m, mcx| {
                    m.dialog.bot_dev_loading = false;
                    match res {
                        Ok(resp) => {
                            m.dialog.bot_dev_rotated_token = Some(resp.bot_token);
                            m.dialog.bot_dev_status = Some(
                                "Token rotated! Copy the new token now — it will not be shown again."
                                    .to_string(),
                            );
                            m.dialog.validation_error = None;
                        }
                        Err(e) => {
                            m.dialog.validation_error = Some(format!("Rotate token failed: {e}"));
                        }
                    }
                    mcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bot_dev_update_privacy_mode(
        &mut self,
        bot_id: u64,
        can_read_all_group_messages: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .update_bot_privacy_mode(bot_id as i64, can_read_all_group_messages)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(resp) => {
                        shell
                            .session_sync
                            .bot_privacy_mode_by_id
                            .insert(bot_id, resp.can_read_all_group_messages);
                        shell.modal_container.update(cx, |m, mcx| {
                            m.dialog.bot_dev_can_read_all_group_messages =
                                resp.can_read_all_group_messages;
                            m.dialog.bot_dev_status = Some(format!(
                                "Group privacy mode updated (read_all={})",
                                resp.can_read_all_group_messages
                            ));
                            m.dialog.validation_error = None;
                            mcx.notify();
                        });
                    }
                    Err(e) => {
                        shell.modal_container.update(cx, |m, mcx| {
                            m.dialog.validation_error = Some(format!("Update privacy failed: {e}"));
                            mcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bot_dev_save_localized_info(
        &mut self,
        bot_id: u64,
        language_code: String,
        name: Option<String>,
        description: Option<String>,
        short_description: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let req = gpui_telegram_client::net::m2_dtos::UpdateBotLocalizedInfoRequest {
            language_code: language_code.clone(),
            name,
            description,
            short_description,
            commands: None,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .update_bot_localized_info(bot_id as i64, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.modal_container.update(cx, |m, mcx| {
                    match res {
                        Ok(saved) => {
                            if let Some(slot) = m
                                .dialog
                                .bot_dev_localized_entries
                                .iter_mut()
                                .find(|e| e.language_code == saved.language_code)
                            {
                                *slot = saved;
                            } else {
                                m.dialog.bot_dev_localized_entries.push(saved);
                            }
                            m.dialog.bot_dev_status = Some(format!(
                                "Saved localized profile for '{}'",
                                if language_code.is_empty() {
                                    "default"
                                } else {
                                    &language_code
                                }
                            ));
                            m.dialog.validation_error = None;
                        }
                        Err(e) => {
                            m.dialog.validation_error =
                                Some(format!("Save localized info failed: {e}"));
                        }
                    }
                    mcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bot_dev_add_media_preview(
        &mut self,
        bot_id: u64,
        language_code: Option<String>,
        media_type: String,
        file_id: String,
        caption: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let req = gpui_telegram_client::net::m2_dtos::AddBotMediaPreviewRequest {
            language_code,
            media_type,
            file_id,
            caption,
            is_story: None,
            sort_order: None,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .add_bot_media_preview(bot_id as i64, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.modal_container.update(cx, |m, mcx| {
                    match res {
                        Ok(created) => {
                            m.dialog.bot_dev_media_previews.push(created);
                            m.dialog.bot_dev_status = Some("Added bot media preview".to_string());
                            m.dialog.validation_error = None;
                        }
                        Err(e) => {
                            m.dialog.validation_error = Some(format!("Add preview failed: {e}"));
                        }
                    }
                    mcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bot_dev_delete_media_preview(
        &mut self,
        bot_id: u64,
        preview_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let pid = preview_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .delete_bot_media_preview(bot_id as i64, &pid)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.modal_container.update(cx, |m, mcx| {
                    match res {
                        Ok(()) => {
                            m.dialog
                                .bot_dev_media_previews
                                .retain(|p| p.preview_id != preview_id);
                            m.dialog.bot_dev_status = Some("Deleted bot media preview".to_string());
                            m.dialog.validation_error = None;
                        }
                        Err(e) => {
                            m.dialog.validation_error = Some(format!("Delete preview failed: {e}"));
                        }
                    }
                    mcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bot_dev_transfer_ownership(
        &mut self,
        bot_id: u64,
        new_owner_user_id: u64,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let req = gpui_telegram_client::net::m2_dtos::TransferBotOwnershipRequest {
            new_owner_user_id,
            password,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .transfer_bot_ownership(bot_id as i64, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(resp) => {
                        shell.modal_container.update(cx, |m, mcx| {
                            m.hide_all();
                            mcx.notify();
                        });
                        let lang = shell.active_lang_id();
                        let msg = format!(
                            "{} #{}",
                            tr_str(
                                lang,
                                "已将机器人所有权转让给用户",
                                "Bot ownership transferred to user"
                            ),
                            resp.new_owner_id
                        );
                        shell.show_non_chat_toast(msg, 3000, cx);
                        shell.refresh_miniapps_catalog(None, cx);
                    }
                    Err(e) => {
                        shell.modal_container.update(cx, |m, mcx| {
                            m.dialog.validation_error =
                                Some(format!("Ownership transfer failed: {e}"));
                            mcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
