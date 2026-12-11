//! Truthful initial state, authoritative sync, and session/generation fencing (`FUS-D004`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{AsyncApp, WeakEntity};
use gpui_telegram_client::TelegramClient;

use crate::views::chat_sidebar::{DialogDeliveryStatus, DialogItemModel};
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    AlbumItem, CallDirection, CallType, DeliveryStatus, InlineButtonType, InlineKeyboardButton,
    InvoiceStatus, MediaType, MessageContent, MessageDirection, MessageItemModel, PollOption,
    PollType, ReactionItem, ReplyReference, ServiceType,
};
use crate::views::stage::entities::proto_entity_to_rich;
use crate::views::stage::rich_meta::{ForwardHeader, MessageRichMeta};
use crate::views::{CanonicalComposer, ChatSidebar, ContextInspector, ConversationStage};
use gpui_telegram_client::ChatSummary;
use gpui_telegram_client::net::hermes_client::{HermesInlineButtonDto, HermesRichMessageDto};
use gpui_telegram_client::net::http_client::HistoricalMessage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRequestFence {
    pub auth_generation: u64,
    pub request_generation: u64,
    pub token: String,
    pub user_id: u64,
}

impl SessionRequestFence {
    pub fn matches(
        &self,
        is_authenticated: bool,
        current_auth_gen: u64,
        current_req_gen: u64,
        current_token: Option<&str>,
        current_user_id: Option<u64>,
    ) -> bool {
        is_authenticated
            && !self.token.is_empty()
            && self.user_id > 0
            && self.auth_generation == current_auth_gen
            && self.request_generation == current_req_gen
            && current_token == Some(self.token.as_str())
            && current_user_id == Some(self.user_id)
    }
}

#[derive(Clone)]
pub struct ClientCallFence {
    pub auth_generation: u64,
    pub user_id: Option<u64>,
    pub token: String,
    pub session_token: Option<String>,
    pub client: Arc<TelegramClient>,
    pub client_epoch: u64,
}

impl ClientCallFence {
    pub fn capture(shell: &AppShell) -> Option<Self> {
        if !shell.is_authenticated {
            return None;
        }
        let session_token = shell
            .session_sync
            .session_token
            .clone()
            .filter(|t| !t.trim().is_empty());
        let token = shell
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| session_token.clone())?;
        Some(Self {
            auth_generation: shell.session_sync.auth_generation,
            user_id: shell.session_sync.user_id,
            token,
            session_token,
            client: shell.client.clone(),
            client_epoch: shell.client.session_epoch(),
        })
    }

    pub fn matches_shell(&self, shell: &AppShell) -> bool {
        shell.is_authenticated
            && shell.session_sync.auth_generation == self.auth_generation
            && shell.session_sync.user_id == self.user_id
            && Arc::ptr_eq(&shell.client, &self.client)
            && shell.client.session_epoch() == self.client_epoch
            && shell
                .session_sync
                .session_token
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                == self.session_token.as_deref()
    }

    pub fn is_valid(&self, shell: &AppShell) -> bool {
        self.matches_shell(shell)
            && self
                .client
                .ensure_pinned_session(self.client_epoch, &self.token)
                .is_ok()
    }

    pub async fn preflight_ui(&self, weak: &WeakEntity<AppShell>, app: &mut AsyncApp) -> bool {
        weak.update(app, |shell, _| self.matches_shell(shell))
            .unwrap_or(false)
            && self
                .client
                .ensure_pinned_session(self.client_epoch, &self.token)
                .is_ok()
    }
}

impl AppShell {
    pub fn capture_client_fence(&self) -> Option<ClientCallFence> {
        ClientCallFence::capture(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSendTarget {
    pub chat_id: u64,
    pub user_id: u64,
    pub peer_name: String,
}

pub fn peer_subtitle_for_dialog(dialog: &DialogItemModel) -> String {
    if dialog.is_online {
        "online".to_string()
    } else {
        String::new()
    }
}

pub fn format_authoritative_timestamp(raw_ts: Option<i64>) -> String {
    let Some(ts) = raw_ts.filter(|&v| v > 0) else {
        return String::new();
    };
    let dt = if ts >= 10_000_000_000 {
        chrono::DateTime::from_timestamp_millis(ts)
    } else {
        chrono::DateTime::from_timestamp(ts, 0)
    };
    dt.map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn derive_initials(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 2 {
        let two: String = words
            .iter()
            .filter_map(|w| {
                w.chars()
                    .find(|c| c.is_alphanumeric())
                    .or_else(|| w.chars().next())
            })
            .take(2)
            .collect();
        if !two.is_empty() {
            return two.to_uppercase();
        }
    }
    let single = words.first().copied().unwrap_or(trimmed);
    let alnum: Vec<char> = single.chars().filter(|c| c.is_alphanumeric()).collect();
    if !alnum.is_empty() {
        if alnum.iter().all(|c| c.is_ascii_digit()) {
            return alnum.into_iter().take(2).collect();
        }
        return alnum[0].to_uppercase().collect();
    }
    single
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// Strictly validates URLs used by inline keyboard buttons (`Url`, `WebApp`, `LoginUrl`)
/// and `CallbackQueryAnswered.url`. Allows ONLY `http://`, `https://`, and `tg://` schemes,
/// rejecting `javascript:`, `data:`, `file:`, `vbscript:`, and any control characters.
pub fn is_safe_inline_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
        || lower.starts_with("vbscript:")
    {
        return false;
    }
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("tg://")
}

pub fn proto_keyboard_to_stage(
    rows: &[Vec<gpui_telegram_proto::message::InlineKeyboardButton>],
) -> Option<Vec<Vec<InlineKeyboardButton>>> {
    let converted: Vec<Vec<InlineKeyboardButton>> = rows
        .iter()
        .filter_map(|row| {
            let btns: Vec<InlineKeyboardButton> = row
                .iter()
                .filter(|b| !b.text.trim().is_empty())
                .map(|b| {
                    let button_type = if let Some(web_url) = b.effective_web_app_url() {
                        InlineButtonType::WebApp(web_url.to_string())
                    } else if let Some(ref login) = b.login_url {
                        InlineButtonType::LoginUrl {
                            url: login.url.clone(),
                            forward_text: login.forward_text.clone(),
                            bot_username: login.bot_username.clone(),
                            request_write_access: login.request_write_access,
                        }
                    } else if let Some(ref url) = b.url {
                        InlineButtonType::Url(url.clone())
                    } else if let Some(ref copy) = b.copy_text {
                        InlineButtonType::CopyText(copy.clone())
                    } else if let Some(ref q_cur) = b.switch_inline_query_current_chat {
                        InlineButtonType::SwitchInlineCurrentChat(q_cur.clone())
                    } else if let Some(ref q) = b.switch_inline_query {
                        InlineButtonType::SwitchInline(q.clone())
                    } else if b.pay {
                        InlineButtonType::Pay
                    } else if let Some(ref cb) = b.callback_data {
                        InlineButtonType::Callback(cb.clone())
                    } else {
                        InlineButtonType::Callback(b.text.clone())
                    };
                    InlineKeyboardButton {
                        text: b.text.clone(),
                        button_type,
                    }
                })
                .collect();
            if btns.is_empty() { None } else { Some(btns) }
        })
        .collect();
    if converted.is_empty() {
        None
    } else {
        Some(converted)
    }
}

/// Converts a `ReplyMarkup::InlineKeyboard` into `Some(Option<rows>)`, returning `Some(None)`
/// when the markup carries an empty inline keyboard (explicitly clearing a previous keyboard).
pub fn proto_reply_markup_to_inline_stage(
    rm: &gpui_telegram_proto::message::ReplyMarkup,
) -> Option<Option<Vec<Vec<InlineKeyboardButton>>>> {
    match rm {
        gpui_telegram_proto::message::ReplyMarkup::InlineKeyboard(ikm) => {
            Some(proto_keyboard_to_stage(&ikm.inline_keyboard))
        }
        _ => None,
    }
}

pub fn decode_inline_keyboard_json(
    val: &serde_json::Value,
) -> Option<Vec<Vec<InlineKeyboardButton>>> {
    let kb_val = val
        .get("inline_keyboard")
        .or_else(|| val.get("bot_keyboard"))
        .unwrap_or(val);
    let rows =
        serde_json::from_value::<Vec<Vec<gpui_telegram_proto::message::InlineKeyboardButton>>>(
            kb_val.clone(),
        )
        .ok()?;
    proto_keyboard_to_stage(&rows)
}

pub fn hermes_keyboard_to_stage(
    rows: &[Vec<HermesInlineButtonDto>],
) -> Option<Vec<Vec<InlineKeyboardButton>>> {
    let converted: Vec<Vec<InlineKeyboardButton>> = rows
        .iter()
        .filter_map(|row| {
            let btns: Vec<InlineKeyboardButton> = row
                .iter()
                .filter(|b| !b.text.trim().is_empty())
                .map(|b| {
                    let button_type = if let Some(ref url) = b.url {
                        InlineButtonType::Url(url.clone())
                    } else if let Some(ref web) = b.web_app_url {
                        InlineButtonType::WebApp(web.clone())
                    } else if let Some(ref cb) = b.callback_data {
                        InlineButtonType::Callback(cb.clone())
                    } else {
                        InlineButtonType::Callback(b.text.clone())
                    };
                    InlineKeyboardButton {
                        text: b.text.clone(),
                        button_type,
                    }
                })
                .collect();
            if btns.is_empty() { None } else { Some(btns) }
        })
        .collect();
    if converted.is_empty() {
        None
    } else {
        Some(converted)
    }
}

pub fn overlay_rich_message_metadata(
    models: &mut [MessageItemModel],
    rich: &[HermesRichMessageDto],
) {
    let by_id: HashMap<u64, &HermesRichMessageDto> = rich
        .iter()
        .filter_map(|r| u64::try_from(r.message_id).ok().map(|id| (id, r)))
        .collect();
    for model in models.iter_mut() {
        if model.is_local_only() {
            continue;
        }
        let Some(r) = by_id.get(&model.id) else {
            continue;
        };
        if model.direction != MessageDirection::Outgoing {
            if let Some(ref name) = r.sender_name {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    model.sender_name = trimmed.to_string();
                }
            }
            let derived = r
                .sender_initials
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "?")
                .map(ToString::to_string)
                .unwrap_or_else(|| derive_initials(&model.sender_name));
            if !derived.is_empty() {
                model.avatar_initials = derived;
            }
        }
        let kb = r
            .inline_keyboard
            .as_deref()
            .or(r.bot_keyboard.as_deref())
            .and_then(hermes_keyboard_to_stage);
        if kb.is_some() {
            model.bot_keyboard = kb;
        }
    }
}

pub fn reset_account_conversation_views(
    sidebar: &mut ChatSidebar,
    stage: &mut ConversationStage,
    inspector: &mut ContextInspector,
    server_url: &str,
    username: Option<&str>,
) {
    sidebar.configure_for_cloud_workspace(server_url);
    sidebar.dialogs.clear();
    sidebar.custom_folders.clear();
    sidebar.bot_ids.clear();
    sidebar.bot_fabushi_visuals.clear();
    sidebar.bot_grok_avatars.clear();
    sidebar.contact_chat_ids.clear();
    sidebar.group_chat_ids.clear();
    sidebar.channel_chat_ids.clear();
    sidebar.group_member_briefs.clear();
    sidebar.clear_selection();
    sidebar.inner_widget.total_rows = 0;
    sidebar.folders = vec![("All".to_string(), 0)];

    stage.configure_for_cloud_workspace(server_url, username);

    inspector.configure_for_cloud_workspace(server_url);
    clear_inspector_peer(inspector);
    inspector.is_open = false;
}

fn clear_inspector_peer(inspector: &mut ContextInspector) {
    inspector.clear_peer_facts();
    inspector.profile.avatar_color = 0x2AABEE;
}

pub fn select_authoritative_dialog(
    sidebar: &mut ChatSidebar,
    stage: &mut ConversationStage,
    inspector: &mut ContextInspector,
    chat_id: u64,
) -> bool {
    let Some((idx, dialog)) = sidebar
        .dialogs
        .iter()
        .enumerate()
        .find(|(_, d)| d.id == chat_id)
        .map(|(i, d)| (i, d.clone()))
    else {
        return false;
    };

    let is_chat_switch = stage.active_chat_id != Some(chat_id);

    sidebar.select_dialog(chat_id);
    sidebar.inner_widget.selected_index = Some(idx);

    let subtitle = peer_subtitle_for_dialog(&dialog);
    let is_bot = dialog.folder == "Bots" || sidebar.bot_ids.contains(&chat_id);
    let is_group_or_channel = !is_bot
        && (dialog.folder == "Groups"
            || dialog.folder == "Channels"
            || sidebar.group_chat_ids.contains(&chat_id)
            || sidebar.channel_chat_ids.contains(&chat_id));

    stage.set_chat(
        dialog.id,
        &dialog.peer_name,
        &subtitle,
        &dialog.avatar_initials,
        dialog.avatar_color,
    );
    stage.is_bot_chat = is_bot;
    stage.is_group_chat = is_group_or_channel;
    stage.is_saved_messages = dialog.peer_name == "Saved Messages" || dialog.peer_name == "收藏夹";
    if is_group_or_channel {
        if let Some(briefs) = sidebar.group_member_briefs.get(&chat_id) {
            stage.set_group_member_briefs(briefs.clone());
        }
    }

    if is_chat_switch {
        let _ = inspector.flush_dirty_bot_identity_before_peer_switch(
            format!("chat:{chat_id}"),
            dialog.peer_name.clone(),
            subtitle.clone(),
        );
        inspector.clear_peer_facts();
    }
    inspector.profile.is_bot = is_bot;
    inspector.members.is_group_or_channel = is_group_or_channel;
    inspector.bot_chat_bubble_color = stage.chat_bg_tint_hex.clone();

    let avatar_initials = if dialog.avatar_initials.trim().is_empty() {
        derive_initials(&dialog.peer_name)
    } else {
        dialog.avatar_initials
    };
    inspector.profile.name = dialog.peer_name;
    inspector.profile.status = subtitle;
    inspector.profile.avatar_initials = avatar_initials;
    inspector.profile.avatar_color = dialog.avatar_color;
    if is_chat_switch {
        inspector.profile.facts.clear();
        inspector.media_items.clear();
    }
    true
}

pub fn apply_authoritative_chat_list(
    sidebar: &mut ChatSidebar,
    stage: &mut ConversationStage,
    inspector: &mut ContextInspector,
    chats: &[ChatSummary],
) -> Option<u64> {
    let previous_selected = sidebar.active_chat_id;
    let prev_flags: std::collections::HashMap<u64, (bool, bool)> = sidebar
        .dialogs
        .iter()
        .map(|d| (d.id, (d.is_muted, d.is_pinned)))
        .collect();
    sidebar.bot_ids.clear();
    sidebar.group_chat_ids.clear();
    sidebar.channel_chat_ids.clear();
    sidebar.dialogs = chats
        .iter()
        .map(|chat| {
            let is_bot = chat.is_bot.unwrap_or(false) || chat.chat_type == 4;
            let is_channel = chat.chat_type == 3;
            let is_group =
                !is_channel && (chat.is_group.unwrap_or(false) || matches!(chat.chat_type, 1 | 2));
            if is_bot {
                sidebar.bot_ids.insert(chat.chat_id);
            }
            if is_channel {
                sidebar.channel_chat_ids.insert(chat.chat_id);
            }
            if is_group {
                sidebar.group_chat_ids.insert(chat.chat_id);
            }
            if chat.chat_type == 5 {
                sidebar.saved_messages_id = Some(chat.chat_id);
            }
            let folder = if is_bot {
                "Bots".to_string()
            } else if is_channel {
                "Channels".to_string()
            } else if is_group {
                "Groups".to_string()
            } else {
                "All".to_string()
            };
            let (was_muted, was_pinned) = prev_flags
                .get(&chat.chat_id)
                .copied()
                .unwrap_or((false, false));
            DialogItemModel {
                id: chat.chat_id,
                peer_name: chat.title.clone(),
                avatar_initials: derive_initials(&chat.title),
                avatar_color: chat.avatar_color.unwrap_or(0x2AABEE),
                last_message: chat
                    .last_message
                    .as_deref()
                    .map(super::shell_pts_updates::format_sidebar_preview)
                    .unwrap_or_default(),
                timestamp: format_authoritative_timestamp(chat.updated_at),
                unread_count: chat.unread_count,
                is_muted: was_muted,
                is_pinned: was_pinned,
                is_online: false,
                typing_indicator: None,
                delivery_status: DialogDeliveryStatus::Read,
                folder,
            }
        })
        .collect();
    sidebar.inner_widget.total_rows = sidebar.dialogs.len();
    sidebar.is_loading_dialogs = false;
    sidebar.has_synced_dialogs = true;
    sidebar.recompute_folder_badges();

    let valid_ids: HashSet<u64> = sidebar.dialogs.iter().map(|d| d.id).collect();
    stage.is_loading_workspace = false;
    stage.chat_histories.retain(|id, _| valid_ids.contains(id));
    stage
        .loaded_history_chats
        .retain(|id| valid_ids.contains(id));
    stage
        .chat_pinned_messages
        .retain(|id, _| valid_ids.contains(id));
    stage
        .chat_scroll_positions
        .retain(|id, _| valid_ids.contains(id));

    if let Some(prev_id) = previous_selected {
        if select_authoritative_dialog(sidebar, stage, inspector, prev_id) {
            return Some(prev_id);
        }
    }

    sidebar.clear_selection();
    stage.clear_selection();
    clear_inspector_peer(inspector);
    None
}

pub fn historical_message_to_model(
    hm: &HistoricalMessage,
    self_user_id: u64,
    peer_name: &str,
    peer_initials: &str,
    peer_color: u32,
) -> MessageItemModel {
    let is_outgoing = hm.is_outgoing.unwrap_or(hm.sender_id == self_user_id);
    let sender_name = if is_outgoing {
        "Me".to_string()
    } else if !peer_name.is_empty() {
        peer_name.to_string()
    } else {
        format!("User {}", hm.sender_id)
    };
    let avatar_initials = if is_outgoing {
        "ME".to_string()
    } else if !peer_initials.is_empty() {
        peer_initials.to_string()
    } else {
        derive_initials(&sender_name)
    };
    let avatar_color = if is_outgoing { 0x3498DB } else { peer_color };
    let content = decode_historical_content(hm);

    let reply_to = hm
        .reply_to
        .or_else(|| {
            hm.reply_to_info
                .as_ref()
                .and_then(|r| r.resolved_message_id())
        })
        .map(|id| {
            let reply_sender = hm
                .reply_to_info
                .as_ref()
                .and_then(|r| {
                    r.sender_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            r.sender_id.map(|sid| {
                                if sid == self_user_id {
                                    "Me".to_string()
                                } else if !peer_name.is_empty() {
                                    peer_name.to_string()
                                } else {
                                    format!("User {sid}")
                                }
                            })
                        })
                })
                .unwrap_or_default();
            let reply_snippet = hm
                .reply_to_info
                .as_ref()
                .and_then(|r| r.resolved_snippet())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_default();
            ReplyReference {
                message_id: id,
                sender_name: reply_sender,
                snippet: reply_snippet,
            }
        });

    let reactions = hm
        .reactions
        .iter()
        .map(|r| ReactionItem {
            emoji: r.emoji.clone(),
            count: r.count,
            user_reacted: r.chosen,
        })
        .collect();

    MessageItemModel {
        id: hm.message_id,
        sender_id: hm.sender_id,
        sender_name,
        avatar_initials,
        avatar_color,
        direction: if is_outgoing {
            MessageDirection::Outgoing
        } else {
            MessageDirection::Incoming
        },
        timestamp: format_authoritative_timestamp(hm.date),
        delivery_status: DeliveryStatus::Read,
        reply_to,
        reactions,
        content,
        bot_keyboard: hm
            .reply_markup
            .as_ref()
            .and_then(proto_reply_markup_to_inline_stage)
            .flatten()
            .or_else(|| {
                hm.inline_keyboard
                    .as_deref()
                    .and_then(proto_keyboard_to_stage)
            })
            .or_else(|| hm.content.as_ref().and_then(decode_inline_keyboard_json)),
        is_pinned: false,
    }
}

fn decode_poll_content(payload: &serde_json::Value, fallback_text: &str) -> MessageContent {
    let question = payload
        .get("question")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_text)
        .to_string();
    let is_quiz = payload
        .get("is_quiz")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_anonymous = payload
        .get("is_anonymous")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let poll_type = if is_quiz {
        PollType::Quiz
    } else if is_anonymous {
        PollType::Anonymous
    } else {
        PollType::Regular
    };
    let correct_option_id = payload
        .get("correct_option_id")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    let declared_total = payload
        .get("total_voters")
        .or_else(|| payload.get("total_votes"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    let raw_opts = payload
        .get("options")
        .and_then(|v| v.as_array())
        .filter(|arr| !arr.is_empty())
        .or_else(|| payload.get("answers").and_then(|v| v.as_array()));

    let mut options: Vec<PollOption> = raw_opts
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, opt)| {
                    let id = opt
                        .get("option_id")
                        .or_else(|| opt.get("id"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(idx as u64) as u32;
                    let text = opt
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let votes = opt
                        .get("vote_count")
                        .or_else(|| opt.get("voters"))
                        .or_else(|| opt.get("votes"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    let is_selected = opt
                        .get("is_chosen")
                        .or_else(|| opt.get("chosen"))
                        .or_else(|| opt.get("is_selected"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let is_correct = opt
                        .get("is_correct")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(correct_option_id == Some(id));
                    let percentage = opt
                        .get("percentage")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as f32;
                    PollOption {
                        id,
                        text,
                        votes,
                        percentage,
                        is_selected,
                        is_correct,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let sum_votes: u32 = options.iter().map(|o| o.votes).sum();
    let total_votes = declared_total.max(sum_votes);
    if total_votes > 0 {
        for opt in &mut options {
            if opt.percentage <= 0.0 && opt.votes > 0 {
                opt.percentage = (opt.votes as f32 * 100.0) / (total_votes as f32);
            }
        }
    }
    let is_closed = payload
        .get("is_closed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let selected_option_id = options.iter().find(|o| o.is_selected).map(|o| o.id);

    MessageContent::Poll {
        question,
        poll_type,
        options,
        total_votes,
        is_closed,
        selected_option_id,
    }
}

/// Decodes wire `VoiceItem.waveform` bytes into unpacked `0..=31` display bars.
///
/// Accepts either Telegram's canonical 5-bit bit-packed stream (63 bytes for 100 bars, or any
/// byte > 31) OR legacy already-unpacked `0..=31` bar arrays without corrupting either format.
pub fn decode_wire_voice_waveform_bars(raw: &[u8]) -> Vec<u8> {
    if raw.is_empty() {
        return vec![6, 12, 18, 24, 16, 10];
    }
    if raw.len() == gpui_telegram_media::TELEGRAM_WAVEFORM_BYTES
        || raw.iter().any(|&b| b > 31)
    {
        let decoded = gpui_telegram_media::decode_waveform_5bit(raw);
        if !decoded.is_empty() {
            return decoded;
        }
    }
    raw.iter().map(|&b| b.min(31)).collect()
}

pub fn decode_historical_content(hm: &HistoricalMessage) -> MessageContent {
    let Some(val) = hm.content.as_ref() else {
        return MessageContent::Text {
            text: hm.text.clone(),
            is_edited: false,
        };
    };
    let kind_lower = val
        .get("kind")
        .or_else(|| val.get("type"))
        .and_then(|v| v.as_str())
        .map(str::to_ascii_lowercase);
    let payload = val.get("data").unwrap_or(val);
    match kind_lower.as_deref() {
        Some("poll") => decode_poll_content(payload, &hm.text),
        Some("voice") => {
            let raw_wave: Vec<u8> = payload
                .get("waveform_5bit")
                .or_else(|| payload.get("waveform"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|n| n.as_u64().and_then(|x| u8::try_from(x).ok()))
                        .collect()
                })
                .unwrap_or_default();
            let transcript = payload
                .get("transcript")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let trimmed = hm.text.trim();
                    if let Some(rest) = trimmed.strip_prefix("[Voice message") {
                        rest.split_once('\n')
                            .map(|(_, body)| body.trim().to_string())
                            .filter(|s| !s.is_empty())
                    } else {
                        None
                    }
                });
            MessageContent::Voice {
                file_id: payload
                    .get("file_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                duration_secs: payload
                    .get("duration_secs")
                    .or_else(|| payload.get("duration_seconds"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as u32,
                waveform_5bit: decode_wire_voice_waveform_bars(&raw_wave),
                playback_position_secs: 0.0,
                is_playing: false,
                playback_speed: 1.0,
                transcript,
            }
        }
        Some("videonote") | Some("video_note") => {
            let file_id = payload
                .get("file_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let explicit_url = payload
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let resolved_url = explicit_url
                .or_else(|| {
                    file_id.as_deref().map(|fid| {
                        crate::views::stage::rich_meta::lookup_local_media_path(fid)
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| fid.to_string())
                    })
                })
                .unwrap_or_default();
            let raw_diam = payload
                .get("diameter")
                .and_then(|v| v.as_u64())
                .unwrap_or(240) as u32;
            MessageContent::VideoNote {
                file_id,
                url: resolved_url,
                duration_secs: payload
                    .get("duration_secs")
                    .or_else(|| payload.get("duration_seconds"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as u32,
                diameter: if raw_diam > 0 { raw_diam } else { 240 },
                playback_position_secs: 0.0,
                is_playing: false,
                is_muted: true,
            }
        }
        Some("photo") | Some("image") | Some("video") | Some("media") => {
            let explicit_url = payload
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let file_id = payload
                .get("file_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_url = explicit_url
                .map(ToString::to_string)
                .or_else(|| {
                    file_id.and_then(|fid| {
                        crate::views::stage::rich_meta::lookup_local_media_path(fid)
                            .map(|p| p.display().to_string())
                            .or_else(|| Some(fid.to_string()))
                    })
                })
                .unwrap_or_default();
            let payload_file_name = payload
                .get("file_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let has_explicit_null_caption = payload
                .get("caption")
                .is_some_and(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()));
            let raw_caption = payload
                .get("caption")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    if has_explicit_null_caption {
                        return None;
                    }
                    let t = hm.text.trim();
                    (!t.is_empty()
                        && t != "[Photo]"
                        && t != "[Video]"
                        && t != "[Media]"
                        && payload_file_name.is_none_or(|fnm| t != fnm))
                    .then(|| t.to_string())
                });
            let w = payload.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let h = payload.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            MessageContent::Media {
                media_type: if kind_lower.as_deref() == Some("video") {
                    MediaType::Video
                } else {
                    MediaType::Photo
                },
                url: resolved_url,
                width: if w > 0 { w } else { 640 },
                height: if h > 0 { h } else { 480 },
                duration_secs: payload
                    .get("duration_secs")
                    .or_else(|| payload.get("duration_seconds"))
                    .and_then(|v| v.as_u64())
                    .map(|n| n as u32),
                file_size_bytes: payload
                    .get("file_size_bytes")
                    .or_else(|| payload.get("size_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                caption: raw_caption,
                is_streaming: false,
            }
        }
        Some("document") => {
            let file_name = payload
                .get("file_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Document")
                .to_string();
            let prefix_tag = format!("[File: {file_name}]");
            let caption = payload
                .get("caption")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    let t = hm.text.trim();
                    if let Some(rest) = t.strip_prefix(&format!("{prefix_tag}\n")) {
                        let r = rest.trim();
                        (!r.is_empty()).then(|| r.to_string())
                    } else if !t.is_empty() && t != file_name && t != prefix_tag {
                        Some(t.to_string())
                    } else {
                        None
                    }
                });
            MessageContent::Document {
                file_id: payload
                    .get("file_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                file_name,
                mime_type: payload
                    .get("mime_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("application/octet-stream")
                    .to_string(),
                size_bytes: payload
                    .get("size_bytes")
                    .or_else(|| payload.get("file_size_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                caption,
            }
        }
        Some("audio") => {
            let title = payload
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let title_label = title.as_deref().unwrap_or("[Audio]");
            let prefix_tag = format!("[Audio: {title_label}]");
            let caption = payload
                .get("caption")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    let t = hm.text.trim();
                    if let Some(rest) = t.strip_prefix(&format!("{prefix_tag}\n")) {
                        let r = rest.trim();
                        (!r.is_empty()).then(|| r.to_string())
                    } else if !t.is_empty()
                        && t != "[Audio]"
                        && t != title_label
                        && t != prefix_tag
                    {
                        Some(t.to_string())
                    } else {
                        None
                    }
                });
            MessageContent::Audio {
                file_id: payload
                    .get("file_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                duration_secs: payload
                    .get("duration")
                    .or_else(|| payload.get("duration_seconds"))
                    .or_else(|| payload.get("duration_secs"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32,
                title,
                performer: payload
                    .get("performer")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                mime_type: payload
                    .get("mime_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("audio/mpeg")
                    .to_string(),
                size_bytes: payload
                    .get("size_bytes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                playback_position_secs: 0.0,
                is_playing: false,
                playback_speed: 1.0,
                caption,
            }
        }
        Some("sticker") => {
            let file_id = payload
                .get("file_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let emoji = payload
                .get("emoji")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("✨")
                .to_string();
            let w = payload.get("width").and_then(|v| v.as_u64()).unwrap_or(192) as u32;
            let h = payload
                .get("height")
                .and_then(|v| v.as_u64())
                .unwrap_or(192) as u32;
            MessageContent::Sticker {
                file_id,
                emoji,
                width: if w > 0 { w } else { 192 },
                height: if h > 0 { h } else { 192 },
                is_animated: payload
                    .get("is_animated")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                is_video: payload
                    .get("is_video")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            }
        }
        Some("animation") => {
            let file_id = payload
                .get("file_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let w = payload.get("width").and_then(|v| v.as_u64()).unwrap_or(320) as u32;
            let h = payload
                .get("height")
                .and_then(|v| v.as_u64())
                .unwrap_or(240) as u32;
            MessageContent::Animation {
                file_id,
                width: if w > 0 { w } else { 320 },
                height: if h > 0 { h } else { 240 },
                duration_secs: payload
                    .get("duration")
                    .or_else(|| payload.get("duration_seconds"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32,
                mime_type: payload
                    .get("mime_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("image/gif")
                    .to_string(),
                caption: payload
                    .get("caption")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            }
        }
        Some("contact") => MessageContent::Contact {
            phone_number: payload
                .get("phone_number")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            first_name: payload
                .get("first_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Contact")
                .to_string(),
            last_name: payload
                .get("last_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            user_id: payload
                .get("user_id")
                .and_then(|v| v.as_i64())
                .and_then(|id| u64::try_from(id).ok()),
        },
        Some("location") => MessageContent::Location {
            latitude: payload
                .get("latitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            longitude: payload
                .get("longitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            title: payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or(&hm.text)
                .to_string(),
            address: payload
                .get("address")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        Some("livelocation") | Some("live_location") => MessageContent::LiveLocation {
            latitude: payload
                .get("latitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            longitude: payload
                .get("longitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            heading: payload
                .get("heading")
                .and_then(|v| v.as_u64())
                .map(|n| n as u16),
            live_period_seconds: payload
                .get("live_period_seconds")
                .or_else(|| payload.get("live_period"))
                .and_then(|v| v.as_u64())
                .unwrap_or(900) as u32,
            expires_at_ms: payload.get("expires_at_ms").and_then(|v| v.as_i64()),
        },
        Some("venue") => MessageContent::Venue {
            latitude: payload
                .get("latitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            longitude: payload
                .get("longitude")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            title: payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Venue")
                .to_string(),
            address: payload
                .get("address")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            provider: payload
                .get("provider")
                .or_else(|| payload.get("foursquare_type"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            venue_id: payload
                .get("venue_id")
                .or_else(|| payload.get("foursquare_id"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        },
        Some("webpage") | Some("web_page") => MessageContent::WebPage {
            url: payload
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or(&hm.text)
                .to_string(),
            display_url: payload
                .get("display_url")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            site_name: payload
                .get("site_name")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            title: payload
                .get("title")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            description: payload
                .get("description")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            image_file_id: payload
                .get("image_file_id")
                .or_else(|| payload.get("image_url"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            has_instant_view: payload
                .get("has_instant_view")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        Some("dice") => MessageContent::Dice {
            emoji: payload
                .get("emoji")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("🎲")
                .to_string(),
            value: payload.get("value").and_then(|v| v.as_u64()).unwrap_or(1) as u8,
        },
        Some("todo") => {
            if let Ok(todo) =
                serde_json::from_value::<gpui_telegram_proto::cards::TodoCard>(payload.clone())
            {
                MessageContent::Todo(todo)
            } else {
                MessageContent::Text {
                    text: hm.text.clone(),
                    is_edited: false,
                }
            }
        }
        Some("invoice") => {
            let status_str = payload
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .to_ascii_lowercase();
            let status = match status_str.as_str() {
                "paid" => InvoiceStatus::Paid,
                "refunded" => InvoiceStatus::Refunded,
                _ => InvoiceStatus::Pending,
            };
            MessageContent::Invoice {
                title: payload
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Invoice")
                    .to_string(),
                description: payload
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                amount_stars: payload
                    .get("amount_stars")
                    .or_else(|| payload.get("total_amount"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                currency: payload
                    .get("currency")
                    .and_then(|v| v.as_str())
                    .unwrap_or("XTR")
                    .to_string(),
                status,
                receipt_id: payload
                    .get("receipt_id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
            }
        }
        Some("call") => {
            let is_video = payload
                .get("is_video")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let dur = payload
                .get("duration_seconds")
                .or_else(|| payload.get("duration_secs"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let reason = payload
                .get("discard_reason")
                .or_else(|| payload.get("reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let direction =
                if reason.eq_ignore_ascii_case("missed") || reason.eq_ignore_ascii_case("busy") {
                    CallDirection::Missed
                } else if hm.is_outgoing.unwrap_or(false) {
                    CallDirection::Outgoing
                } else {
                    CallDirection::Incoming
                };
            let status_text = if !reason.is_empty() {
                reason.to_string()
            } else if dur > 0 {
                format!("{}:{:02}", dur / 60, dur % 60)
            } else {
                "Call".to_string()
            };
            MessageContent::Call {
                call_type: if is_video {
                    CallType::Video
                } else {
                    CallType::Voice
                },
                direction,
                duration_secs: dur,
                status_text,
            }
        }
        Some("serviceaction") | Some("service_action") => {
            let action_str = payload
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("custom");
            let svc_text = payload
                .get("text")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&hm.text)
                .to_string();
            MessageContent::Service {
                text: svc_text,
                service_type: decode_service_action_type(action_str),
            }
        }
        Some("htmlwidget") | Some("html_widget") => MessageContent::HtmlWidget {
            html: payload
                .get("html")
                .or_else(|| payload.get("fallback_text"))
                .or_else(|| payload.get("widget_url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            title: payload
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            height: payload
                .get("height")
                .or_else(|| payload.get("height_px"))
                .and_then(|v| v.as_u64())
                .map(|n| n as u32),
        },
        Some("encrypted") => MessageContent::Text {
            text: if crate::views::app_shell::shell_e2ee::is_encrypted_placeholder_text(&hm.text) {
                "🔒 Encrypted message (unable to decrypt on this device)".to_string()
            } else {
                hm.text.clone()
            },
            is_edited: false,
        },
        Some("generativecard") | Some("generative_card") => {
            if let Ok(card) = serde_json::from_value::<gpui_telegram_proto::cards::GenerativeCard>(
                payload.clone(),
            ) {
                MessageContent::GenerativeCard(card)
            } else {
                MessageContent::Text {
                    text: hm.text.clone(),
                    is_edited: false,
                }
            }
        }
        _ => MessageContent::Text {
            text: hm.text.clone(),
            is_edited: payload
                .get("is_edited")
                .and_then(|v| v.as_bool())
                .unwrap_or(hm.edit_date_ms.is_some()),
        },
    }
}

pub fn decode_service_action_type(action: &str) -> ServiceType {
    match action.trim().to_ascii_lowercase().as_str() {
        "chat_created" | "group_created" | "chatcreated" => ServiceType::GroupCreated,
        "member_joined" | "user_joined" | "memberjoined" => ServiceType::UserJoined,
        "member_left" | "user_left" | "memberleft" => ServiceType::UserLeft,
        "title_changed" | "titlechanged" => ServiceType::TitleChanged,
        "photo_changed" | "photochanged" => ServiceType::PhotoChanged,
        "message_pinned" | "pinned_message" | "messagepinned" => ServiceType::PinnedMessage,
        "topic_created" | "topiccreated" => ServiceType::TopicCreated,
        "group_call_started" | "groupcallstarted" => ServiceType::GroupCallStarted,
        "group_call_ended" | "call_ended" | "groupcallended" => ServiceType::CallEnded,
        "ttl_changed" | "ttlchanged" => ServiceType::TtlChanged,
        "boost_applied" | "boostapplied" => ServiceType::BoostApplied,
        "security_key_changed" => ServiceType::SecurityKeyChanged,
        _ => ServiceType::Custom,
    }
}

pub fn proto_poll_card_to_stage_content(
    poll: &gpui_telegram_proto::cards::PollCard,
) -> MessageContent {
    let poll_type = if poll.is_quiz {
        PollType::Quiz
    } else if poll.is_anonymous {
        PollType::Anonymous
    } else {
        PollType::Regular
    };
    let options: Vec<PollOption> = poll
        .options
        .iter()
        .map(|o| PollOption {
            id: u32::from(o.option_id),
            text: o.text.clone(),
            votes: o.vote_count,
            percentage: o.percentage,
            is_selected: o.is_chosen,
            is_correct: poll.correct_option_id == Some(o.option_id),
        })
        .collect();
    let total_votes = poll
        .total_voters
        .max(poll.total_votes)
        .max(options.iter().map(|o| o.votes).sum());
    let selected_option_id = options.iter().find(|o| o.is_selected).map(|o| o.id);
    MessageContent::Poll {
        question: poll.question.clone(),
        poll_type,
        options,
        total_votes,
        is_closed: poll.is_closed,
        selected_option_id,
    }
}

pub fn apply_poll_card_meta(
    meta: &mut MessageRichMeta,
    poll: &gpui_telegram_proto::cards::PollCard,
) {
    let pid = if poll.poll_id > 0 {
        Some(poll.poll_id)
    } else {
        poll.id.parse::<u64>().ok().filter(|&v| v > 0)
    };
    if let Some(id) = pid {
        meta.poll_id = Some(id);
    }
    meta.poll_allows_multiple = poll.allows_multiple_answers;
    meta.poll_is_anonymous = poll.is_anonymous;
    meta.poll_close_date = poll.close_date;
    meta.poll_selected_ids = poll
        .options
        .iter()
        .filter(|o| o.is_chosen)
        .map(|o| u32::from(o.option_id))
        .collect();
    if let Some(ref sol) = poll.solution {
        let trimmed = sol.trim();
        if !trimmed.is_empty() {
            meta.quiz_explanation = Some(trimmed.to_string());
        }
    }
}

/// Extracts sidecar `MessageRichMeta` (entities, envelope flags, poll metadata, reaction voters)
/// from an authoritative server `HistoricalMessage`.
pub fn extract_historical_message_meta(hm: &HistoricalMessage) -> MessageRichMeta {
    let mut meta = MessageRichMeta::default();
    meta.timestamp_unix = hm.date.unwrap_or(0);
    meta.grouped_id = hm.grouped_id;
    meta.is_spoiler_media = hm.media_spoiler;
    meta.invert_caption = hm.invert_caption;
    meta.via_bot_id = hm.via_bot_id;
    meta.views_count = hm.views.map(|v| v as u32);
    meta.post_author = hm
        .post_author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    meta.discussion_chat_id = hm
        .discussion_chat_id
        .and_then(|id| u64::try_from(id).ok())
        .filter(|&id| id > 0);
    meta.comments_count = hm.comments_count;
    if let Some(ms) = hm.edit_date_ms {
        meta.edit_date = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
            .or_else(|| Some("edited".to_string()));
    }
    if let Some(fwd_cid) = hm.forward_from_chat_id {
        meta.forward_from = Some(ForwardHeader {
            sender_name: format!("Chat #{}", fwd_cid),
            peer_id: u64::try_from(fwd_cid).ok(),
            origin_date: None,
            via_bot: None,
        });
    }
    for r in &hm.reactions {
        if !r.user_ids.is_empty() {
            meta.reaction_voters
                .insert(r.emoji.clone(), r.user_ids.clone());
        }
    }

    let proto_entities: Vec<gpui_telegram_proto::message::MessageEntity> =
        if !hm.entities.is_empty() {
            hm.entities.clone()
        } else if let Some(val) = hm.content.as_ref() {
            let payload = val.get("data").unwrap_or(val);
            payload
                .get("entities")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
    meta.entities = proto_entities.iter().map(proto_entity_to_rich).collect();

    if let Some(val) = hm.content.as_ref() {
        let kind_lower = val
            .get("kind")
            .or_else(|| val.get("type"))
            .and_then(|v| v.as_str())
            .map(str::to_ascii_lowercase);
        let payload = val.get("data").unwrap_or(val);
        if kind_lower.as_deref() == Some("poll") {
            meta.poll_id = payload
                .get("poll_id")
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    payload
                        .get("id")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .filter(|&id| id > 0);
            meta.poll_allows_multiple = payload
                .get("allows_multiple_answers")
                .or_else(|| payload.get("multiple_choice"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            meta.poll_is_anonymous = payload
                .get("is_anonymous")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            meta.poll_hide_results_until_close = payload
                .get("hide_results_until_close")
                .or_else(|| payload.get("hide_results_until_closes"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            meta.poll_close_date = payload.get("close_date").and_then(|v| v.as_i64());
            meta.poll_revoting_disabled = payload
                .get("revoting_disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            meta.quiz_explanation = payload
                .get("solution")
                .or_else(|| payload.get("explanation"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if let Some(opts) = payload.get("options").and_then(|v| v.as_array()) {
                meta.poll_selected_ids = opts
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, o)| {
                        let chosen = o
                            .get("is_chosen")
                            .or_else(|| o.get("chosen"))
                            .or_else(|| o.get("is_selected"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        chosen.then(|| {
                            o.get("option_id")
                                .or_else(|| o.get("id"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(idx as u64) as u32
                        })
                    })
                    .collect();
            }
        } else if matches!(
            kind_lower.as_deref(),
            Some("htmlwidget") | Some("html_widget")
        ) {
            meta.html_widget_url = payload
                .get("widget_url")
                .or_else(|| payload.get("url"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            meta.html_widget_bot_id = payload
                .get("bot_id")
                .or_else(|| payload.get("bot_user_id"))
                .and_then(|v| v.as_u64())
                .filter(|&id| id > 0)
                .or_else(|| (hm.sender_id > 0).then_some(hm.sender_id));
            meta.html_widget_state_json = payload
                .get("state_json")
                .and_then(|v| {
                    v.as_str()
                        .map(ToString::to_string)
                        .or_else(|| serde_json::to_string(v).ok())
                })
                .filter(|s| !s.trim().is_empty());
        }
    }
    meta
}

/// Groups consecutive `MessageContent::Media` items sharing the same `sender_id` and non-zero
/// `grouped_id` (up to 10 tiles) into a single `MessageContent::Album` bubble.
pub fn group_album_messages(
    models: Vec<MessageItemModel>,
    metas: &HashMap<u64, MessageRichMeta>,
) -> Vec<MessageItemModel> {
    let mut out: Vec<MessageItemModel> = Vec::with_capacity(models.len());
    let mut i = 0usize;
    while i < models.len() {
        let gid = metas
            .get(&models[i].id)
            .and_then(|m| m.grouped_id)
            .filter(|&g| g != 0);
        if let (Some(group_id), MessageContent::Media { .. }) = (gid, &models[i].content) {
            let sender_id = models[i].sender_id;
            let mut end = i + 1;
            while end < models.len() && (end - i) < 10 {
                let next_gid = metas
                    .get(&models[end].id)
                    .and_then(|m| m.grouped_id)
                    .filter(|&g| g != 0);
                if next_gid == Some(group_id)
                    && models[end].sender_id == sender_id
                    && matches!(models[end].content, MessageContent::Media { .. })
                {
                    end += 1;
                } else {
                    break;
                }
            }
            if end - i >= 2 {
                let mut first = models[i].clone();
                let mut items = Vec::with_capacity(end - i);
                let mut merged_caption: Option<String> = None;
                for m in &models[i..end] {
                    if let MessageContent::Media {
                        media_type,
                        url,
                        width,
                        height,
                        caption,
                        ..
                    } = &m.content
                    {
                        if merged_caption.is_none() {
                            if let Some(c) =
                                caption.as_deref().map(str::trim).filter(|s| !s.is_empty())
                            {
                                merged_caption = Some(c.to_string());
                            }
                        }
                        let aspect = if *height > 0 && *width > 0 {
                            *width as f32 / *height as f32
                        } else {
                            1.33
                        };
                        items.push(AlbumItem {
                            id: m.id,
                            media_type: *media_type,
                            url: url.clone(),
                            aspect_ratio: aspect,
                            preview_color: 0x1E293B,
                            caption: caption.clone(),
                        });
                    }
                }
                first.content = MessageContent::Album {
                    items,
                    caption: merged_caption,
                };
                out.push(first);
                i = end;
                continue;
            }
        }
        out.push(models[i].clone());
        i += 1;
    }
    out
}

/// Companion historical decoder that attempts live E2EE decryption when `E2eeManager` + state are provided.
pub fn decode_historical_content_with_e2ee(
    hm: &HistoricalMessage,
    e2ee: Option<&gpui_telegram_client::E2eeManager>,
    state: Option<&mut crate::views::app_shell::shell_e2ee::ShellE2eeState>,
    local_store: Option<&gpui_telegram_client::cache::local_store::LocalStore>,
    chat_id: u64,
    lang: &str,
) -> MessageContent {
    if let (Some(mgr), Some(st), Some(store), Some(env)) = (
        e2ee,
        state,
        local_store,
        hm.content
            .as_ref()
            .and_then(crate::views::app_shell::shell_e2ee::extract_encrypted_envelope_from_value),
    ) {
        let (outcome, _) = crate::views::app_shell::shell_e2ee::decrypt_envelope_cached(
            mgr,
            st,
            store,
            chat_id,
            hm.message_id,
            hm.sender_id,
            &env,
            lang,
        );
        return match outcome {
            crate::views::app_shell::shell_e2ee::DecryptedEnvelopeOutcome::Plaintext(pt) => {
                MessageContent::Text {
                    text: pt,
                    is_edited: false,
                }
            }
            crate::views::app_shell::shell_e2ee::DecryptedEnvelopeOutcome::SenderKeyDistributionControl => {
                MessageContent::Text {
                    text: String::new(),
                    is_edited: false,
                }
            }
            crate::views::app_shell::shell_e2ee::DecryptedEnvelopeOutcome::Undecryptable(fb) => {
                MessageContent::Text {
                    text: fb,
                    is_edited: false,
                }
            }
        };
    }
    decode_historical_content(hm)
}

pub fn apply_fenced_chat_list_response(
    fence: &SessionRequestFence,
    is_authenticated: bool,
    current_auth_gen: u64,
    current_req_gen: u64,
    current_token: Option<&str>,
    current_user_id: Option<u64>,
    sidebar: &mut ChatSidebar,
    stage: &mut ConversationStage,
    inspector: &mut ContextInspector,
    chats: &[ChatSummary],
) -> bool {
    if !fence.matches(
        is_authenticated,
        current_auth_gen,
        current_req_gen,
        current_token,
        current_user_id,
    ) {
        return false;
    }
    apply_authoritative_chat_list(sidebar, stage, inspector, chats);
    true
}

fn message_content_preview(content: &MessageContent) -> String {
    match content {
        MessageContent::Text { text, .. } => text.clone(),
        MessageContent::Media { caption, .. } => {
            caption.clone().unwrap_or_else(|| "Media".to_string())
        }
        MessageContent::Voice { duration_secs, .. } => format!("Voice ({duration_secs}s)"),
        MessageContent::VideoNote { duration_secs, .. } => format!("Video note ({duration_secs}s)"),
        MessageContent::Album { caption, .. } => {
            caption.clone().unwrap_or_else(|| "Album".to_string())
        }
        MessageContent::Location { title, .. } => title.clone(),
        MessageContent::Poll { question, .. } => question.clone(),
        MessageContent::Service { text, .. } => text.clone(),
        MessageContent::Call { status_text, .. } => status_text.clone(),
        MessageContent::Story { caption, .. } => caption.clone(),
        MessageContent::Invoice { title, .. } => title.clone(),
        MessageContent::BotKeyboard { .. } => "Keyboard".to_string(),
        MessageContent::GenerativeCard(card) => card.title.clone(),
        MessageContent::LocalBotAssistCard(card) => match card.subagent_card.as_ref() {
            Some(crate::views::stage::cards::BotAssistCard::MiniAppReviewAuth(review)) => {
                format!("[小程序审核 · {}]", review.app_name)
            }
            _ => "[安全存储卡片]".to_string(),
        },
        MessageContent::AgentPlanCard(plan) => plan.summary_text(true),
        MessageContent::ContextCompactionMarker(marker) => marker.summary_text(true),
        MessageContent::Document {
            file_name, caption, ..
        } => caption.clone().unwrap_or_else(|| format!("📄 {file_name}")),
        MessageContent::Audio {
            title,
            performer,
            duration_secs,
            caption,
            ..
        } => caption.clone().unwrap_or_else(|| {
            let label = title.as_deref().or(performer.as_deref()).unwrap_or("Audio");
            format!("🎵 {label} ({duration_secs}s)")
        }),
        MessageContent::Sticker { emoji, .. } => format!("{emoji} Sticker"),
        MessageContent::Animation { caption, .. } => {
            caption.clone().unwrap_or_else(|| "GIF".to_string())
        }
        MessageContent::Contact {
            first_name,
            last_name,
            ..
        } => {
            let full = match last_name.as_deref() {
                Some(ln) if !ln.is_empty() => format!("{first_name} {ln}"),
                _ => first_name.clone(),
            };
            format!("👤 {full}")
        }
        MessageContent::LiveLocation { .. } => "📍 Live Location".to_string(),
        MessageContent::Venue { title, .. } => format!("📍 {title}"),
        MessageContent::WebPage { title, url, .. } => title.clone().unwrap_or_else(|| url.clone()),
        MessageContent::Dice { emoji, value } => format!("{emoji} ({value})"),
        MessageContent::Todo(todo) => format!("☑️ {}", todo.title),
        MessageContent::HtmlWidget { title, .. } => title
            .clone()
            .unwrap_or_else(|| "Interactive Widget".to_string()),
    }
}

pub fn resolve_reply_references(models: &mut [MessageItemModel], existing: &[MessageItemModel]) {
    let mut index: HashMap<u64, (String, String)> = existing
        .iter()
        .map(|m| {
            (
                m.id,
                (m.sender_name.clone(), message_content_preview(&m.content)),
            )
        })
        .collect();
    for m in models.iter() {
        index.insert(
            m.id,
            (m.sender_name.clone(), message_content_preview(&m.content)),
        );
    }
    for m in models.iter_mut() {
        if let Some(ref mut reply) = m.reply_to {
            if let Some((orig_sender, orig_preview)) = index.get(&reply.message_id) {
                if reply.sender_name.is_empty() {
                    reply.sender_name = orig_sender.clone();
                }
                if reply.snippet.is_empty() {
                    reply.snippet = orig_preview.clone();
                }
            }
            if reply.sender_name.is_empty() {
                reply.sender_name = "Reply".to_string();
            }
            if reply.snippet.is_empty() {
                reply.snippet = format!("Message #{}", reply.message_id);
            }
        }
    }
}

/// Converts a persisted `CachedChatHistorySnapshot` into stage `MessageItemModel` rows
/// with rich sender/keyboard metadata and resolved reply references for instant 0ms hydration.
pub fn build_cached_history_models(
    messages: &[HistoricalMessage],
    rich_messages: &[HermesRichMessageDto],
    self_user_id: u64,
    peer_name: &str,
    peer_initials: &str,
    peer_color: u32,
) -> Vec<MessageItemModel> {
    let mut models: Vec<MessageItemModel> = messages
        .iter()
        .map(|hm| {
            historical_message_to_model(hm, self_user_id, peer_name, peer_initials, peer_color)
        })
        .collect();
    if !rich_messages.is_empty() {
        overlay_rich_message_metadata(&mut models, rich_messages);
    }
    resolve_reply_references(&mut models, &[]);
    models
}

#[allow(clippy::too_many_arguments)]
pub fn apply_fenced_history_response(
    fence: &SessionRequestFence,
    is_authenticated: bool,
    current_auth_gen: u64,
    current_history_req_gen: u64,
    current_token: Option<&str>,
    current_user_id: Option<u64>,
    sidebar: &ChatSidebar,
    stage: &mut ConversationStage,
    chat_id: u64,
    messages: Vec<HistoricalMessage>,
) -> bool {
    apply_fenced_history_response_preserving(
        fence,
        is_authenticated,
        current_auth_gen,
        current_history_req_gen,
        current_token,
        current_user_id,
        sidebar,
        stage,
        chat_id,
        messages,
        &std::collections::HashSet::new(),
    )
}

/// Decodes persisted SQLite `PersistedLocalChatMessage` records into strictly-local
/// `MessageItemModel`s plus their `(local_msg_id, anchor_remote_msg_id, created_at_ms)` anchors.
pub fn decode_persisted_local_chat_messages(
    entries: &[gpui_telegram_client::cache::PersistedLocalChatMessage],
) -> (Vec<MessageItemModel>, Vec<(u64, u64, i64)>) {
    let mut models = Vec::with_capacity(entries.len());
    let mut anchors = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Ok(mut model) = serde_json::from_str::<MessageItemModel>(&entry.payload_json) {
            if matches!(
                &model.content,
                MessageContent::ContextCompactionMarker(marker)
                    if marker.status == gpui_telegram_agent::ContextCompactionStatus::Running
            ) {
                continue;
            }
            if let MessageContent::LocalBotAssistCard(ref mut card) = model.content {
                if let Some(crate::views::stage::cards::BotAssistCard::MiniAppReviewAuth(
                    ref mut review,
                )) = card.subagent_card
                {
                    if review.phase
                        == crate::views::stage::cards::MiniAppReviewCardPhase::Reviewing
                    {
                        review.phase = crate::views::stage::cards::MiniAppReviewCardPhase::Failed;
                        review.is_publishing_step = false;
                        let msg =
                            "上次审核或上架任务因应用重启中断，请点击重试继续。".to_string();
                        review.error_message = Some(msg.clone());
                        card.payload
                            .set_status(bot_browser::AssistCardStatus::Denied, Some(msg));
                    }
                }
            }
            if model.is_local_only() {
                anchors.push((model.id, entry.anchor_remote_msg_id, entry.created_at_ms));
                models.push(model);
            }
        }
    }
    (models, anchors)
}

fn local_semantic_dedup_key(msg: &MessageItemModel) -> Option<String> {
    match &msg.content {
        MessageContent::LocalBotAssistCard(card) => Some(format!("card:{}", card.card_id())),
        MessageContent::AgentPlanCard(plan) => Some(format!("plan:{}", plan.plan_id)),
        MessageContent::ContextCompactionMarker(marker) => {
            Some(format!("compaction:{}", marker.compaction_id))
        }
        _ => None,
    }
}

/// Deduplicates strictly-local messages across prioritized sources (e.g., active stage ->
/// background `chat_histories` -> SQLite-persisted local store), preferring the first
/// (freshest) occurrence of each `id` or semantic card key (`card_id` / `plan_id` / `compaction_id`).
pub fn collect_unique_local_only_messages<'a>(
    sources: impl IntoIterator<Item = &'a [MessageItemModel]>,
) -> Vec<MessageItemModel> {
    let mut seen_ids: HashSet<u64> = HashSet::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut out: Vec<MessageItemModel> = Vec::new();
    for list in sources {
        for m in list {
            if !m.is_local_only() {
                continue;
            }
            if seen_ids.contains(&m.id) {
                continue;
            }
            if let Some(key) = local_semantic_dedup_key(m) {
                if seen_keys.contains(&key) {
                    continue;
                }
                seen_keys.insert(key);
            }
            seen_ids.insert(m.id);
            out.push(m.clone());
        }
    }
    out
}

/// Reconciles authoritative `server_models`, unsent `sending_messages`, and strictly-local
/// `local_only_messages` into a single chronological transcript using `local_message_anchors`
/// (`local_msg_id -> (anchor_remote_msg_id, created_at_ms)`).
///
/// - Anchored local messages stay immediately after their anchored remote message (or in the
///   corresponding gap if that remote message was deleted), preserving `(created_at_ms, id)` order.
/// - Unanchored local messages (e.g., synthetic local inserts without anchor metadata) are
///   appended after remote messages in their original relative order.
pub fn reconcile_remote_and_local_messages(
    server_models: Vec<MessageItemModel>,
    sending_messages: Vec<MessageItemModel>,
    local_only_messages: Vec<MessageItemModel>,
    local_message_anchors: &HashMap<u64, (u64, i64)>,
) -> Vec<MessageItemModel> {
    let server_ids: HashSet<u64> = server_models.iter().map(|m| m.id).collect();
    let mut dedup_sending: Vec<MessageItemModel> = Vec::new();
    let mut sending_ids: HashSet<u64> = HashSet::new();
    for s in sending_messages {
        if !server_ids.contains(&s.id) && sending_ids.insert(s.id) {
            dedup_sending.push(s);
        }
    }

    let mut anchored: Vec<(u64, i64, usize, MessageItemModel)> = Vec::new();
    let mut unanchored: Vec<MessageItemModel> = Vec::new();
    for (idx, m) in local_only_messages.into_iter().enumerate() {
        if server_ids.contains(&m.id) || sending_ids.contains(&m.id) {
            continue;
        }
        if let Some(&(anchor_id, created_at_ms)) = local_message_anchors.get(&m.id) {
            anchored.push((anchor_id, created_at_ms, idx, m));
        } else {
            unanchored.push(m);
        }
    }
    anchored
        .sort_by_key(|(anchor_id, created_at_ms, idx, m)| (*anchor_id, *created_at_ms, m.id, *idx));

    let mut sending_anchored: HashMap<u64, Vec<MessageItemModel>> = HashMap::new();
    let mut non_sending_anchored: Vec<(u64, MessageItemModel)> = Vec::with_capacity(anchored.len());
    for (anchor_id, _, _, m) in anchored {
        if sending_ids.contains(&anchor_id) {
            sending_anchored.entry(anchor_id).or_default().push(m);
        } else {
            non_sending_anchored.push((anchor_id, m));
        }
    }

    let mut reconciled = Vec::with_capacity(
        server_models.len()
            + dedup_sending.len()
            + non_sending_anchored.len()
            + sending_anchored.values().map(Vec::len).sum::<usize>()
            + unanchored.len(),
    );

    let server_is_monotonic = server_models.windows(2).all(|w| w[0].id <= w[1].id);
    if server_is_monotonic {
        // Fast path: O(M + S + A) linear two-pointer merge over pre-sorted anchored locals.
        // Items with `anchor_id == 0` live in `0..zero_end` and are only matched by an exact
        // `cur_id == 0` server message; otherwise they belong in trailing Step 4 in sorted order.
        let zero_end = non_sending_anchored.partition_point(|(aid, _)| *aid == 0);
        let mut iter = non_sending_anchored.into_iter();
        let mut zero_items: Vec<MessageItemModel> = Vec::with_capacity(zero_end);
        for _ in 0..zero_end {
            if let Some((_, m)) = iter.next() {
                zero_items.push(m);
            }
        }
        let mut rest = iter.peekable();

        // 1. Anchored local items with `0 < anchor_id < first_server.id`.
        if let Some(first_server) = server_models.first() {
            let first_id = first_server.id;
            while let Some(&(aid, _)) = rest.peek() {
                if aid < first_id {
                    if let Some((_, m)) = rest.next() {
                        reconciled.push(m);
                    }
                } else {
                    break;
                }
            }
        }

        // 2. Interleave server messages with local items anchored to them (or to a deleted message
        //    falling strictly between `cur.id` and `next.id`).
        let mut server_iter = server_models.into_iter().peekable();
        while let Some(s_msg) = server_iter.next() {
            let cur_id = s_msg.id;
            let next_id_opt = server_iter.peek().map(|m| m.id);
            reconciled.push(s_msg);

            if cur_id == 0 && !zero_items.is_empty() {
                reconciled.append(&mut zero_items);
            }
            while let Some(&(aid, _)) = rest.peek() {
                let exact = aid == cur_id;
                let in_deleted_gap =
                    next_id_opt.is_some_and(|next_id| aid > cur_id && aid < next_id);
                if exact || in_deleted_gap {
                    if let Some((_, m)) = rest.next() {
                        reconciled.push(m);
                    }
                } else {
                    break;
                }
            }
        }

        // 3. Re-append unsent local `Sending` drafts, along with any local cards anchored to their nonce.
        for sending in dedup_sending {
            let sid = sending.id;
            reconciled.push(sending);
            if let Some(bucket) = sending_anchored.remove(&sid) {
                reconciled.extend(bucket);
            }
        }

        // 4. Append any remaining anchored local messages (anchor_id == 0 or > last_server.id)
        //    followed by unanchored local messages in their existing relative order.
        reconciled.extend(zero_items);
        reconciled.extend(rest.map(|(_, m)| m));
        reconciled.extend(unanchored);
    } else {
        // General fallback for unsorted server_models: O((M + A) log A + S) via BTreeMap range drain.
        use std::collections::BTreeMap;
        use std::ops::Bound::Excluded;

        let mut by_anchor: BTreeMap<u64, Vec<MessageItemModel>> = BTreeMap::new();
        for (aid, m) in non_sending_anchored {
            by_anchor.entry(aid).or_default().push(m);
        }

        if let Some(first_server) = server_models.first() {
            if first_server.id > 1 {
                let pre_keys: Vec<u64> = by_anchor
                    .range(1..first_server.id)
                    .map(|(&k, _)| k)
                    .collect();
                for k in pre_keys {
                    if let Some(bucket) = by_anchor.remove(&k) {
                        reconciled.extend(bucket);
                    }
                }
            }
        }

        let mut server_iter = server_models.into_iter().peekable();
        while let Some(s_msg) = server_iter.next() {
            let cur_id = s_msg.id;
            let next_id_opt = server_iter.peek().map(|m| m.id);
            reconciled.push(s_msg);

            if let Some(bucket) = by_anchor.remove(&cur_id) {
                reconciled.extend(bucket);
            }
            if let Some(next_id) = next_id_opt {
                if next_id > cur_id.saturating_add(1) {
                    let gap_keys: Vec<u64> = by_anchor
                        .range((Excluded(cur_id), Excluded(next_id)))
                        .map(|(&k, _)| k)
                        .collect();
                    for k in gap_keys {
                        if let Some(bucket) = by_anchor.remove(&k) {
                            reconciled.extend(bucket);
                        }
                    }
                }
            }
        }

        for sending in dedup_sending {
            let sid = sending.id;
            reconciled.push(sending);
            if let Some(bucket) = sending_anchored.remove(&sid) {
                reconciled.extend(bucket);
            }
        }

        for (_, bucket) in by_anchor {
            reconciled.extend(bucket);
        }
        reconciled.extend(unanchored);
    }

    reconciled
}

/// Applies authoritative server-fetched chat history for `chat_id`, updating remote messages
/// normally while preserving existing strictly-local items (both in-memory and optionally
/// SQLite-persisted) and unsent `DeliveryStatus::Sending` drafts in chronological order.
pub fn apply_authoritative_chat_history_with_locals(
    stage: &mut ConversationStage,
    chat_id: u64,
    mut server_models: Vec<MessageItemModel>,
    protected_reaction_msg_ids: &HashSet<u64>,
    persisted_locals: &[MessageItemModel],
) {
    server_models.retain(|m| !stage.is_side_chat_server_message(chat_id, m.id));
    let viewing_main = stage.is_viewing_main_chat(chat_id);
    let active_snapshot: Vec<MessageItemModel> = if viewing_main {
        stage.messages.clone()
    } else {
        Vec::new()
    };
    let hist_snapshot: Vec<MessageItemModel> = stage
        .chat_histories
        .get(&chat_id)
        .cloned()
        .unwrap_or_default();

    let primary_existing: &[MessageItemModel] = if viewing_main && !active_snapshot.is_empty() {
        &active_snapshot
    } else {
        &hist_snapshot
    };

    let mut existing_by_id: HashMap<u64, &MessageItemModel> =
        HashMap::with_capacity(primary_existing.len());
    for prev in primary_existing {
        existing_by_id.insert(prev.id, prev);
    }

    for m in &mut server_models {
        if let Some(prev) = existing_by_id.get(&m.id) {
            if protected_reaction_msg_ids.contains(&m.id) {
                m.reactions = prev.reactions.clone();
            }
            m.is_pinned = m.is_pinned || prev.is_pinned;
        }
    }

    let mut sending_messages: Vec<MessageItemModel> = Vec::new();
    let mut seen_sending_ids: HashSet<u64> = HashSet::new();
    for prev in active_snapshot.iter().chain(hist_snapshot.iter()) {
        if !prev.is_local_only()
            && (prev.delivery_status == DeliveryStatus::Sending
                || stage.pending_local_bot_nonces.contains(&prev.id))
            && seen_sending_ids.insert(prev.id)
        {
            sending_messages.push(prev.clone());
        }
    }

    let local_only_messages = collect_unique_local_only_messages([
        active_snapshot.as_slice(),
        hist_snapshot.as_slice(),
        persisted_locals,
    ]);

    let reconciled = reconcile_remote_and_local_messages(
        server_models,
        sending_messages,
        local_only_messages,
        &stage.local_message_anchors,
    );

    stage.loaded_history_chats.insert(chat_id);
    if viewing_main {
        stage.is_loading_history = false;
        stage.messages = reconciled.clone();
        stage.row_height_cache.rebuild_prefix_sums(&stage.messages);
    }
    stage.chat_histories.insert(chat_id, reconciled);
}

/// Applies authoritative server-fetched chat history for `chat_id`, updating remote messages
/// normally while preserving existing strictly-local `MessageContent::LocalBotAssistCard` items
/// (and unsent `DeliveryStatus::Sending` drafts) in chronological order.
pub fn apply_authoritative_chat_history(
    stage: &mut ConversationStage,
    chat_id: u64,
    server_models: Vec<MessageItemModel>,
    protected_reaction_msg_ids: &HashSet<u64>,
) {
    apply_authoritative_chat_history_with_locals(
        stage,
        chat_id,
        server_models,
        protected_reaction_msg_ids,
        &[],
    );
}

#[allow(clippy::too_many_arguments)]
pub fn apply_fenced_history_response_preserving(
    fence: &SessionRequestFence,
    is_authenticated: bool,
    current_auth_gen: u64,
    current_history_req_gen: u64,
    current_token: Option<&str>,
    current_user_id: Option<u64>,
    sidebar: &ChatSidebar,
    stage: &mut ConversationStage,
    chat_id: u64,
    messages: Vec<HistoricalMessage>,
    protected_reaction_msg_ids: &std::collections::HashSet<u64>,
) -> bool {
    apply_fenced_history_response_preserving_with_locals(
        fence,
        is_authenticated,
        current_auth_gen,
        current_history_req_gen,
        current_token,
        current_user_id,
        sidebar,
        stage,
        chat_id,
        messages,
        protected_reaction_msg_ids,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_fenced_history_response_preserving_with_locals(
    fence: &SessionRequestFence,
    is_authenticated: bool,
    current_auth_gen: u64,
    current_history_req_gen: u64,
    current_token: Option<&str>,
    current_user_id: Option<u64>,
    sidebar: &ChatSidebar,
    stage: &mut ConversationStage,
    chat_id: u64,
    messages: Vec<HistoricalMessage>,
    protected_reaction_msg_ids: &std::collections::HashSet<u64>,
    persisted_locals: &[MessageItemModel],
) -> bool {
    if !fence.matches(
        is_authenticated,
        current_auth_gen,
        current_history_req_gen,
        current_token,
        current_user_id,
    ) {
        return false;
    }
    let Some(dialog) = sidebar.dialogs.iter().find(|d| d.id == chat_id) else {
        return false;
    };

    for hm in &messages {
        let extracted = extract_historical_message_meta(hm);
        if let Some(existing) = stage.message_meta.get_mut(&hm.message_id) {
            if extracted.timestamp_unix > 0 {
                existing.timestamp_unix = extracted.timestamp_unix;
            }
            existing.entities = extracted.entities;
            existing.grouped_id = extracted.grouped_id.or(existing.grouped_id);
            existing.is_spoiler_media = extracted.is_spoiler_media;
            existing.invert_caption = extracted.invert_caption;
            existing.via_bot_id = extracted.via_bot_id.or(existing.via_bot_id);
            existing.views_count = extracted.views_count.or(existing.views_count);
            existing.post_author = extracted
                .post_author
                .or_else(|| existing.post_author.clone());
            existing.edit_date = extracted.edit_date.or_else(|| existing.edit_date.clone());
            if extracted.forward_from.is_some() {
                existing.forward_from = extracted.forward_from;
            }
            if !extracted.reaction_voters.is_empty() {
                existing.reaction_voters = extracted.reaction_voters;
            }
            if extracted.poll_id.is_some() {
                existing.poll_id = extracted.poll_id;
                existing.poll_allows_multiple = extracted.poll_allows_multiple;
                existing.poll_selected_ids = extracted.poll_selected_ids;
                existing.poll_is_anonymous = extracted.poll_is_anonymous;
                existing.poll_hide_results_until_close = extracted.poll_hide_results_until_close;
                existing.poll_close_date = extracted.poll_close_date;
                existing.poll_revoting_disabled = extracted.poll_revoting_disabled;
                if extracted.quiz_explanation.is_some() {
                    existing.quiz_explanation = extracted.quiz_explanation;
                }
            }
            if extracted.html_widget_url.is_some() {
                existing.html_widget_url = extracted.html_widget_url;
            }
            if extracted.html_widget_bot_id.is_some() {
                existing.html_widget_bot_id = extracted.html_widget_bot_id;
            }
            if extracted.html_widget_state_json.is_some() {
                existing.html_widget_state_json = extracted.html_widget_state_json;
            }
        } else {
            stage.message_meta.insert(hm.message_id, extracted);
        }
    }

    let mut models: Vec<MessageItemModel> = messages
        .iter()
        .map(|hm| {
            historical_message_to_model(
                hm,
                fence.user_id,
                &dialog.peer_name,
                &dialog.avatar_initials,
                dialog.avatar_color,
            )
        })
        .collect();
    models = group_album_messages(models, &stage.message_meta);

    let existing_refs: Vec<MessageItemModel> = if stage.is_viewing_main_chat(chat_id) {
        stage.messages.clone()
    } else {
        stage
            .chat_histories
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    };
    resolve_reply_references(&mut models, &existing_refs);

    let mut effective_protected = protected_reaction_msg_ids.clone();
    for hm in &messages {
        if !hm.has_authoritative_reactions() {
            effective_protected.insert(hm.message_id);
        }
    }

    let should_scroll_to_bottom = stage.is_viewing_main_chat(chat_id)
        && (stage.messages.is_empty() || stage.is_anchored_to_bottom || stage.is_at_bottom());
    apply_authoritative_chat_history_with_locals(
        stage,
        chat_id,
        models,
        &effective_protected,
        persisted_locals,
    );
    if should_scroll_to_bottom {
        stage.scroll_to_bottom();
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeSendDecision {
    /// Compose mode is open with 0 selected recipients -> block send, restore draft, prompt user.
    BlockedEmptyRecipients,
    /// A compose group/DM creation request is already in flight -> prevent duplicate submission.
    BlockedPendingCreation,
    /// Exactly 1 recipient selected -> open/create 1:1 DM and dispatch opening message.
    DirectMessage {
        recipient: crate::views::chat_sidebar::ComposeRecipientChip,
    },
    /// 2+ recipients selected -> create multi-member group (humans/bots/mixed) and dispatch opening message.
    CreateGroup {
        title: String,
        recipients: Vec<crate::views::chat_sidebar::ComposeRecipientChip>,
        member_ids: Vec<u64>,
        member_usernames: Vec<String>,
    },
}

/// Evaluates how a composer submit during Apple/Grok compose mode should be routed.
pub fn evaluate_compose_send_decision(
    sidebar: &ChatSidebar,
    account_name: Option<&str>,
) -> ComposeSendDecision {
    if sidebar.compose_draft.pending_creation.is_some() {
        return ComposeSendDecision::BlockedPendingCreation;
    }
    let recipients = &sidebar.compose_draft.selected_recipients;
    if recipients.is_empty() {
        return ComposeSendDecision::BlockedEmptyRecipients;
    }
    if recipients.len() == 1 {
        return ComposeSendDecision::DirectMessage {
            recipient: recipients[0].clone(),
        };
    }
    let title = sidebar.effective_compose_group_title(account_name);
    let mut member_ids = Vec::new();
    let mut member_usernames = Vec::new();
    for chip in recipients {
        if chip.user_id > 0 && !member_ids.contains(&chip.user_id) {
            member_ids.push(chip.user_id);
        }
        if let Some(ref un) = chip.username {
            let clean = un.trim().trim_start_matches('@').to_string();
            if !clean.is_empty()
                && !member_usernames
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&clean))
            {
                member_usernames.push(clean);
            }
        }
    }
    ComposeSendDecision::CreateGroup {
        title,
        recipients: recipients.clone(),
        member_ids,
        member_usernames,
    }
}

pub fn validate_selected_send_target(
    is_authenticated: bool,
    token: Option<&str>,
    user_id: Option<u64>,
    sidebar: &ChatSidebar,
    stage: &ConversationStage,
) -> Option<VerifiedSendTarget> {
    if !is_authenticated {
        return None;
    }
    // P0 guard: never leak a composer send into a previously selected chat while compose mode is open,
    // and block composer submission while an unstarted bot's START bar replaces the composer.
    if sidebar.is_apple_compose_active() || stage.show_bot_start_bar {
        return None;
    }
    let has_token = token.is_some_and(|t| !t.trim().is_empty());
    let uid = user_id.filter(|&id| id > 0)?;
    if !has_token {
        return None;
    }
    let chat_id = sidebar.active_chat_id?;
    if stage.active_chat_id != Some(chat_id) {
        return None;
    }
    let dialog = sidebar.dialogs.iter().find(|d| d.id == chat_id)?;
    Some(VerifiedSendTarget {
        chat_id,
        user_id: uid,
        peer_name: dialog.peer_name.clone(),
    })
}

pub fn try_consume_composer_for_send(
    is_authenticated: bool,
    token: Option<&str>,
    user_id: Option<u64>,
    sidebar: &ChatSidebar,
    stage: &ConversationStage,
    composer: &mut CanonicalComposer,
) -> Option<(VerifiedSendTarget, String)> {
    let candidate = composer.submitted_message.take()?;
    if candidate.trim().is_empty() {
        return None;
    }
    let Some(target) =
        validate_selected_send_target(is_authenticated, token, user_id, sidebar, stage)
    else {
        if composer.text().trim().is_empty() {
            composer.set_text(candidate);
        }
        return None;
    };

    composer.clear();
    Some((target, candidate))
}

#[cfg(test)]
mod reconcile_perf_tests {
    use super::*;
    use crate::views::conversation_stage::{
        AgentPlanCardModel, MessageContent, MessageDirection,
    };

    fn make_server_msg(id: u64) -> MessageItemModel {
        MessageItemModel {
            id,
            sender_id: 1,
            sender_name: "Alice".to_string(),
            avatar_initials: "A".to_string(),
            avatar_color: 0x3B82F6,
            direction: MessageDirection::Incoming,
            timestamp: "12:00".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: format!("msg {id}"),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        }
    }

    fn make_sending_msg(id: u64) -> MessageItemModel {
        let mut m = make_server_msg(id);
        m.direction = MessageDirection::Outgoing;
        m.delivery_status = DeliveryStatus::Sending;
        m
    }

    fn make_local_card(id: u64) -> MessageItemModel {
        MessageItemModel {
            id,
            sender_id: 9001,
            sender_name: "Bot".to_string(),
            avatar_initials: "B".to_string(),
            avatar_color: 0x10B981,
            direction: MessageDirection::Incoming,
            timestamp: "12:00".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::AgentPlanCard(AgentPlanCardModel {
                plan_id: format!("plan-{id}"),
                title: Some(format!("Plan {id}")),
                steps: Vec::new(),
                collapsed: true,
            }),
            bot_keyboard: None,
            is_pinned: false,
        }
    }

    /// Reference O(M * A + S * A) nested-scan implementation preserved solely for equivalence
    /// and deterministic speedup proof benchmarking.
    fn legacy_naive_reconcile(
        server_models: Vec<MessageItemModel>,
        sending_messages: Vec<MessageItemModel>,
        local_only_messages: Vec<MessageItemModel>,
        local_message_anchors: &HashMap<u64, (u64, i64)>,
    ) -> Vec<MessageItemModel> {
        let server_ids: HashSet<u64> = server_models.iter().map(|m| m.id).collect();
        let mut dedup_sending: Vec<MessageItemModel> = Vec::new();
        let mut sending_ids: HashSet<u64> = HashSet::new();
        for s in sending_messages {
            if !server_ids.contains(&s.id) && sending_ids.insert(s.id) {
                dedup_sending.push(s);
            }
        }
        let mut anchored: Vec<(u64, i64, usize, MessageItemModel)> = Vec::new();
        let mut unanchored: Vec<MessageItemModel> = Vec::new();
        for (idx, m) in local_only_messages.into_iter().enumerate() {
            if server_ids.contains(&m.id) || sending_ids.contains(&m.id) {
                continue;
            }
            if let Some(&(anchor_id, created_at_ms)) = local_message_anchors.get(&m.id) {
                anchored.push((anchor_id, created_at_ms, idx, m));
            } else {
                unanchored.push(m);
            }
        }
        anchored.sort_by_key(|(anchor_id, created_at_ms, idx, m)| {
            (*anchor_id, *created_at_ms, m.id, *idx)
        });
        let mut placed = vec![false; anchored.len()];
        let mut reconciled = Vec::with_capacity(
            server_models.len() + dedup_sending.len() + anchored.len() + unanchored.len(),
        );
        if let Some(first_server) = server_models.first() {
            for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
                if !placed[i]
                    && *anchor_id > 0
                    && !sending_ids.contains(anchor_id)
                    && *anchor_id < first_server.id
                {
                    reconciled.push(m.clone());
                    placed[i] = true;
                }
            }
        }
        for (s_idx, s_msg) in server_models.iter().enumerate() {
            let cur_id = s_msg.id;
            let next_id_opt = server_models.get(s_idx + 1).map(|m| m.id);
            reconciled.push(s_msg.clone());
            for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
                if placed[i] || sending_ids.contains(anchor_id) {
                    continue;
                }
                let exact = *anchor_id == cur_id;
                let in_deleted_gap =
                    next_id_opt.is_some_and(|next_id| *anchor_id > cur_id && *anchor_id < next_id);
                if exact || in_deleted_gap {
                    reconciled.push(m.clone());
                    placed[i] = true;
                }
            }
        }
        for sending in dedup_sending {
            let sid = sending.id;
            reconciled.push(sending);
            for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
                if !placed[i] && *anchor_id == sid {
                    reconciled.push(m.clone());
                    placed[i] = true;
                }
            }
        }
        for (i, (_, _, _, m)) in anchored.into_iter().enumerate() {
            if !placed[i] {
                reconciled.push(m);
            }
        }
        reconciled.extend(unanchored);
        reconciled
    }

    #[test]
    fn indexed_reconcile_matches_legacy_on_all_edge_cases() {
        // Test both monotonic and unsorted server lists with:
        // - anchor_id == 0 (trailing)
        // - 0 < anchor_id < first_server (leading)
        // - exact anchor matches (multiple cards per anchor)
        // - deleted-gap anchors strictly between server IDs
        // - sending-anchored cards
        // - anchors past last_server
        // - unanchored local cards
        for unsorted in [false, true] {
            let mut server: Vec<MessageItemModel> =
                vec![10, 20, 30, 50, 80].into_iter().map(make_server_msg).collect();
            if unsorted {
                server.swap(1, 3);
            }
            let sending = vec![make_sending_msg(900_001), make_sending_msg(900_002)];
            let mut locals = Vec::new();
            let mut anchors = HashMap::new();
            let specs: &[(u64, Option<(u64, i64)>)] = &[
                (1_001, Some((0, 10))),       // zero anchor
                (1_002, Some((5, 20))),       // before first server
                (1_003, Some((10, 30))),      // exact match 10
                (1_004, Some((10, 25))),      // exact match 10 earlier timestamp
                (1_005, Some((25, 40))),      // deleted gap between 20 and 30
                (1_006, Some((42, 50))),      // deleted gap between 30 and 50
                (1_007, Some((900_001, 60))), // sending-anchored
                (1_008, Some((900_002, 70))), // sending-anchored
                (1_009, Some((999, 80))),     // after newest server
                (1_010, None),                // unanchored
                (1_011, None),                // unanchored
            ];
            for &(id, anc) in specs {
                locals.push(make_local_card(id));
                if let Some(a) = anc {
                    anchors.insert(id, a);
                }
            }

            let expected: Vec<u64> = legacy_naive_reconcile(
                server.clone(),
                sending.clone(),
                locals.clone(),
                &anchors,
            )
            .into_iter()
            .map(|m| m.id)
            .collect();
            let actual: Vec<u64> =
                reconcile_remote_and_local_messages(server, sending, locals, &anchors)
                    .into_iter()
                    .map(|m| m.id)
                    .collect();
            assert_eq!(
                actual, expected,
                "indexed reconcile must match legacy output bit-for-bit (unsorted={unsorted})"
            );
        }
    }

    #[test]
    fn reconcile_remote_and_local_messages_achieves_at_least_100x_speedup() {
        const SERVER_COUNT: usize = 12_000;
        const LOCAL_COUNT: usize = 3_000;
        const SENDING_COUNT: usize = 200;

        let server: Vec<MessageItemModel> = (1..=SERVER_COUNT as u64)
            .map(|i| make_server_msg(i * 2))
            .collect();
        let sending: Vec<MessageItemModel> = (0..SENDING_COUNT as u64)
            .map(|i| make_sending_msg(1_000_000 + i))
            .collect();
        let mut locals = Vec::with_capacity(LOCAL_COUNT);
        let mut anchors = HashMap::with_capacity(LOCAL_COUNT);
        for i in 0..LOCAL_COUNT as u64 {
            let local_id = 2_000_000 + i;
            locals.push(make_local_card(local_id));
            let anchor_id = if i % 10 == 0 {
                1_000_000 + (i % SENDING_COUNT as u64)
            } else {
                // Mix exact hits (even) and deleted-gap hits (odd)
                ((i * 7) % (SERVER_COUNT as u64 * 2)).max(1)
            };
            anchors.insert(local_id, (anchor_id, i as i64));
        }

        let t0 = std::time::Instant::now();
        let expected = legacy_naive_reconcile(
            server.clone(),
            sending.clone(),
            locals.clone(),
            &anchors,
        );
        let legacy_ns = t0.elapsed().as_nanos().max(1);

        let t1 = std::time::Instant::now();
        let actual = reconcile_remote_and_local_messages(server, sending, locals, &anchors);
        let indexed_ns = t1.elapsed().as_nanos().max(1);

        let expected_ids: Vec<u64> = expected.iter().map(|m| m.id).collect();
        let actual_ids: Vec<u64> = actual.iter().map(|m| m.id).collect();
        assert_eq!(actual_ids, expected_ids);

        let speedup = legacy_ns as f64 / indexed_ns as f64;
        eprintln!(
            "[PerfProof][shell_truth::reconcile_remote_and_local_messages] M={SERVER_COUNT} A={LOCAL_COUNT} S={SENDING_COUNT}: legacy={}us -> indexed={}us ({speedup:.1}x faster)",
            legacy_ns / 1_000,
            indexed_ns / 1_000
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup for indexed reconcile, got {speedup:.1}x (legacy={}us vs indexed={}us)",
            legacy_ns / 1_000,
            indexed_ns / 1_000
        );
    }

    #[test]
    fn apply_authoritative_chat_history_preserves_pending_local_bot_nonces_after_sending_user_msg() {
        let mut stage = ConversationStage::new();
        stage.active_chat_id = Some(42);
        let nonce_user = 1_733_555_000_010u64;
        let nonce_comm = 1_733_555_000_011u64;
        let nonce_final = 1_733_555_000_012u64;

        stage.messages = vec![
            make_server_msg(1),
            make_sending_msg(nonce_user),
        ];
        stage.upsert_streaming_bot_message(
            42,
            nonce_comm,
            9001,
            "Fabushi",
            "FA",
            0x10B981,
            "12:01",
            "正在检查状态...".to_string(),
        );
        stage.finalize_streaming_bot_message(
            42,
            nonce_final,
            9001,
            "Fabushi",
            "FA",
            0x10B981,
            "12:01",
            "最终回复内容".to_string(),
        );
        assert!(stage.pending_local_bot_nonces.contains(&nonce_comm));
        assert!(stage.pending_local_bot_nonces.contains(&nonce_final));

        // Mid-turn authoritative history fetch returns older server messages [1, 2]
        apply_authoritative_chat_history_with_locals(
            &mut stage,
            42,
            vec![make_server_msg(1), make_server_msg(2)],
            &HashSet::new(),
            &[],
        );

        let ids: Vec<u64> = stage.messages.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![1, 2, nonce_user, nonce_comm, nonce_final],
            "history reload must keep [sending user, pending bot commentary, pending bot final] in exact order"
        );
    }

    #[test]
    fn pending_local_bot_archive_and_hist_fallback_survive_history_merge_and_reconcile() {
        let mut stage = ConversationStage::new();
        stage.active_chat_id = Some(42);
        let nonce_user = 1_733_555_000_701u64;
        let nonce_bot = 1_733_555_000_702u64;

        // Simulate Frame-0 startup hydration where Main Chat had an unacked user send + pending
        // local bot reply in `chat_histories` before `stage.messages` is populated.
        let pending_user = make_sending_msg(nonce_user);
        let pending_bot = MessageItemModel {
            id: nonce_bot,
            sender_id: 9001,
            sender_name: "全球法布施".to_string(),
            avatar_initials: "全".to_string(),
            avatar_color: 0x10B981,
            direction: MessageDirection::Incoming,
            timestamp: "12:01".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: "已定位小程序崩溃原因".to_string(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        stage.pending_local_bot_nonces.insert(nonce_bot);
        stage
            .chat_histories
            .insert(42, vec![make_server_msg(1), pending_user, pending_bot]);

        // Even if `stage.messages` is empty when `merge_historical_messages_preserving` runs,
        // provisional messages from `chat_histories` must NOT be dropped.
        stage.merge_historical_messages_preserving(
            vec![make_server_msg(1), make_server_msg(2)],
            &HashSet::new(),
        );
        let merged_ids: Vec<u64> = stage.messages.iter().map(|m| m.id).collect();
        assert_eq!(
            merged_ids,
            vec![1, 2, nonce_user, nonce_bot],
            "merge_historical_messages_preserving must preserve hist_fallback Sending & pending bot messages"
        );

        // Once idempotent archive succeeds and returns server_id = 3, reconciliation promotes
        // `nonce_bot` -> 3 without duplication.
        assert!(super::super::shell_state::reconcile_stage_message_list(
            &mut stage.messages,
            nonce_bot,
            3,
            DeliveryStatus::Read,
        ));
        stage.remap_message_id(nonce_bot, 3);
        assert!(!stage.pending_local_bot_nonces.contains(&nonce_bot));
        let final_ids: Vec<u64> = stage.messages.iter().map(|m| m.id).collect();
        assert_eq!(final_ids, vec![1, 2, nonce_user, 3]);
    }
}
