//! Authoritative PTS `UpdateEvent` application, sender identity resolution,
//! and incoming message/reaction/call state synchronization for `AppShell`.

use std::collections::HashSet;

use gpui::{App, AppContext, AsyncApp, Context, WeakEntity};
use gpui_telegram_core::types::{ChatId, MessageId};
use gpui_telegram_proto::contracts::CallSignalRequest as CallSignalPayload;
use gpui_telegram_proto::message::{MessageItem as Message, ReactionCount};
use gpui_telegram_proto::miniapp_contracts::MiniAppControlMode;
use gpui_telegram_proto::sync::{ChatActionEvent, TypingAction, UpdateEvent};
use gpui_telegram_webrtc::SignalingFrame;

use crate::components::bots::bot_attach_web_view::{
    extract_projected_miniapp_short_name, format_miniapp_tool_display_label,
};
use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::shell_actions::{map_chat_members_to_inspector, peer_avatar_color};
use crate::views::app_shell::shell_settings_sync::apply_folders_to_shell;
use crate::views::app_shell::shell_state::reconcile_stage_message_list;
use crate::views::app_shell::shell_truth::{
    ClientCallFence, SessionRequestFence, apply_poll_card_meta, decode_inline_keyboard_json,
    decode_service_action_type, derive_initials, is_safe_inline_external_url,
    overlay_rich_message_metadata, proto_keyboard_to_stage, proto_poll_card_to_stage_content,
    proto_reply_markup_to_inline_stage,
};
use crate::views::chat_sidebar::DialogDeliveryStatus;
use crate::views::conversation_stage::PinnedBannerEntry;
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    AlbumItem, CallDirection, CallType, DeliveryStatus, InlineKeyboardButton, InvoiceStatus,
    MediaType, MessageContent, MessageDirection, MessageItemModel, ReactionItem, ServiceType,
};
use crate::views::stage::entities::proto_entity_to_rich;
use crate::views::stage::rich_meta::ForwardHeader;
use crate::views::{CallOverlay, ConversationStage};

fn with_initials(name: String, color: u32) -> (String, String, u32) {
    let init = derive_initials(&name);
    (
        name,
        if init.is_empty() {
            "TG".to_string()
        } else {
            init
        },
        color,
    )
}

fn format_typing_indicator(lang: &str, sender_name: &str, action: TypingAction) -> Option<String> {
    let verb = match action {
        TypingAction::Cancel => return None,
        TypingAction::Typing => tr_str(lang, "正在思考与输入...", "is typing..."),
        TypingAction::RecordAudio => tr_str(lang, "正在录制语音...", "is recording audio..."),
        TypingAction::UploadAudio => tr_str(lang, "正在发送语音...", "is sending audio..."),
        TypingAction::RecordVideo => tr_str(lang, "正在录制视频...", "is recording video..."),
        TypingAction::UploadVideo => tr_str(lang, "正在发送视频...", "is sending video..."),
        TypingAction::RecordRound => {
            tr_str(lang, "正在录制视频消息...", "is recording video message...")
        }
        TypingAction::UploadRound => {
            tr_str(lang, "正在发送视频消息...", "is sending video message...")
        }
        TypingAction::UploadPhoto => tr_str(lang, "正在发送图片...", "is sending photo..."),
        TypingAction::UploadDocument => tr_str(lang, "正在发送文件...", "is sending file..."),
        TypingAction::ChooseSticker => tr_str(lang, "正在选择贴纸...", "is choosing a sticker..."),
    };
    let name = sender_name.trim();
    if name.is_empty() {
        Some(verb.to_string())
    } else {
        Some(format!("{name} {verb}"))
    }
}

fn strip_state_patch_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("[STATE_PATCH]") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + "[STATE_PATCH]".len()..];
        if let Some(end) = after_open.find("[/STATE_PATCH]") {
            rest = &after_open[end + "[/STATE_PATCH]".len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_think_blocks(input: &str) -> (String, String) {
    let mut outside = String::with_capacity(input.len());
    let mut inside = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("<think>") {
        outside.push_str(&rest[..start]);
        let after_open = &rest[start + "<think>".len()..];
        if let Some(end) = after_open.find("</think>") {
            let chunk = after_open[..end].trim();
            if !chunk.is_empty() {
                if !inside.is_empty() {
                    inside.push(' ');
                }
                inside.push_str(chunk);
            }
            rest = &after_open[end + "</think>".len()..];
        } else {
            let chunk = after_open.trim();
            if !chunk.is_empty() {
                if !inside.is_empty() {
                    inside.push(' ');
                }
                inside.push_str(chunk);
            }
            rest = "";
            break;
        }
    }
    outside.push_str(rest);
    (outside, inside)
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let non_space: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if non_space.len() < 3 {
        return false;
    }
    let first = non_space[0];
    matches!(first, '-' | '*' | '_') && non_space.iter().all(|&c| c == first)
}

fn normalize_header_probe(trimmed: &str) -> String {
    let no_heading = trimmed.trim_start_matches('#').trim_start();
    no_heading
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
}

fn is_thinking_header(trimmed: &str) -> bool {
    let h = normalize_header_probe(trimmed);
    h.starts_with("💭 思考")
        || h.starts_with("💭思考")
        || h.starts_with("💭 正在思考")
        || h.starts_with("💭 Thinking")
        || h.starts_with("💭 Thought")
        || h == "💭"
}

fn is_steps_header(trimmed: &str) -> bool {
    let h = normalize_header_probe(trimmed);
    h.starts_with("🔧 执行步骤")
        || h.starts_with("🔧执行步骤")
        || h.starts_with("🔧 工具")
        || h.starts_with("🔧 Tool")
        || h.starts_with("🔧 Steps")
}

fn is_step_list_line(raw_line: &str, trimmed: &str) -> bool {
    if trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("• ")
        || trimmed.starts_with("…已折叠")
        || trimmed.starts_with("...已折叠")
        || trimmed.starts_with("…collapsed")
        || trimmed.starts_with("...collapsed")
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits + 1 < bytes.len()
        && matches!(bytes[digits], b'.' | b')')
        && bytes[digits + 1] == b' '
    {
        return true;
    }
    !trimmed.is_empty() && (raw_line.starts_with("  ") || raw_line.starts_with('\t'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamHeaderState {
    Start,
    InThinkingImmediate,
    InThinkingQuoted,
    AfterThinkingBlank,
    InStepsHeader,
    InStepsList,
    AfterSeparator,
}

fn select_preview_source(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut state = StreamHeaderState::Start;
    let mut last_header_idx: Option<usize> = None;
    let mut answer_start_idx: Option<usize> = None;

    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        match state {
            StreamHeaderState::Start => {
                if trimmed.is_empty() {
                    continue;
                }
                if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
            StreamHeaderState::InThinkingImmediate => {
                if trimmed.is_empty() {
                    state = StreamHeaderState::AfterThinkingBlank;
                } else if is_horizontal_rule(trimmed) {
                    state = StreamHeaderState::AfterSeparator;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if trimmed.starts_with('>') {
                    state = StreamHeaderState::InThinkingQuoted;
                }
            }
            StreamHeaderState::InThinkingQuoted => {
                if trimmed.is_empty() {
                    state = StreamHeaderState::AfterThinkingBlank;
                } else if is_horizontal_rule(trimmed) {
                    state = StreamHeaderState::AfterSeparator;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if trimmed.starts_with('>') {
                    state = StreamHeaderState::InThinkingQuoted;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
            StreamHeaderState::AfterThinkingBlank => {
                if trimmed.is_empty() {
                    continue;
                } else if is_horizontal_rule(trimmed) {
                    state = StreamHeaderState::AfterSeparator;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if trimmed.starts_with('>') {
                    state = StreamHeaderState::InThinkingQuoted;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
            StreamHeaderState::InStepsHeader => {
                if trimmed.is_empty() {
                    continue;
                } else if is_horizontal_rule(trimmed) {
                    state = StreamHeaderState::AfterSeparator;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if is_step_list_line(line, trimmed) {
                    state = StreamHeaderState::InStepsList;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
            StreamHeaderState::InStepsList => {
                if trimmed.is_empty() || is_horizontal_rule(trimmed) {
                    state = StreamHeaderState::AfterSeparator;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else if is_step_list_line(line, trimmed) {
                    state = StreamHeaderState::InStepsList;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
            StreamHeaderState::AfterSeparator => {
                if trimmed.is_empty() || is_horizontal_rule(trimmed) {
                    continue;
                } else if is_steps_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InStepsHeader;
                } else if is_thinking_header(trimmed) {
                    last_header_idx = Some(idx);
                    state = StreamHeaderState::InThinkingImmediate;
                } else {
                    answer_start_idx = Some(idx);
                    break;
                }
            }
        }
    }

    if let Some(start) = answer_start_idx {
        lines[start..].join("\n")
    } else if let Some(hdr) = last_header_idx {
        lines[hdr..].join("\n")
    } else {
        text.to_string()
    }
}

fn replace_markdown_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open_bracket) = rest.find('[') {
        out.push_str(&rest[..open_bracket]);
        let after_bracket = &rest[open_bracket + 1..];
        if let Some(close_bracket) = after_bracket.find(']') {
            let after_close = &after_bracket[close_bracket + 1..];
            if after_close.starts_with('(') {
                let after_paren = &after_close[1..];
                if let Some(close_paren) = after_paren.find(')') {
                    let label = after_bracket[..close_bracket].trim();
                    let url = after_paren[..close_paren].trim();
                    if !label.is_empty() {
                        out.push_str(label);
                    } else {
                        out.push_str(url);
                    }
                    rest = &after_paren[close_paren + 1..];
                    continue;
                }
            }
        }
        out.push('[');
        rest = after_bracket;
    }
    out.push_str(rest);
    out
}

fn strip_line_markdown_noise(raw_line: &str) -> Option<String> {
    let mut s = raw_line.trim();
    if s.is_empty() || s.starts_with("```") || is_horizontal_rule(s) {
        return None;
    }
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && s[hashes..].starts_with(char::is_whitespace) {
        s = s[hashes..].trim_start();
    }
    while let Some(after_gt) = s.strip_prefix('>') {
        s = after_gt.trim_start();
    }
    if let Some(after_bullet) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        s = after_bullet.trim_start();
    }
    if s.is_empty() {
        return None;
    }
    let unlinked = replace_markdown_links(s);
    let cleaned = unlinked
        .replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace("||", "")
        .replace('`', "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut iter = text.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        let truncated = text[..byte_idx].trim_end();
        format!("{truncated}...")
    } else {
        text.to_string()
    }
}

pub(crate) fn format_sidebar_preview(raw: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 160;
    let without_patch = strip_state_patch_blocks(raw);
    let (outside_think, inside_think) = strip_think_blocks(&without_patch);
    let base = if !outside_think.trim().is_empty() {
        outside_think
    } else if !inside_think.trim().is_empty() {
        inside_think
    } else {
        without_patch
    };

    let selected = select_preview_source(&base);
    let mut parts = Vec::new();
    for line in selected.lines() {
        if let Some(clean_line) = strip_line_markdown_noise(line) {
            parts.push(clean_line);
        }
    }
    let joined = parts.join(" ");
    let collapsed: String = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        let fallback: String = base.split_whitespace().collect::<Vec<_>>().join(" ");
        return truncate_preview(&fallback, MAX_PREVIEW_CHARS);
    }
    truncate_preview(&collapsed, MAX_PREVIEW_CHARS)
}

fn extract_stage_message_snippet(msg: &MessageItemModel) -> Option<String> {
    match &msg.content {
        MessageContent::Text { text, .. } => Some(text.lines().next().unwrap_or(text).to_string()),
        MessageContent::Media { caption, .. } | MessageContent::Album { caption, .. } => {
            Some(caption.clone().unwrap_or_else(|| "Media".to_string()))
        }
        MessageContent::Voice { duration_secs, .. } => Some(format!("Voice ({duration_secs}s)")),
        MessageContent::VideoNote { duration_secs, .. } => {
            Some(format!("Video note ({duration_secs}s)"))
        }
        MessageContent::Poll { question, .. } => Some(question.clone()),
        MessageContent::Invoice { title, .. } => Some(title.clone()),
        MessageContent::Service { text, .. } => Some(text.clone()),
        MessageContent::LocalBotAssistCard(card) => match card.subagent_card.as_ref() {
            Some(crate::views::stage::cards::BotAssistCard::MiniAppReviewAuth(review)) => {
                Some(format!("[小程序审核 · {}]", review.app_name))
            }
            _ => Some("[安全存储卡片]".to_string()),
        },
        MessageContent::AgentPlanCard(plan) => Some(plan.summary_text(true)),
        MessageContent::ContextCompactionMarker(marker) => Some(marker.summary_text(true)),
        MessageContent::Document {
            file_name, caption, ..
        } => Some(caption.clone().unwrap_or_else(|| format!("📄 {file_name}"))),
        MessageContent::Audio {
            title,
            performer,
            caption,
            ..
        } => Some(caption.clone().unwrap_or_else(|| {
            format!(
                "🎵 {}",
                title.as_deref().or(performer.as_deref()).unwrap_or("Audio")
            )
        })),
        MessageContent::Sticker { emoji, .. } => Some(format!("{emoji} Sticker")),
        MessageContent::Animation { caption, .. } => {
            Some(caption.clone().unwrap_or_else(|| "GIF".to_string()))
        }
        MessageContent::Contact { first_name, .. } => Some(format!("👤 {first_name}")),
        MessageContent::LiveLocation { .. } => Some("📍 Live Location".to_string()),
        MessageContent::Venue { title, .. } => Some(format!("📍 {title}")),
        MessageContent::WebPage { title, url, .. } => {
            Some(title.clone().unwrap_or_else(|| url.clone()))
        }
        MessageContent::Dice { emoji, value } => Some(format!("{emoji} ({value})")),
        MessageContent::Todo(todo) => Some(format!("☑️ {}", todo.title)),
        MessageContent::HtmlWidget { title, .. } => Some(
            title
                .clone()
                .unwrap_or_else(|| "Interactive Widget".to_string()),
        ),
        _ => Some("Pinned message".to_string()),
    }
}

fn apply_text_edit_to_stage(
    st: &mut ConversationStage,
    chat_u64: u64,
    target_id: u64,
    text: &str,
    updated_kb: Option<Option<Vec<Vec<InlineKeyboardButton>>>>,
) -> bool {
    let mut is_latest_message = false;
    let is_active_chat = st.active_chat_id == Some(chat_u64);
    if is_active_chat {
        let was_anchored = st.is_anchored_to_bottom || st.is_at_bottom();
        if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id) {
            m.content = MessageContent::Text {
                text: text.to_string(),
                is_edited: true,
            };
            if let Some(ref kb) = updated_kb {
                m.bot_keyboard = kb.clone();
            }
            st.row_heights_probe.borrow_mut().remove(&target_id);
            st.row_height_cache.measured_heights.remove(&target_id);
            st.row_height_cache.mark_dirty();
        }
        if st.messages.last().is_some_and(|m| m.id == target_id) {
            is_latest_message = true;
            if was_anchored {
                st.scroll_to_bottom();
            }
        }
    }
    if let Some(history) = st.chat_histories.get_mut(&chat_u64) {
        if let Some(m) = history.iter_mut().find(|m| m.id == target_id) {
            m.content = MessageContent::Text {
                text: text.to_string(),
                is_edited: true,
            };
            if let Some(ref kb) = updated_kb {
                m.bot_keyboard = kb.clone();
            }
        }
        if (!is_active_chat || st.messages.is_empty())
            && history.last().is_some_and(|m| m.id == target_id)
        {
            is_latest_message = true;
        }
    }
    is_latest_message
}

/// Evaluates whether an incoming message should trigger a desktop notification
/// according to global preferences, chat category preferences, mute state, and window focus.
pub fn should_dispatch_message_notification(
    is_outgoing: bool,
    is_current_chat: bool,
    window_is_focused: bool,
    is_muted: bool,
    is_channel: bool,
    is_group: bool,
    prefs: &crate::app::preferences::NotificationPreferences,
) -> bool {
    if is_outgoing || !prefs.enabled || is_muted {
        return false;
    }
    let category_enabled = if is_channel {
        prefs.channels
    } else if is_group {
        prefs.groups
    } else {
        prefs.private_chats
    };
    if !category_enabled {
        return false;
    }
    !(is_current_chat && window_is_focused)
}

impl AppShell {
    fn apply_pinned_ids_update(&mut self, chat_u64: u64, ids: Vec<i64>, cx: &mut Context<Self>) {
        if chat_u64 == 0 {
            return;
        }
        let lang = self.active_lang_id().to_string();
        let latest_id_u64 = ids.first().and_then(|&id| u64::try_from(id).ok());
        let mut needs_http_hydrate = false;
        let mut sidebar_notice: Option<String> = None;

        self.stage.update(cx, |st, st_cx| {
            let is_active = st.active_chat_id == Some(chat_u64);
            let existing_target = latest_id_u64.and_then(|pid| {
                if is_active {
                    st.messages.iter().find(|m| m.id == pid).or_else(|| {
                        st.chat_histories
                            .get(&chat_u64)
                            .and_then(|h| h.iter().find(|m| m.id == pid))
                    })
                } else {
                    st.chat_histories
                        .get(&chat_u64)
                        .and_then(|h| h.iter().find(|m| m.id == pid))
                }
            });
            let was_already_pinned = existing_target.is_some_and(|m| m.is_pinned);
            let pinned_info = existing_target
                .and_then(|m| extract_stage_message_snippet(m).map(|s| (s, m.sender_name.clone())));

            if let Some(history) = st.chat_histories.get_mut(&chat_u64) {
                for m in history.iter_mut() {
                    m.is_pinned = ids.contains(&(m.id as i64));
                }
            }
            if is_active {
                st.pinned_tracker.set_pinned_ids(ids.clone());
                for m in &mut st.messages {
                    m.is_pinned = ids.contains(&(m.id as i64));
                }
            }

            if ids.is_empty() {
                st.chat_pinned_messages.insert(chat_u64, None);
                if is_active {
                    st.pinned_message = None;
                }
            } else if let Some((ref snippet, ref raw_sender)) = pinned_info {
                st.chat_pinned_messages
                    .insert(chat_u64, Some(snippet.clone()));
                if is_active {
                    st.pinned_message = Some(snippet.clone());
                }
                if !was_already_pinned {
                    if let Some(new_pin_id) = latest_id_u64 {
                        let sender_label = if !raw_sender.trim().is_empty() {
                            raw_sender.clone()
                        } else if is_active && !st.chat_title.trim().is_empty() {
                            st.chat_title.clone()
                        } else {
                            "Bot".to_string()
                        };
                        let short_snippet = truncate_preview(snippet, 48);
                        let notice_text = if lang.starts_with("zh") {
                            format!("{sender_label} 置顶了「{short_snippet}」")
                        } else {
                            format!("{sender_label} pinned \"{short_snippet}\"")
                        };
                        sidebar_notice = Some(format!("📌 {notice_text}"));
                        let service_id = 0x7FFF_0000_0000_0000 | new_pin_id;
                        let service_msg = MessageItemModel {
                            id: service_id,
                            sender_id: 0,
                            sender_name: sender_label,
                            avatar_initials: String::new(),
                            avatar_color: 0,
                            direction: MessageDirection::Incoming,
                            timestamp: String::new(),
                            delivery_status: DeliveryStatus::Read,
                            reply_to: None,
                            reactions: Vec::new(),
                            content: MessageContent::Service {
                                text: notice_text,
                                service_type: ServiceType::PinnedMessage,
                            },
                            bot_keyboard: None,
                            is_pinned: false,
                        };
                        if is_active {
                            if !st.messages.iter().any(|m| m.id == service_id) {
                                st.add_message(service_msg);
                            }
                        } else {
                            let hist = st.chat_histories.entry(chat_u64).or_default();
                            if !hist.iter().any(|m| m.id == service_id) {
                                hist.push(service_msg);
                            }
                        }
                    }
                }
            } else {
                needs_http_hydrate = true;
            }
            st_cx.notify();
        });

        if let Some(preview) = sidebar_notice {
            self.sidebar.update(cx, |sb, sb_cx| {
                if let Some(dialog) = sb.dialogs.iter_mut().find(|d| d.id == chat_u64) {
                    dialog.last_message = preview;
                    sb_cx.notify();
                }
            });
        }

        if needs_http_hydrate {
            if let Some(fence) = self.capture_client_fence() {
                let ids_clone = ids;
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(pins) = fence
                        .client
                        .list_pinned_messages_with_token(
                            &fence.token,
                            fence.client_epoch,
                            chat_u64 as i64,
                        )
                        .await
                    {
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            let entries: Vec<PinnedBannerEntry> = pins
                                .into_iter()
                                .filter_map(|p| {
                                    let msg_id = u64::try_from(p.message_id).ok()?;
                                    let preview = if p.preview_text.trim().is_empty() {
                                        format!("Pinned message #{msg_id}")
                                    } else {
                                        p.preview_text
                                    };
                                    Some(PinnedBannerEntry {
                                        msg_id,
                                        preview_text: preview,
                                        sender_name: String::new(),
                                        thumb_url: None,
                                    })
                                })
                                .collect();
                            shell.stage.update(cx, |st, st_cx| {
                                st.set_pinned_entries(chat_u64, entries);
                                if st.active_chat_id == Some(chat_u64) && !ids_clone.is_empty() {
                                    for id in &ids_clone {
                                        if !st.pinned_tracker.pinned_ids.contains(id) {
                                            st.pinned_tracker.pinned_ids.push(*id);
                                        }
                                    }
                                    st.pinned_tracker.reset_to_latest();
                                }
                                st_cx.notify();
                            });
                        });
                    }
                })
                .detach();
            }
        }
    }

    fn has_stage_or_history_message(&self, chat_id: u64, msg_id: u64, cx: &App) -> bool {
        let st = self.stage.read(cx);
        let in_active =
            st.active_chat_id == Some(chat_id) && st.messages.iter().any(|m| m.id == msg_id);
        in_active
            || st
                .chat_histories
                .get(&chat_id)
                .is_some_and(|h| h.iter().any(|m| m.id == msg_id))
    }

    fn resolve_reaction_target_chat_id(
        &self,
        fallback_chat_id: ChatId,
        ev_chat_id: ChatId,
        msg_u64: u64,
        cx: &App,
    ) -> u64 {
        if ev_chat_id.0 > 0 {
            return ev_chat_id.0 as u64;
        }
        let fallback_u64 = u64::try_from(fallback_chat_id.0).unwrap_or(0);
        if fallback_u64 > 0 && self.has_stage_or_history_message(fallback_u64, msg_u64, cx) {
            return fallback_u64;
        }
        {
            let st = self.stage.read(cx);
            if let Some(active) = st.active_chat_id {
                if st.messages.iter().any(|m| m.id == msg_u64) {
                    return active;
                }
            }
            for (&cid, hist) in &st.chat_histories {
                if cid > 0 && hist.iter().any(|m| m.id == msg_u64) {
                    return cid;
                }
            }
        }
        if let Some(found) = self
            .client
            .local_store
            .find_chat_id_for_message(MessageId(msg_u64 as i64))
        {
            if found.0 > 0 {
                return found.0 as u64;
            }
        }
        if fallback_u64 > 0 {
            fallback_u64
        } else {
            self.stage.read(cx).active_chat_id.unwrap_or(0)
        }
    }

    /// Records the highest WebSocket PTS seen for a message's reaction updates.
    pub fn record_ws_reaction_pts(&mut self, fallback_chat_id: u64, pts: u64, event: &UpdateEvent) {
        if pts == 0 {
            return;
        }
        if let UpdateEvent::MessageReactions(ev) | UpdateEvent::ReactionUpdated(ev) = event {
            let cid = if ev.chat_id.0 > 0 {
                ev.chat_id.0 as u64
            } else {
                fallback_chat_id
            };
            let mid = ev.message_id.0 as u64;
            let entry = self
                .session_sync
                .reaction_pts_by_msg
                .entry((cid, mid))
                .or_insert(0);
            if pts > *entry {
                *entry = pts;
            }
        }
    }

    /// Resolves `(display_name, initials, avatar_color)` for an incoming message sender from
    /// bots, group roster, contacts, rich chats, sidebar, or stage.
    pub fn resolve_incoming_sender_identity(
        &self,
        chat_u64: u64,
        sender_id: u64,
        cx: &gpui::App,
    ) -> (String, String, u32) {
        let color = peer_avatar_color(sender_id);
        let is_dark = self.theme_state.palette.mode.is_dark();
        if sender_id > 0 {
            if let Some(fb) = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|b| b.bot_user_id > 0 && b.bot_user_id as u64 == sender_id)
            {
                let hue = if TdesktopThemePalette::is_tinted_bot_hue(&fb.avatar_color) {
                    fb.avatar_color.as_str()
                } else {
                    TdesktopThemePalette::bot_hue_name_for_id(sender_id)
                };
                let bot_color = TdesktopThemePalette::bot_hue_colors(hue, is_dark).0;
                let name = fb.display_name.trim();
                if !name.is_empty() {
                    return with_initials(name.to_string(), bot_color);
                }
                let uname = fb.username.trim();
                if !uname.is_empty() {
                    return with_initials(uname.to_string(), bot_color);
                }
            }
            if let Some(members) = self.session_sync.chat_members_by_chat.get(&chat_u64) {
                if let Some(m) = members.iter().find(|m| m.user_id == sender_id) {
                    let mut full = m.first_name.as_deref().unwrap_or("").trim().to_string();
                    if let Some(l) = m
                        .last_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                    {
                        if !full.is_empty() {
                            full.push(' ');
                        }
                        full.push_str(l);
                    }
                    let candidate = (!full.is_empty()).then_some(full).or_else(|| {
                        m.username
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    });
                    if let Some(name) = candidate {
                        let mem_color = if m.is_bot {
                            let hue = TdesktopThemePalette::bot_hue_name_for_id(sender_id);
                            TdesktopThemePalette::bot_hue_colors(hue, is_dark).0
                        } else {
                            color
                        };
                        return with_initials(name, mem_color);
                    }
                }
            }
        }
        if let Some(c) = self
            .session_sync
            .contacts_list
            .iter()
            .find(|c| c.user_id == sender_id)
        {
            let mut full = c.first_name.trim().to_string();
            if let Some(l) = c
                .last_name
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
            {
                if !full.is_empty() {
                    full.push(' ');
                }
                full.push_str(l);
            }
            if full.is_empty() {
                if let Some(u) = c.username.as_deref().map(str::trim) {
                    full = u.to_string();
                }
            }
            if !full.is_empty() {
                return with_initials(full, color);
            }
        }
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_u64) {
            if rc.peer_user_id == Some(sender_id) || rc.is_bot || (!rc.is_group && !rc.is_channel) {
                let candidate = rc
                    .peer_display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| Some(rc.title.trim()).filter(|t| !t.is_empty()));
                if let Some(name) = candidate {
                    return with_initials(name.to_string(), color);
                }
            }
        }
        let sb = self.sidebar.read(cx);
        if let Some(d) = sb.dialogs.iter().find(|d| d.id == chat_u64) {
            let is_group_or_channel = d.folder == "Groups" || d.folder == "Channels";
            if (!is_group_or_channel || sender_id == chat_u64) && !d.peer_name.trim().is_empty() {
                return with_initials(d.peer_name.clone(), d.avatar_color);
            }
        }
        if sender_id > 0 {
            if let Some(bot) = self
                .miniapps
                .my_bots
                .iter()
                .chain(self.miniapps.attach_menu_bots.iter())
                .find(|b| b.bot_user_id > 0 && b.bot_user_id as u64 == sender_id)
            {
                let name = bot.display_name.trim();
                if !name.is_empty() {
                    return with_initials(name.to_string(), color);
                }
                let uname = bot.username.trim();
                if !uname.is_empty() {
                    return with_initials(uname.to_string(), color);
                }
            }
        }
        let st = self.stage.read(cx);
        if st.active_chat_id == Some(chat_u64)
            && !st.is_group_chat
            && !st.chat_title.trim().is_empty()
        {
            return with_initials(st.chat_title.clone(), st.chat_avatar_color);
        }
        with_initials(format!("User {}", sender_id), color)
    }

    /// Applies an authoritative `UpdateEvent` from WebSocket push or sync-diff to stage, sidebar, and calls.
    pub fn apply_update_event(
        &mut self,
        chat_id: ChatId,
        event: UpdateEvent,
        cx: &mut Context<Self>,
    ) {
        self.apply_update_event_with_pts(chat_id, None, event, cx);
    }

    /// Applies an authoritative `UpdateEvent` with an optional `pts` watermark so out-of-order
    /// WebSocket reaction frames never overwrite newer HTTP/WS reaction mutations.
    pub fn apply_update_event_with_pts(
        &mut self,
        chat_id: ChatId,
        pts: Option<u64>,
        event: UpdateEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            UpdateEvent::NewMessage(msg) => {
                let triggers_provider_refresh = matches!(
                    &msg.content,
                    gpui_telegram_proto::message::MessageContent::Text { text, .. }
                        if text.contains("PROVIDER_ERROR")
                            || text.contains("OAuth token refresh failed")
                            || text.contains("invalid_grant")
                );
                self.apply_new_message_event(chat_id, msg, cx);
                if triggers_provider_refresh {
                    self.refresh_magpie_state(cx);
                }
            }
            UpdateEvent::EditMessage(msg) => {
                let chat_u64 = if msg.chat_id.0 > 0 {
                    msg.chat_id.0 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                let target_id = u64::try_from(msg.id.0).unwrap_or(0);
                let updated_kb = msg
                    .reply_markup
                    .as_ref()
                    .and_then(proto_reply_markup_to_inline_stage)
                    .or_else(|| msg.inline_keyboard.as_deref().map(proto_keyboard_to_stage));
                let mut triggers_provider_refresh = false;
                let edit_date_str = msg
                    .edit_date
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
                    .unwrap_or_else(|| chrono::Local::now().format("%H:%M").to_string());
                match msg.content {
                    gpui_telegram_proto::message::MessageContent::Text { text, entities } => {
                        triggers_provider_refresh = text.contains("PROVIDER_ERROR")
                            || text.contains("OAuth token refresh failed")
                            || text.contains("invalid_grant");
                        let rich_entities: Vec<_> =
                            entities.iter().map(proto_entity_to_rich).collect();
                        let mut is_latest_message = false;
                        let mut has_history_for_chat = false;
                        self.stage.update(cx, |st, st_cx| {
                            has_history_for_chat = st.active_chat_id == Some(chat_u64)
                                || st.chat_histories.contains_key(&chat_u64);
                            if target_id > 0 {
                                let meta = st.message_meta.entry(target_id).or_default();
                                meta.entities = rich_entities;
                                meta.edit_date = Some(edit_date_str.clone());
                            }
                            is_latest_message = apply_text_edit_to_stage(
                                st,
                                chat_u64,
                                target_id,
                                &text,
                                updated_kb.clone(),
                            );
                            st_cx.notify();
                        });
                        if chat_u64 > 0 && target_id > 0 {
                            let preview_snippet = format_sidebar_preview(&text);
                            self.client
                                .local_store
                                .update_cached_historical_message_text(
                                    chat_u64,
                                    target_id,
                                    text.clone(),
                                );
                            if is_latest_message {
                                self.client.local_store.update_cached_dialog_preview(
                                    chat_u64,
                                    preview_snippet.clone(),
                                    chrono::Utc::now().timestamp_millis(),
                                    None,
                                );
                            }
                            self.sidebar.update(cx, |sb, sb_cx| {
                                if let Some(dialog) =
                                    sb.dialogs.iter_mut().find(|d| d.id == chat_u64)
                                {
                                    let is_streaming_placeholder = dialog.last_message.is_empty()
                                        || dialog.last_message.trim_start().starts_with("💭")
                                        || dialog.last_message.trim_start().starts_with("🔧");
                                    if is_latest_message
                                        || (!has_history_for_chat && is_streaming_placeholder)
                                    {
                                        dialog.last_message = preview_snippet;
                                        sb_cx.notify();
                                    }
                                }
                            });
                        }
                    }
                    gpui_telegram_proto::message::MessageContent::Todo(todo) => {
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(chat_u64) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id)
                                {
                                    m.content = MessageContent::Todo(todo.clone());
                                    st.row_height_cache.mark_dirty();
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == target_id) {
                                    m.content = MessageContent::Todo(todo);
                                }
                            }
                            st_cx.notify();
                        });
                    }
                    gpui_telegram_proto::message::MessageContent::LiveLocation(ll) => {
                        let new_content = MessageContent::LiveLocation {
                            latitude: ll.latitude,
                            longitude: ll.longitude,
                            heading: ll.heading,
                            live_period_seconds: ll.live_period_seconds,
                            expires_at_ms: ll.expires_at_ms,
                        };
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(chat_u64) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id)
                                {
                                    m.content = new_content.clone();
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == target_id) {
                                    m.content = new_content;
                                }
                            }
                            st_cx.notify();
                        });
                    }
                    gpui_telegram_proto::message::MessageContent::Photo { caption, .. }
                    | gpui_telegram_proto::message::MessageContent::Video { caption, .. } => {
                        self.stage.update(cx, |st, st_cx| {
                            if target_id > 0 {
                                st.message_meta.entry(target_id).or_default().edit_date =
                                    Some(edit_date_str.clone());
                            }
                            if st.active_chat_id == Some(chat_u64) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id)
                                {
                                    if let MessageContent::Media {
                                        caption: ref mut c, ..
                                    } = m.content
                                    {
                                        *c = caption.clone();
                                    }
                                    st.row_height_cache.mark_dirty();
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == target_id) {
                                    if let MessageContent::Media {
                                        caption: ref mut c, ..
                                    } = m.content
                                    {
                                        *c = caption;
                                    }
                                }
                            }
                            st_cx.notify();
                        });
                    }
                    gpui_telegram_proto::message::MessageContent::Animation(anim) => {
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(chat_u64) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id)
                                {
                                    if let MessageContent::Animation {
                                        caption: ref mut c, ..
                                    } = m.content
                                    {
                                        *c = anim.caption.clone();
                                    }
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == target_id) {
                                    if let MessageContent::Animation {
                                        caption: ref mut c, ..
                                    } = m.content
                                    {
                                        *c = anim.caption;
                                    }
                                }
                            }
                            st_cx.notify();
                        });
                    }
                    _ => {}
                }
                // Apply inline keyboard update / empty-clear across ALL MessageContent variants
                if let Some(kb_opt) = updated_kb {
                    if target_id > 0 {
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(chat_u64) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_id)
                                {
                                    m.bot_keyboard = kb_opt.clone();
                                    st.row_heights_probe.borrow_mut().remove(&target_id);
                                    st.row_height_cache.measured_heights.remove(&target_id);
                                    st.row_height_cache.mark_dirty();
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == target_id) {
                                    m.bot_keyboard = kb_opt;
                                }
                            }
                            st_cx.notify();
                        });
                    }
                }
                if triggers_provider_refresh {
                    self.refresh_magpie_state(cx);
                }
                cx.notify();
            }
            UpdateEvent::DeleteMessages(tombstone) => {
                let tomb_chat_i64 = match tombstone.chat_id {
                    gpui_telegram_core::types::PeerId::Chat(c) => c.0,
                    gpui_telegram_core::types::PeerId::User(u) => u.0 as i64,
                    gpui_telegram_core::types::PeerId::Channel(ch) => ch.0 as i64,
                    gpui_telegram_core::types::PeerId::Fake(f) => f as i64,
                };
                let mut chat_u64 = if tomb_chat_i64 > 0 {
                    tomb_chat_i64 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                if chat_u64 == 0 {
                    if let Some(first_id) = tombstone.message_ids.first() {
                        if let Some(found) =
                            self.client.local_store.find_chat_id_for_message(*first_id)
                        {
                            chat_u64 = u64::try_from(found.0).unwrap_or(0);
                        }
                    }
                }
                let ids_to_delete: HashSet<u64> = tombstone
                    .message_ids
                    .iter()
                    .filter_map(|id| u64::try_from(id.0).ok())
                    .collect();
                let del_ids: Vec<u64> = ids_to_delete.iter().copied().collect();
                self.e2ee_state.remove_decrypted_plaintexts(
                    (chat_u64 > 0).then_some(chat_u64),
                    &del_ids,
                    &self.client.local_store,
                );
                if chat_u64 > 0 {
                    self.client
                        .local_store
                        .delete_messages(ChatId(chat_u64 as i64), &tombstone.message_ids);
                    self.client
                        .local_store
                        .delete_cached_historical_messages(chat_u64, &del_ids);
                }

                self.stage.update(cx, |st, st_cx| {
                    if chat_u64 == 0 || st.active_chat_id == Some(chat_u64) {
                        st.messages.retain(|m| !ids_to_delete.contains(&m.id));
                    }
                    if chat_u64 > 0 {
                        if let Some(history) = st.chat_histories.get_mut(&chat_u64) {
                            history.retain(|m| !ids_to_delete.contains(&m.id));
                        }
                        if let Some(entries) = st.chat_pinned_entries.get_mut(&chat_u64) {
                            entries.retain(|e| !ids_to_delete.contains(&e.msg_id));
                        }
                    } else {
                        for history in st.chat_histories.values_mut() {
                            history.retain(|m| !ids_to_delete.contains(&m.id));
                        }
                        for entries in st.chat_pinned_entries.values_mut() {
                            entries.retain(|e| !ids_to_delete.contains(&e.msg_id));
                        }
                    }
                    for id in &ids_to_delete {
                        st.message_expirations.remove(id);
                    }
                    st.sync_pinned_tracker();
                    st.row_height_cache.mark_dirty();
                    st_cx.notify();
                });
                cx.notify();
            }
            UpdateEvent::UserTyping(typing_event) => {
                let target_chat_u64 = if typing_event.chat_id.0 > 0 {
                    typing_event.chat_id.0 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                if target_chat_u64 > 0 {
                    let sender_u64 = typing_event.user_id.0;
                    match typing_event.action {
                        TypingAction::Cancel => {
                            self.sidebar.update(cx, |sb, sb_cx| {
                                sb.set_typing(target_chat_u64, None);
                                sb.set_bot_execution_state(target_chat_u64, "idle");
                                sb_cx.notify();
                            });
                            self.stage.update(cx, |st, st_cx| {
                                if st.active_chat_id == Some(target_chat_u64)
                                    && (st.is_bot_chat || st.is_group_chat)
                                {
                                    st.set_bot_activity("idle", None);
                                    st_cx.notify();
                                }
                            });
                        }
                        action => {
                            let is_self_echo =
                                sender_u64 > 0 && self.session_sync.user_id == Some(sender_u64);
                            if !is_self_echo {
                                let (sender_name, _, _) = self.resolve_incoming_sender_identity(
                                    target_chat_u64,
                                    sender_u64,
                                    cx,
                                );
                                let indicator = format_typing_indicator(
                                    self.active_lang_id(),
                                    &sender_name,
                                    action,
                                );
                                self.sidebar.update(cx, |sb, sb_cx| {
                                    sb.set_typing(target_chat_u64, indicator.clone());
                                    if sb.bot_ids.contains(&target_chat_u64) {
                                        sb.set_bot_execution_state(target_chat_u64, "working");
                                    }
                                    sb_cx.notify();
                                });
                                self.stage.update(cx, |st, st_cx| {
                                    if st.active_chat_id == Some(target_chat_u64)
                                        && (st.is_bot_chat || st.is_group_chat)
                                    {
                                        if st.bot_activity_state.eq_ignore_ascii_case("idle") {
                                            st.set_bot_activity("thinking", indicator);
                                            st_cx.notify();
                                        }
                                    }
                                });
                            }
                        }
                    }
                }
                cx.notify();
            }
            UpdateEvent::MessageReactions(ev) | UpdateEvent::ReactionUpdated(ev) => {
                let msg_u64 = ev.message_id.0 as u64;
                let chat_u64 =
                    self.resolve_reaction_target_chat_id(chat_id, ev.chat_id, msg_u64, cx);
                let watermark = self
                    .session_sync
                    .reaction_pts_by_msg
                    .get(&(chat_u64, msg_u64))
                    .copied()
                    .unwrap_or(0);
                if let Some(p) = pts.filter(|&p| p > 0) {
                    if watermark > 0 && p < watermark {
                        return;
                    }
                    if p > watermark {
                        self.session_sync
                            .reaction_pts_by_msg
                            .insert((chat_u64, msg_u64), p);
                    }
                }

                let is_self_actor = ev.user_id.0 > 0
                    && self
                        .session_sync
                        .user_id
                        .is_some_and(|uid| uid == ev.user_id.0);
                let in_flight = self
                    .session_sync
                    .in_flight_reactions
                    .get(&(chat_u64, msg_u64))
                    .copied()
                    .unwrap_or(0);
                if is_self_actor && in_flight > 0 {
                    return;
                }

                let is_my_event = is_self_actor || ev.user_id.0 == 0;
                let raw_reactions = ev.reactions;
                let mut persisted_counts: Option<Vec<ReactionCount>> = None;
                self.stage.update(cx, |st, st_cx| {
                    let my_existing_chosen: HashSet<String> = if is_my_event {
                        HashSet::new()
                    } else {
                        st.messages
                            .iter()
                            .find(|m| m.id == msg_u64)
                            .or_else(|| {
                                st.chat_histories
                                    .get(&chat_u64)
                                    .and_then(|h| h.iter().find(|m| m.id == msg_u64))
                            })
                            .map(|m| {
                                m.reactions
                                    .iter()
                                    .filter(|r| r.user_reacted)
                                    .map(|r| r.emoji.clone())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let mapped: Vec<ReactionItem> = raw_reactions
                        .into_iter()
                        .map(|r| {
                            let chosen = if is_my_event {
                                r.is_chosen_by_me
                            } else {
                                my_existing_chosen.contains(&r.emoji)
                            };
                            ReactionItem {
                                emoji: r.emoji,
                                count: r.count,
                                user_reacted: chosen,
                            }
                        })
                        .collect();
                    if chat_u64 > 0 && msg_u64 > 0 {
                        let active_emojis: HashSet<String> =
                            mapped.iter().map(|r| r.emoji.clone()).collect();
                        let meta = st.message_meta.entry(msg_u64).or_default();
                        meta.reaction_voters
                            .retain(|k, _| active_emojis.contains(k));
                        if ev.user_id.0 > 0 {
                            for r in &mapped {
                                let entry =
                                    meta.reaction_voters.entry(r.emoji.clone()).or_default();
                                if (entry.len() as u32) < r.count && !entry.contains(&ev.user_id.0)
                                {
                                    entry.push(ev.user_id.0);
                                } else if (entry.len() as u32) > r.count {
                                    entry.retain(|&u| u != ev.user_id.0);
                                }
                            }
                        }
                        persisted_counts = Some(
                            mapped
                                .iter()
                                .map(|r| ReactionCount::new(&r.emoji, r.count, r.user_reacted))
                                .collect(),
                        );
                    }
                    st.set_message_reactions(chat_u64, msg_u64, mapped);
                    st_cx.notify();
                });
                if let Some(proto_counts) = persisted_counts {
                    self.client.local_store.update_reactions(
                        ChatId(chat_u64 as i64),
                        MessageId(msg_u64 as i64),
                        proto_counts,
                    );
                }
                cx.notify();
            }
            UpdateEvent::PinnedMessagesChanged {
                chat_id: ev_chat,
                pinned_ids,
            } => {
                let chat_u64 = if ev_chat.0 > 0 {
                    ev_chat.0 as u64
                } else {
                    u64::try_from(chat_id.0).unwrap_or(0)
                };
                let ids: Vec<i64> = pinned_ids.iter().map(|id| id.0).collect();
                self.apply_pinned_ids_update(chat_u64, ids, cx);
                cx.notify();
            }
            UpdateEvent::PinnedMessageChanged { message_id } => {
                let chat_u64 = self
                    .stage
                    .read(cx)
                    .active_chat_id
                    .unwrap_or_else(|| u64::try_from(chat_id.0).unwrap_or(0));
                let ids = message_id.map(|id| vec![id.0]).unwrap_or_default();
                self.apply_pinned_ids_update(chat_u64, ids, cx);
                cx.notify();
            }
            UpdateEvent::DraftUpdated {
                chat_id: ev_chat,
                draft,
                ..
            } => {
                let target_u64 = u64::try_from(ev_chat.0).unwrap_or(0);
                let tid = draft.as_ref().and_then(|d| d.topic_id).unwrap_or(0);
                let is_bot_streaming_draft = draft.as_ref().is_some_and(|d| {
                    self.stage
                        .read(cx)
                        .streaming_bot_drafts_by_chat
                        .get(&target_u64)
                        .is_some_and(|(_, streaming_txt)| {
                            d.reply_to_msg_id.is_some() || d.text == *streaming_txt
                        })
                });
                if !is_bot_streaming_draft && !self.is_e2ee_chat(target_u64) {
                    let text = draft.map(|d| d.text).unwrap_or_default();
                    if target_u64 > 0 {
                        self.session_sync
                            .last_draft_by_chat_topic
                            .insert((target_u64, tid), text.clone());
                        if tid == 0 {
                            self.sidebar.update(cx, |sb, sb_cx| {
                                sb.set_draft(target_u64, text);
                                sb_cx.notify();
                            });
                        }
                    }
                }
                cx.notify();
            }
            UpdateEvent::ReadHistory(ev) => {
                let target_chat = if ev.chat_id.0 > 0 {
                    ev.chat_id
                } else {
                    chat_id
                };
                let target_u64 = u64::try_from(target_chat.0).unwrap_or(0);
                if target_u64 > 0 {
                    if ev.is_outbox {
                        let max_u64 = u64::try_from(ev.max_id.0).unwrap_or(0);
                        self.client
                            .local_store
                            .mark_read_outbox(target_chat, ev.max_id);
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(target_u64) {
                                for m in &mut st.messages {
                                    if m.is_outgoing()
                                        && m.id <= max_u64
                                        && m.delivery_status == DeliveryStatus::Sent
                                    {
                                        m.delivery_status = DeliveryStatus::Read;
                                    }
                                }
                            }
                            if let Some(hist) = st.chat_histories.get_mut(&target_u64) {
                                for m in hist {
                                    if m.is_outgoing()
                                        && m.id <= max_u64
                                        && m.delivery_status == DeliveryStatus::Sent
                                    {
                                        m.delivery_status = DeliveryStatus::Read;
                                    }
                                }
                            }
                            st_cx.notify();
                        });
                        self.sidebar.update(cx, |sb, sb_cx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == target_u64) {
                                if d.delivery_status == DialogDeliveryStatus::Sent {
                                    d.delivery_status = DialogDeliveryStatus::Read;
                                }
                            }
                            sb_cx.notify();
                        });
                    } else {
                        self.client.local_store.mark_read_inbox(
                            target_chat,
                            ev.max_id,
                            Some(ev.unread_count),
                        );
                        self.sidebar.update(cx, |sb, sb_cx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == target_u64) {
                                d.unread_count = ev.unread_count;
                            }
                            sb.recompute_folder_badges();
                            sb_cx.notify();
                        });
                    }
                }
                cx.notify();
            }
            UpdateEvent::ReadHistoryOut { max_id } => {
                let target_u64 = u64::try_from(chat_id.0)
                    .ok()
                    .filter(|&c| c > 0)
                    .or_else(|| self.stage.read(cx).active_chat_id)
                    .unwrap_or(0);
                if target_u64 > 0 {
                    let max_u64 = u64::try_from(max_id.0).unwrap_or(0);
                    self.client
                        .local_store
                        .mark_read_outbox(ChatId(target_u64 as i64), max_id);
                    self.stage.update(cx, |st, st_cx| {
                        if st.active_chat_id == Some(target_u64) {
                            for m in &mut st.messages {
                                if m.is_outgoing()
                                    && m.id <= max_u64
                                    && m.delivery_status == DeliveryStatus::Sent
                                {
                                    m.delivery_status = DeliveryStatus::Read;
                                }
                            }
                        }
                        if let Some(hist) = st.chat_histories.get_mut(&target_u64) {
                            for m in hist {
                                if m.is_outgoing()
                                    && m.id <= max_u64
                                    && m.delivery_status == DeliveryStatus::Sent
                                {
                                    m.delivery_status = DeliveryStatus::Read;
                                }
                            }
                        }
                        st_cx.notify();
                    });
                    self.sidebar.update(cx, |sb, sb_cx| {
                        if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == target_u64) {
                            if d.delivery_status == DialogDeliveryStatus::Sent {
                                d.delivery_status = DialogDeliveryStatus::Read;
                            }
                        }
                        sb_cx.notify();
                    });
                }
                cx.notify();
            }
            UpdateEvent::FolderChanged { folder } => {
                self.client.local_store.upsert_folder(folder);
                let cached = self.client.local_store.get_folders();
                if !cached.is_empty() {
                    apply_folders_to_shell(self, &cached, cx);
                }
                self.refresh_folders(cx);
            }
            UpdateEvent::PollUpdated {
                chat_id: ev_chat,
                message_id,
                poll,
            } => {
                let target_chat_u64 = u64::try_from(ev_chat.0).unwrap_or(0);
                let target_msg_u64 = u64::try_from(message_id.0).unwrap_or(0);
                let new_content = proto_poll_card_to_stage_content(&poll);
                self.stage.update(cx, |st, st_cx| {
                    if target_msg_u64 > 0 {
                        let meta = st.message_meta.entry(target_msg_u64).or_default();
                        apply_poll_card_meta(meta, &poll);
                    }
                    if st.active_chat_id == Some(target_chat_u64) {
                        if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_msg_u64) {
                            m.content = new_content.clone();
                            st.row_height_cache.mark_dirty();
                        }
                    }
                    if let Some(hist) = st.chat_histories.get_mut(&target_chat_u64) {
                        if let Some(m) = hist.iter_mut().find(|m| m.id == target_msg_u64) {
                            m.content = new_content;
                        }
                    }
                    st_cx.notify();
                });
                cx.notify();
            }
            UpdateEvent::TodoUpdated {
                chat_id: ev_chat,
                message_id,
                todo,
            } => {
                let target_chat_u64 = u64::try_from(ev_chat.0).unwrap_or(0);
                let target_msg_u64 = u64::try_from(message_id.0).unwrap_or(0);
                self.stage.update(cx, |st, st_cx| {
                    if st.active_chat_id == Some(target_chat_u64) {
                        if let Some(m) = st.messages.iter_mut().find(|m| m.id == target_msg_u64) {
                            m.content = MessageContent::Todo(todo.clone());
                            st.row_height_cache.mark_dirty();
                        }
                    }
                    if let Some(hist) = st.chat_histories.get_mut(&target_chat_u64) {
                        if let Some(m) = hist.iter_mut().find(|m| m.id == target_msg_u64) {
                            m.content = MessageContent::Todo(todo);
                        }
                    }
                    st_cx.notify();
                });
                cx.notify();
            }
            UpdateEvent::CallUpdated {
                call_id,
                state,
                signal,
            } => {
                self.apply_call_updated_event(call_id, state, signal, cx);
            }
            UpdateEvent::StoryUpdated { story } => {
                if story.expires_at_ms <= 0 {
                    self.session_sync
                        .active_stories
                        .retain(|s| s.story_id != story.story_id);
                } else if let Some(existing) = self
                    .session_sync
                    .active_stories
                    .iter_mut()
                    .find(|s| s.story_id == story.story_id)
                {
                    *existing = story;
                } else {
                    self.session_sync.active_stories.insert(0, story);
                }
                self.rebuild_stories_sidebar_tray(cx);
                self.refresh_stories(cx);
                cx.notify();
            }
            UpdateEvent::ForumTopicChanged {
                chat_id: ev_chat,
                topic,
            } => {
                let target_u64 = u64::try_from(ev_chat.0)
                    .ok()
                    .filter(|&c| c > 0)
                    .or_else(|| u64::try_from(chat_id.0).ok().filter(|&c| c > 0))
                    .unwrap_or(0);
                if target_u64 > 0 {
                    let entry = self
                        .session_sync
                        .forum_topics_by_chat
                        .entry(target_u64)
                        .or_default();
                    let dto = gpui_telegram_client::net::http_client::ForumTopicItem {
                        topic_id: topic.topic_id,
                        title: topic.title.clone(),
                        icon_color: topic.icon_color.max(0) as u32,
                        icon_emoji_id: topic.icon_emoji_id.and_then(|v| u64::try_from(v).ok()),
                        creator_id: topic.creator_id,
                        is_closed: topic.is_closed,
                        is_pinned: topic.is_pinned,
                        is_hidden: topic.is_hidden,
                        unread_count: 0,
                    };
                    if let Some(existing) = entry.iter_mut().find(|t| t.topic_id == topic.topic_id)
                    {
                        let prev_unread = existing.unread_count;
                        *existing = dto;
                        existing.unread_count = prev_unread;
                    } else {
                        entry.push(dto);
                    }
                    let sidebar_entries: Vec<
                        crate::views::sidebar::ui::dialogs_topics_view::ForumTopicEntry,
                    > = entry
                        .iter()
                        .map(
                            |t| crate::views::sidebar::ui::dialogs_topics_view::ForumTopicEntry {
                                topic_id: u64::try_from(t.topic_id).unwrap_or(0),
                                title: t.title.clone(),
                                icon_emoji: String::new(),
                                unread_count: t.unread_count,
                                is_closed: t.is_closed,
                                is_hidden: t.is_hidden,
                                is_pinned: t.is_pinned,
                                icon_color: t.icon_color,
                            },
                        )
                        .collect();
                    let mut ui =
                        crate::views::sidebar::ui::dialogs_topics_view::DialogsTopicsViewUi::new(
                            target_u64,
                        );
                    ui.topics = sidebar_entries;
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.forum_chat_ids.insert(target_u64);
                        sb.set_forum_topics(ui);
                        sb_cx.notify();
                    });
                    if self.active_topic_id_for_chat(target_u64) == Some(topic.topic_id) {
                        self.stage.update(cx, |st, st_cx| {
                            if st.active_chat_id == Some(target_u64) {
                                st.active_topic_title = Some(topic.title.clone());
                                st.active_topic_closed = topic.is_closed;
                                st.active_topic_icon_color = Some(topic.icon_color.max(0) as u32);
                                st_cx.notify();
                            }
                        });
                    }
                }
                cx.notify();
            }
            UpdateEvent::ChatAction(
                action @ (ChatActionEvent::UserJoined { .. } | ChatActionEvent::UserLeft { .. }),
            ) => {
                let target_chat_u64 = u64::try_from(chat_id.0).unwrap_or(0);
                if matches!(action, ChatActionEvent::UserLeft { .. })
                    && target_chat_u64 > 0
                    && self.e2ee_state.is_encrypted_group(target_chat_u64)
                {
                    let _ = self
                        .client
                        .e2ee_manager()
                        .rotate_group_sender_key(target_chat_u64 as i64);
                }
                let joined_uid = match action {
                    ChatActionEvent::UserJoined { user_id } => Some(user_id.0),
                    _ => None,
                };
                if target_chat_u64 > 0
                    && self.stage.read(cx).active_chat_id == Some(target_chat_u64)
                {
                    if let Some(fence) = self.capture_client_fence() {
                        let lang_owned = self.active_lang_id().to_string();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            if let Ok(mems) = fence
                                .client
                                .get_chat_members_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    target_chat_u64 as i64,
                                )
                                .await
                            {
                                let _ = weak.update(app, |shell, cx| {
                                    if !fence.is_valid(shell) {
                                        return;
                                    }
                                    if shell.stage.read(cx).active_chat_id != Some(target_chat_u64)
                                    {
                                        return;
                                    }
                                    shell
                                        .session_sync
                                        .chat_members_by_chat
                                        .insert(target_chat_u64, mems.clone());
                                    let persisted_lead = mems.iter().find_map(|m| {
                                        m.admin_title
                                            .as_deref()
                                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"))
                                            .then_some(m.user_id)
                                    });
                                    if let Some(lead_uid) = persisted_lead {
                                        shell
                                            .session_sync
                                            .channel_lead_by_chat
                                            .insert(target_chat_u64, lead_uid);
                                        shell
                                            .bot_browser
                                            .group_orchestrator
                                            .configs
                                            .entry(target_chat_u64)
                                            .or_default()
                                            .lead_user_id = Some(lead_uid);
                                    }
                                    let mut mapped = map_chat_members_to_inspector(
                                        &mems,
                                        &shell.session_sync.contacts_list,
                                    );
                                    let is_dark = shell.theme_state.palette.mode.is_dark();
                                    for item in &mut mapped {
                                        if let Some(fb) =
                                            shell.miniapps.fabushi_bots.iter().find(|b| {
                                                b.bot_user_id > 0 && b.bot_user_id as u64 == item.id
                                            })
                                        {
                                            if !fb.display_name.trim().is_empty() {
                                                item.name = fb.display_name.trim().to_string();
                                                let init = derive_initials(&item.name);
                                                if !init.is_empty() {
                                                    item.initials = init;
                                                }
                                            }
                                            let hue = if TdesktopThemePalette::is_tinted_bot_hue(
                                                &fb.avatar_color,
                                            ) {
                                                fb.avatar_color.as_str()
                                            } else {
                                                TdesktopThemePalette::bot_hue_name_for_id(item.id)
                                            };
                                            item.color =
                                                TdesktopThemePalette::bot_hue_colors(hue, is_dark)
                                                    .0;
                                            if !item.role.eq_ignore_ascii_case("Lead") {
                                                item.role = "AI Bot".to_string();
                                            }
                                            item.is_online = true;
                                        }
                                    }
                                    let member_count = mapped.len();
                                    let invite_link =
                                        shell.inspector.read(cx).members.invite_link.clone();
                                    shell.inspector.update(cx, |insp, icx| {
                                        insp.sync_members(mapped, invite_link, true);
                                        if let Some(juid) = joined_uid.filter(|&id| id > 0) {
                                            insp.remove_add_member_candidate(juid);
                                        }
                                        icx.notify();
                                    });
                                    shell.stage.update(cx, |st, st_cx| {
                                        if st.active_chat_id == Some(target_chat_u64)
                                            && member_count > 0
                                        {
                                            st.chat_subtitle = if lang_owned.starts_with("zh") {
                                                format!("{member_count} 位成员")
                                            } else {
                                                format!("{member_count} members")
                                            };
                                            st_cx.notify();
                                        }
                                    });
                                    shell.sync_composer_mention_candidates(
                                        target_chat_u64,
                                        Some(mems.as_slice()),
                                        cx,
                                    );
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }
                }
                cx.notify();
            }
            UpdateEvent::AgentFloorChanged {
                chat_id: ev_chat,
                current_speaker,
                queued_count,
                loop_hops,
            } => {
                let target_chat_u64 = if ev_chat.0 > 0 {
                    ev_chat.0 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                if target_chat_u64 > 0 {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let lang = self.active_lang_id();
                    let resolved_speaker = current_speaker
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|sp| {
                            if sp
                                .strip_prefix("bot_")
                                .and_then(|n| n.parse::<i64>().ok())
                                .is_some()
                            {
                                let stage_ref = self.stage.read(cx);
                                if stage_ref.active_chat_id == Some(target_chat_u64) {
                                    let resolved = stage_ref.resolve_floor_speaker_label(Some(sp));
                                    if resolved != sp {
                                        return resolved;
                                    }
                                }
                                if let Some(dlg) = self.sidebar.read(cx).dialogs.iter().find(|d| {
                                    d.id == target_chat_u64 && !d.peer_name.trim().is_empty()
                                }) {
                                    if !dlg.folder.eq_ignore_ascii_case("Groups")
                                        && !dlg.folder.eq_ignore_ascii_case("Channels")
                                    {
                                        return dlg.peer_name.trim().to_string();
                                    }
                                }
                            }
                            sp.to_string()
                        });
                    let sidebar_indicator = resolved_speaker.as_deref().map(|sp| {
                        if queued_count > 0 {
                            if lang.starts_with("zh") {
                                format!("{sp} 正在发言 (+{queued_count} 排队)")
                            } else {
                                format!("{sp} speaking (+{queued_count} queued)")
                            }
                        } else if lang.starts_with("zh") {
                            format!("{sp} 正在发言…")
                        } else {
                            format!("{sp} is responding…")
                        }
                    });
                    self.stage.update(cx, |st, st_cx| {
                        st.on_agent_floor_changed(
                            target_chat_u64,
                            resolved_speaker.clone(),
                            queued_count,
                            loop_hops,
                            now_ms,
                        );
                        st_cx.notify();
                    });
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.set_typing(target_chat_u64, sidebar_indicator);
                        sb_cx.notify();
                    });
                }
                cx.notify();
            }
            UpdateEvent::AgentHandoffEvent {
                chat_id: ev_chat,
                from_agent,
                to_agent,
                hop,
                max_hops,
            } => {
                let target_chat_u64 = if ev_chat.0 > 0 {
                    ev_chat.0 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                if target_chat_u64 > 0 {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let lang = self.active_lang_id();
                    let indicator = if lang.starts_with("zh") {
                        format!("{from_agent} → {to_agent} · 第 {hop}/{max_hops} 轮")
                    } else {
                        format!("{from_agent} → {to_agent} · Turn {hop}/{max_hops}")
                    };
                    self.stage.update(cx, |st, st_cx| {
                        st.on_agent_handoff(
                            target_chat_u64,
                            from_agent,
                            to_agent,
                            hop,
                            max_hops,
                            now_ms,
                        );
                        st_cx.notify();
                    });
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.set_typing(target_chat_u64, Some(indicator));
                        sb_cx.notify();
                    });
                }
                cx.notify();
            }
            UpdateEvent::AgentWorkspaceUpdated {
                chat_id: ev_chat,
                revision,
                key,
                value: _,
                updated_by: _,
            } => {
                let target_chat_u64 = if ev_chat.0 > 0 {
                    ev_chat.0 as u64
                } else if chat_id.0 > 0 {
                    chat_id.0 as u64
                } else {
                    0
                };
                if target_chat_u64 > 0 {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    self.stage.update(cx, |st, st_cx| {
                        st.on_agent_workspace_updated(target_chat_u64, revision, key, now_ms);
                        st_cx.notify();
                    });
                }
                cx.notify();
            }
            UpdateEvent::BotActivityChanged {
                chat_id: ev_chat,
                bot_user_id,
                state,
                detail,
            } => {
                let target_chat_u64 = match classify_bot_activity_event(
                    ev_chat.0,
                    &state,
                    detail.as_deref(),
                ) {
                    BotActivityRoute::BillingUpdated => {
                        self.handle_ws_billing_updated_event(&state, detail.as_deref(), cx);
                        return;
                    }
                    BotActivityRoute::RemoteControlSystem => {
                        self.refresh_remote_assist_and_grants(cx);
                        return;
                    }
                    BotActivityRoute::IgnoreSystemEvent => {
                        return;
                    }
                    BotActivityRoute::ChatActivity(cid) => cid,
                };
                if target_chat_u64 > 0 {
                    let is_idle = state.trim().is_empty() || state.eq_ignore_ascii_case("idle");
                    let is_streaming_draft = state.eq_ignore_ascii_case("streaming_draft");
                    let lang = self.active_lang_id();
                    let formatted_detail = detail.map(|raw| {
                        if let Some(short) = extract_projected_miniapp_short_name(&raw) {
                            let app_title = self.resolve_miniapp_title_by_short_name(short);
                            format_miniapp_tool_display_label(&raw, app_title.as_deref())
                        } else {
                            raw
                        }
                    });
                    let sidebar_indicator = if is_idle {
                        None
                    } else if is_streaming_draft {
                        Some(tr_str(lang, "正在流式回复...", "Streaming reply...").to_string())
                    } else {
                        Some(match state.as_str() {
                            "tool" => formatted_detail
                                .as_deref()
                                .map(|t| format!("正在调用 {t}..."))
                                .unwrap_or_else(|| "正在调用工具...".to_string()),
                            "writing" => formatted_detail
                                .clone()
                                .unwrap_or_else(|| "正在组织回复...".to_string()),
                            _ => formatted_detail
                                .clone()
                                .unwrap_or_else(|| "AI 正在思考...".to_string()),
                        })
                    };
                    let is_group_or_channel = self
                        .session_sync
                        .rich_chats_by_id
                        .get(&target_chat_u64)
                        .is_some_and(|rc| rc.is_group || rc.is_channel)
                        || self.sidebar.read(cx).dialogs.iter().any(|d| {
                            d.id == target_chat_u64
                                && (d.folder.eq_ignore_ascii_case("Groups")
                                    || d.folder.eq_ignore_ascii_case("Channels"))
                        })
                        || (self.stage.read(cx).active_chat_id == Some(target_chat_u64)
                            && self.stage.read(cx).is_group_chat);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        if !is_group_or_channel {
                            sb.bot_ids.insert(target_chat_u64);
                            sb.set_bot_execution_state(target_chat_u64, &state);
                        }
                        sb.set_typing(target_chat_u64, sidebar_indicator);
                        sb_cx.notify();
                    });
                    self.stage.update(cx, |st, st_cx| {
                        if is_streaming_draft {
                            if let Some(ref draft_txt) = formatted_detail {
                                st.set_streaming_bot_draft(
                                    target_chat_u64,
                                    bot_user_id.0,
                                    draft_txt.clone(),
                                );
                            }
                        } else if is_idle {
                            st.clear_streaming_bot_draft(target_chat_u64, Some(bot_user_id.0));
                        }
                        if st.active_chat_id == Some(target_chat_u64) {
                            if !is_group_or_channel && !st.is_group_chat {
                                st.is_bot_chat = true;
                            }
                            if !is_streaming_draft {
                                st.set_bot_activity(&state, formatted_detail);
                            }
                            st_cx.notify();
                        }
                    });
                }
                cx.notify();
            }
            UpdateEvent::MiniAppWebMcpCommand(mut cmd) => {
                let leaked_leases =
                    crate::views::app_shell::local_miniapp_bridge::strip_host_file_leases_recursive(
                        &mut cmd.arguments,
                    );
                if !leaked_leases.is_empty() {
                    fabushi_harness::miniapp::global_host_file_lease_registry()
                        .revoke_leases(&leaked_leases);
                }
                if !self.try_handle_server_webmcp_command_headlessly(&cmd, cx) {
                    if let Err(size_err) =
                        crate::views::app_shell::local_miniapp_bridge::enforce_tier2_webmcp_file_size_limit(
                            &cmd.arguments,
                        )
                    {
                        let _ = self.client.send_webmcp_result(
                            gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpResponse {
                                request_id: cmd.request_id,
                                ok: false,
                                error: Some(size_err),
                                control_mode: MiniAppControlMode::Idle,
                                ..Default::default()
                            },
                        );
                    } else {
                        cmd.arguments = fabushi_harness::miniapp::strip_oversized_inline_content(
                            &cmd.arguments,
                            fabushi_harness::miniapp::DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
                        );
                        self.launch_miniapp_for_webmcp(cmd, cx);
                    }
                }
            }
            UpdateEvent::CodingHostCommand(cmd) => {
                self.handle_coding_host_command(cmd, cx);
            }
            UpdateEvent::ComputerCommandDispatched(cmd) => {
                self.handle_pushed_computer_command(cmd, cx);
            }
            UpdateEvent::ComputerCommandCancelled { command_id, .. } => {
                self.handle_cancelled_computer_command(&command_id, cx);
            }
            UpdateEvent::MiniAppControlStatus {
                bot_username,
                short_name,
                chat_id: ev_chat,
                bot_user_id,
                app_title,
                mode,
                status_text,
                active_tool,
            } => {
                let lang = self.active_lang_id();
                let clean_un = bot_username.trim().trim_start_matches('@').to_string();
                let was_user_takeover = self
                    .miniapps
                    .floating_pip_status
                    .as_ref()
                    .is_some_and(|ps| ps.mode == MiniAppControlMode::UserTakeover)
                    || self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
                        let w = ov.read(cx);
                        w.bot_username
                            .trim_start_matches('@')
                            .eq_ignore_ascii_case(&clean_un)
                            && w.current_short_name().eq_ignore_ascii_case(&short_name)
                            && w.control_mode == MiniAppControlMode::UserTakeover
                    });
                let is_minimized_pip = self.miniapps.is_miniapp_minimized
                    || self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
                        let w = ov.read(cx);
                        w.is_floating_pip && !w.is_open
                    });
                let effective_status_text = if mode == MiniAppControlMode::Idle
                    && is_minimized_pip
                    && !was_user_takeover
                    && (status_text.trim().is_empty()
                        || status_text.contains("AI 操控中")
                        || status_text.contains("AI 正在操控"))
                {
                    tr_str(lang, "已完成 · 可展开查看", "Done · Expand to view").to_string()
                } else {
                    status_text.clone()
                };
                let effective_active_tool = if mode == MiniAppControlMode::Idle {
                    None
                } else {
                    active_tool.map(|t| {
                        let title_opt = (!app_title.trim().is_empty())
                            .then(|| app_title.clone())
                            .or_else(|| {
                                extract_projected_miniapp_short_name(&t)
                                    .and_then(|s| self.resolve_miniapp_title_by_short_name(s))
                            });
                        format_miniapp_tool_display_label(&t, title_opt.as_deref())
                    })
                };
                let next_status = crate::views::app_shell::shell_state::FloatingPipStatus {
                    bot_username: clean_un.clone(),
                    short_name: short_name.clone(),
                    chat_id: ev_chat.0,
                    bot_user_id: bot_user_id.0,
                    app_title,
                    mode,
                    status_text: effective_status_text.clone(),
                    active_tool: effective_active_tool.clone(),
                };
                self.miniapps.floating_pip_status = if mode == MiniAppControlMode::Idle
                    && !self.miniapps.is_miniapp_minimized
                    && self.miniapps.miniapp_overlay.is_none()
                {
                    None
                } else {
                    Some(next_status)
                };
                if let Some(ref ov) = self.miniapps.miniapp_overlay {
                    let matches = {
                        let w = ov.read(cx);
                        w.bot_username
                            .trim_start_matches('@')
                            .eq_ignore_ascii_case(&clean_un)
                            && w.current_short_name().eq_ignore_ascii_case(&short_name)
                    };
                    if matches {
                        ov.update(cx, |w, wcx| {
                            w.apply_control_status(
                                mode,
                                &effective_status_text,
                                effective_active_tool.as_deref(),
                            );
                            wcx.notify();
                        });
                    }
                }
                cx.notify();
            }
            UpdateEvent::UserCreationChanged {
                creation_id,
                owner_user_id,
                kind,
                review_status,
                cloud_revision,
            } => {
                self.handle_ws_user_creation_changed(
                    creation_id,
                    owner_user_id,
                    kind,
                    review_status,
                    cloud_revision,
                    cx,
                );
            }
            UpdateEvent::PublicCatalogChanged {
                creation_id,
                kind,
                action,
            } => {
                self.handle_ws_public_catalog_changed(creation_id, kind, action, cx);
            }
            UpdateEvent::CommunityEvent {
                event_kind,
                community_id,
                post_id,
                comment_id,
                actor_id,
                payload_json,
                timestamp_ms,
            } => {
                self.handle_community_ws_event(
                    event_kind,
                    community_id,
                    post_id,
                    comment_id,
                    actor_id,
                    payload_json,
                    timestamp_ms,
                    cx,
                );
            }
            UpdateEvent::GroupCallUpdated {
                chat_id: ev_chat,
                room_id,
                participants,
                active_speakers,
                screen_sharer,
            } => {
                if let Ok(cid) = u64::try_from(ev_chat.0) {
                    self.apply_group_call_state_update(
                        cid,
                        room_id,
                        participants,
                        active_speakers.into_iter().map(|u| u.0).collect(),
                        screen_sharer.map(|u| u.0),
                        cx,
                    );
                }
            }
            UpdateEvent::SecretChatUpdated {
                chat_id: ev_chat,
                state,
                peer_public_key_b64,
                key_fingerprint,
                ttl_seconds,
            } => {
                self.handle_secret_chat_updated_event(
                    ev_chat,
                    state,
                    peer_public_key_b64,
                    key_fingerprint,
                    ttl_seconds,
                    cx,
                );
            }
            UpdateEvent::AdminLogEntryAdded {
                chat_id: ev_chat, ..
            } => {
                use crate::views::boxes::modal_types::{ModalActionOutcome, ModalDialogKind};
                let target_u64 = u64::try_from(ev_chat.0).unwrap_or(0);
                if target_u64 > 0 {
                    let active_log_modal = match self.modal_container.read(cx).dialog.kind.as_ref()
                    {
                        Some(ModalDialogKind::AdminLogViewer {
                            chat_id: c,
                            active_filter,
                            search_query,
                            ..
                        }) if *c == target_u64 => {
                            Some((active_filter.clone(), search_query.clone()))
                        }
                        _ => None,
                    };
                    if let Some((filter, query)) = active_log_modal {
                        self.handle_modal_outcome(
                            ModalActionOutcome::ReloadAdminLog {
                                chat_id: target_u64,
                                filter,
                                query,
                                before_id: None,
                            },
                            cx,
                        );
                    }
                }
            }
            UpdateEvent::JoinRequestUpdated {
                chat_id: ev_chat, ..
            } => {
                use crate::views::boxes::modal_types::ModalDialogKind;
                let target_u64 = u64::try_from(ev_chat.0).unwrap_or(0);
                if target_u64 > 0 {
                    let is_active = self.stage.read(cx).active_chat_id == Some(target_u64);
                    let is_modal_open = matches!(
                        self.modal_container.read(cx).dialog.kind,
                        Some(ModalDialogKind::ManageJoinRequests { chat_id: c, .. }) if c == target_u64
                    );
                    if is_active || is_modal_open {
                        self.spawn_authed_shell_fut(
                            cx,
                            move |f| async move {
                                f.client
                                    .list_join_requests(target_u64 as i64, Some("pending"))
                                    .await
                            },
                            move |s, res, cx| {
                                if let Ok(requests) = res {
                                    let cnt = requests.len();
                                    s.inspector.update(cx, |insp, icx| {
                                        if s.stage.read(icx).active_chat_id == Some(target_u64) {
                                            insp.pending_join_requests_count = cnt;
                                            icx.notify();
                                        }
                                    });
                                    s.modal_container.update(cx, |m, mcx| {
                                        if matches!(
                                            m.dialog.kind,
                                            Some(ModalDialogKind::ManageJoinRequests { chat_id: c, .. }) if c == target_u64
                                        ) {
                                            m.dialog.kind = Some(ModalDialogKind::ManageJoinRequests {
                                                chat_id: target_u64,
                                                requests,
                                            });
                                            mcx.notify();
                                        }
                                    });
                                }
                            },
                        );
                    }
                }
            }
            UpdateEvent::CallbackQueryAnswered {
                query_id: _,
                chat_id: ev_chat,
                message_id,
                text,
                show_alert,
                url,
            } => {
                use crate::views::boxes::modal_types::ModalDialogKind;
                let target_u64 = if ev_chat.0 > 0 {
                    ev_chat.0 as u64
                } else {
                    u64::try_from(chat_id.0).unwrap_or(0)
                };
                let mid_u64 = u64::try_from(message_id.0).unwrap_or(0);
                self.stage.update(cx, |st, st_cx| {
                    if mid_u64 > 0 {
                        st.pending_callback_buttons.retain(|(m, _)| *m != mid_u64);
                    } else {
                        st.pending_callback_buttons.clear();
                    }
                    st_cx.notify();
                });
                if self.overlays.is_passcode_locked {
                    // Never open modals, write clipboard, show toasts, or launch external URLs while locked.
                    cx.notify();
                    return;
                }
                let trimmed_text = text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if show_alert {
                    if let Some(body) = trimmed_text {
                        let lang = self.active_lang_id();
                        let title = tr_str(lang, "机器人提示", "Bot Alert");
                        self.open_modal_dialog(
                            title,
                            ModalDialogKind::InfoDocument {
                                title: title.to_string(),
                                body,
                            },
                            400.0,
                            240.0,
                            cx,
                        );
                    }
                } else if let Some(toast_txt) = trimmed_text {
                    if target_u64 > 0 && self.stage.read(cx).active_chat_id == Some(target_u64) {
                        self.show_chat_toast(target_u64, toast_txt, 2800, cx);
                    } else {
                        self.show_toast(toast_txt, 2800, cx);
                    }
                }
                if let Some(raw_url) = url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if !self.try_handle_or_swallow_apple_deep_link(raw_url, false, cx) {
                        if is_safe_inline_external_url(raw_url) {
                            if raw_url.to_ascii_lowercase().starts_with("tg://") {
                                let _ = self.handle_deep_link(raw_url, cx);
                            } else if !self.launch_miniapp_from_uri(
                                raw_url,
                                (target_u64 > 0).then_some(target_u64),
                                gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::InlineKeyboard,
                                cx,
                            ) {
                                self.open_external_url_with_toast(raw_url, cx);
                            }
                        }
                    }
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn apply_new_message_event(&mut self, chat_id: ChatId, msg: Message, cx: &mut Context<Self>) {
        let is_outgoing = self
            .session_sync
            .user_id
            .is_some_and(|uid| uid == msg.sender_id.0);
        let current_user_id = self.session_sync.user_id.unwrap_or(0);
        let chat_u64 = if msg.chat_id.0 > 0 {
            msg.chat_id.0 as u64
        } else if chat_id.0 > 0 {
            chat_id.0 as u64
        } else {
            0
        };
        let server_id = u64::try_from(msg.id.0).unwrap_or(0);

        let outbox_read_max = self
            .client
            .local_store
            .read_outbox_max_id(ChatId(chat_u64 as i64))
            .and_then(|m| u64::try_from(m.0).ok());
        let outgoing_delivery_status = if !is_outgoing {
            DeliveryStatus::Read
        } else if outbox_read_max.is_some_and(|max_u64| server_id > 0 && server_id <= max_u64) {
            DeliveryStatus::Read
        } else {
            DeliveryStatus::Sent
        };

        if let Some(nonce) = msg.client_nonce {
            let was_tracked = self
                .session_sync
                .pending_outgoing_nonces
                .remove(&nonce)
                .is_some()
                || self
                    .session_sync
                    .resolved_outgoing_nonces
                    .contains_key(&nonce)
                || self.has_stage_or_history_message(chat_u64, nonce, cx)
                || (server_id > 0 && self.has_stage_or_history_message(chat_u64, server_id, cx));
            if was_tracked {
                if server_id > 0 {
                    self.session_sync
                        .resolved_outgoing_nonces
                        .insert(nonce, server_id);
                }
                self.reconcile_outgoing_message(
                    chat_u64,
                    nonce,
                    server_id,
                    outgoing_delivery_status,
                    0,
                    cx,
                );
                return;
            }
        }
        if server_id > 0 && self.has_stage_or_history_message(chat_u64, server_id, cx) {
            if is_outgoing {
                self.reconcile_outgoing_message(
                    chat_u64,
                    server_id,
                    server_id,
                    outgoing_delivery_status,
                    0,
                    cx,
                );
            }
            return;
        }

        let (stage_content, raw_text, sidebar_preview) = match &msg.content {
            gpui_telegram_proto::message::MessageContent::Text { text, .. } => (
                MessageContent::Text {
                    text: text.clone(),
                    is_edited: false,
                },
                text.clone(),
                format_sidebar_preview(text),
            ),
            gpui_telegram_proto::message::MessageContent::Photo {
                file_id,
                caption,
                width,
                height,
            } => {
                let resolved_url = crate::views::stage::rich_meta::lookup_local_media_path(file_id)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| file_id.clone());
                let preview = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| format!("📷 {c}"))
                    .unwrap_or_else(|| "📷 图片".to_string());
                (
                    MessageContent::Media {
                        media_type: crate::views::stage::cards::models::MediaType::Photo,
                        url: resolved_url,
                        width: if *width > 0 { *width } else { 640 },
                        height: if *height > 0 { *height } else { 480 },
                        duration_secs: None,
                        file_size_bytes: 0,
                        caption: caption.clone(),
                        is_streaming: false,
                    },
                    caption.clone().unwrap_or_else(|| "[Photo]".to_string()),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Video {
                file_id,
                duration,
                width,
                height,
                caption,
            } => {
                let resolved_url = crate::views::stage::rich_meta::lookup_local_media_path(file_id)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| file_id.clone());
                let preview = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| format!("🎬 {c}"))
                    .unwrap_or_else(|| "🎬 视频".to_string());
                (
                    MessageContent::Media {
                        media_type: crate::views::stage::cards::models::MediaType::Video,
                        url: resolved_url,
                        width: if *width > 0 { *width } else { 640 },
                        height: if *height > 0 { *height } else { 480 },
                        duration_secs: Some(*duration),
                        file_size_bytes: 0,
                        caption: caption.clone(),
                        is_streaming: false,
                    },
                    caption.clone().unwrap_or_else(|| "[Video]".to_string()),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Media(m) => {
                let resolved_url =
                    crate::views::stage::rich_meta::lookup_local_media_path(&m.file_id)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| m.file_id.clone());
                let is_video = m.mime_type.starts_with("video/");
                let preview = m
                    .caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        if is_video {
                            "🎬 视频".to_string()
                        } else {
                            "📷 图片".to_string()
                        }
                    });
                (
                    MessageContent::Media {
                        media_type: if is_video {
                            crate::views::stage::cards::models::MediaType::Video
                        } else {
                            crate::views::stage::cards::models::MediaType::Photo
                        },
                        url: resolved_url,
                        width: m.width.filter(|&v| v > 0).unwrap_or(640),
                        height: m.height.filter(|&v| v > 0).unwrap_or(480),
                        duration_secs: m.duration_seconds,
                        file_size_bytes: m.size_bytes,
                        caption: m.caption.clone(),
                        is_streaming: false,
                    },
                    m.caption.clone().unwrap_or_else(|| "[Media]".to_string()),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Voice(v) => {
                let clean_transcript = v
                    .transcript
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let plain = match clean_transcript.as_deref() {
                    Some(t) => format!("Voice ({}s): {t}", v.duration_seconds),
                    None => format!("Voice ({}s)", v.duration_seconds),
                };
                let preview = match clean_transcript.as_deref() {
                    Some(t) => format!("🎤 {t}"),
                    None => format!("🎤 语音 ({}s)", v.duration_seconds),
                };
                (
                    MessageContent::Voice {
                        file_id: Some(v.file_id.clone()),
                        duration_secs: v.duration_seconds,
                        waveform_5bit:
                            crate::views::app_shell::shell_truth::decode_wire_voice_waveform_bars(
                                &v.waveform,
                            ),
                        playback_position_secs: 0.0,
                        is_playing: false,
                        playback_speed: 1.0,
                        transcript: clean_transcript,
                    },
                    plain,
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::VideoNote(vn) => {
                let resolved_url =
                    crate::views::stage::rich_meta::lookup_local_media_path(&vn.file_id)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| vn.file_id.clone());
                let diam = if vn.diameter > 0 { vn.diameter } else { 240 };
                (
                    MessageContent::VideoNote {
                        file_id: Some(vn.file_id.clone()),
                        url: resolved_url,
                        duration_secs: vn.duration_seconds,
                        diameter: diam,
                        playback_position_secs: 0.0,
                        is_playing: false,
                        is_muted: true,
                    },
                    format!("Video note ({}s)", vn.duration_seconds),
                    format!("📹 视频消息 ({}s)", vn.duration_seconds),
                )
            }
            gpui_telegram_proto::message::MessageContent::Encrypted(env) => {
                match self.decrypt_incoming_ws_encrypted_message(
                    chat_u64,
                    server_id,
                    msg.sender_id.0,
                    is_outgoing,
                    env,
                    cx,
                ) {
                    Some(decoded) => decoded,
                    None => {
                        cx.notify();
                        return;
                    }
                }
            }
            gpui_telegram_proto::message::MessageContent::Document {
                file_id,
                file_name,
                mime_type,
                size_bytes,
                caption,
            } => {
                let clean_caption = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let preview = match clean_caption.as_deref() {
                    Some(cap) => format!("📄 {file_name} · {cap}"),
                    None => format!("📄 {file_name}"),
                };
                (
                    MessageContent::Document {
                        file_id: file_id.clone(),
                        file_name: file_name.clone(),
                        mime_type: mime_type.clone(),
                        size_bytes: *size_bytes,
                        caption: clean_caption,
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Audio {
                file_id,
                duration,
                title,
                performer,
                caption,
            } => {
                let clean_caption = caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let label = title.as_deref().or(performer.as_deref()).unwrap_or("Audio");
                let preview = match clean_caption.as_deref() {
                    Some(cap) => format!("🎵 {label} · {cap}"),
                    None => format!("🎵 {label}"),
                };
                (
                    MessageContent::Audio {
                        file_id: file_id.clone(),
                        duration_secs: *duration,
                        title: title.clone(),
                        performer: performer.clone(),
                        mime_type: "audio/mpeg".to_string(),
                        size_bytes: 0,
                        playback_position_secs: 0.0,
                        is_playing: false,
                        playback_speed: 1.0,
                        caption: clean_caption,
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Sticker(s) => {
                let emoji = s
                    .emoji
                    .as_deref()
                    .filter(|e| !e.trim().is_empty())
                    .unwrap_or("✨")
                    .to_string();
                let preview = format!("{emoji} Sticker");
                (
                    MessageContent::Sticker {
                        file_id: s.file_id.clone(),
                        emoji: emoji.clone(),
                        width: if s.width > 0 { s.width } else { 192 },
                        height: if s.height > 0 { s.height } else { 192 },
                        is_animated: s.is_animated,
                        is_video: s.is_video,
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Animation(a) => {
                let preview = a
                    .caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| format!("GIF · {c}"))
                    .unwrap_or_else(|| "GIF".to_string());
                (
                    MessageContent::Animation {
                        file_id: a.file_id.clone(),
                        width: if a.width > 0 { a.width } else { 320 },
                        height: if a.height > 0 { a.height } else { 240 },
                        duration_secs: a.duration_seconds,
                        mime_type: a.mime_type.clone(),
                        caption: a.caption.clone(),
                    },
                    a.caption.clone().unwrap_or_else(|| "GIF".to_string()),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Contact(c) => {
                let full = match c.last_name.as_deref() {
                    Some(ln) if !ln.trim().is_empty() => format!("{} {}", c.first_name, ln),
                    _ => c.first_name.clone(),
                };
                let preview = format!("👤 {full}");
                (
                    MessageContent::Contact {
                        phone_number: c.phone_number.clone(),
                        first_name: c.first_name.clone(),
                        last_name: c.last_name.clone(),
                        user_id: c.user_id.and_then(|u| u64::try_from(u).ok()),
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Location(loc) => (
                MessageContent::Location {
                    latitude: loc.latitude,
                    longitude: loc.longitude,
                    title: "Location".to_string(),
                    address: format!("{:.4}, {:.4}", loc.latitude, loc.longitude),
                },
                "📍 Location".to_string(),
                "📍 Location".to_string(),
            ),
            gpui_telegram_proto::message::MessageContent::LiveLocation(ll) => (
                MessageContent::LiveLocation {
                    latitude: ll.latitude,
                    longitude: ll.longitude,
                    heading: ll.heading,
                    live_period_seconds: ll.live_period_seconds,
                    expires_at_ms: ll.expires_at_ms,
                },
                "📍 Live Location".to_string(),
                "📍 Live Location".to_string(),
            ),
            gpui_telegram_proto::message::MessageContent::Venue(v) => (
                MessageContent::Venue {
                    latitude: v.latitude,
                    longitude: v.longitude,
                    title: v.title.clone(),
                    address: v.address.clone(),
                    provider: v.foursquare_type.clone(),
                    venue_id: v.foursquare_id.clone(),
                },
                format!("📍 {}", v.title),
                format!("📍 {}", v.title),
            ),
            gpui_telegram_proto::message::MessageContent::WebPage(wp) => {
                let preview = wp.title.clone().unwrap_or_else(|| wp.url.clone());
                (
                    MessageContent::WebPage {
                        url: wp.url.clone(),
                        display_url: wp.display_url.clone(),
                        site_name: wp.site_name.clone(),
                        title: wp.title.clone(),
                        description: wp.description.clone(),
                        image_file_id: wp.image_url.clone(),
                        has_instant_view: wp.has_instant_view,
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Dice(d) => {
                let preview = format!("{} ({})", d.emoji, d.value);
                (
                    MessageContent::Dice {
                        emoji: d.emoji.clone(),
                        value: d.value,
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Todo(todo) => {
                let preview = format!("☑️ {}", todo.title);
                (MessageContent::Todo(todo.clone()), preview.clone(), preview)
            }
            gpui_telegram_proto::message::MessageContent::Poll(poll) => {
                let preview = format!("📊 {}", poll.question);
                (
                    proto_poll_card_to_stage_content(poll),
                    poll.question.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Invoice(inv) => {
                let status = match inv.status {
                    gpui_telegram_proto::cards::PaymentStatus::Paid => InvoiceStatus::Paid,
                    gpui_telegram_proto::cards::PaymentStatus::Refunded => InvoiceStatus::Refunded,
                    _ => {
                        if inv.is_paid {
                            InvoiceStatus::Paid
                        } else {
                            InvoiceStatus::Pending
                        }
                    }
                };
                let preview = format!("⭐ {}", inv.title);
                (
                    MessageContent::Invoice {
                        title: inv.title.clone(),
                        description: inv.description.clone(),
                        amount_stars: inv.total_amount.max(inv.amount_cents),
                        currency: inv.currency.clone(),
                        status,
                        receipt_id: (!inv.invoice_id.trim().is_empty())
                            .then(|| inv.invoice_id.clone()),
                    },
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::GenerativeCard(card) => {
                let preview = card.title.clone();
                (
                    MessageContent::GenerativeCard(card.clone()),
                    preview.clone(),
                    preview,
                )
            }
            gpui_telegram_proto::message::MessageContent::Call(call) => {
                let dur = call.duration_seconds.unwrap_or(0);
                let reason = call.discard_reason.as_deref().unwrap_or("");
                let direction = if reason.eq_ignore_ascii_case("missed")
                    || reason.eq_ignore_ascii_case("busy")
                {
                    CallDirection::Missed
                } else if is_outgoing {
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
                (
                    MessageContent::Call {
                        call_type: if call.is_video {
                            CallType::Video
                        } else {
                            CallType::Voice
                        },
                        direction,
                        duration_secs: dur,
                        status_text: status_text.clone(),
                    },
                    format!("📞 {status_text}"),
                    format!("📞 {status_text}"),
                )
            }
            gpui_telegram_proto::message::MessageContent::ServiceAction(sa) => (
                MessageContent::Service {
                    text: sa.text.clone(),
                    service_type: decode_service_action_type(&sa.action),
                },
                sa.text.clone(),
                sa.text.clone(),
            ),
            gpui_telegram_proto::message::MessageContent::HtmlWidget(w) => {
                let body = w
                    .fallback_text
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| w.widget_url.clone());
                let preview = if w.title.is_empty() {
                    "Widget".to_string()
                } else {
                    w.title.clone()
                };
                (
                    MessageContent::HtmlWidget {
                        html: body,
                        title: (!w.title.is_empty()).then(|| w.title.clone()),
                        height: w.height_px,
                    },
                    preview.clone(),
                    preview,
                )
            }
        };
        let inline_kb = msg
            .reply_markup
            .as_ref()
            .and_then(proto_reply_markup_to_inline_stage)
            .flatten()
            .or_else(|| {
                msg.inline_keyboard
                    .as_deref()
                    .and_then(proto_keyboard_to_stage)
            })
            .or_else(|| {
                serde_json::to_value(&msg.content)
                    .ok()
                    .and_then(|val| decode_inline_keyboard_json(&val))
            });

        let (sender_name, avatar_initials, avatar_color) = if is_outgoing {
            let my_name = self
                .session_sync
                .username
                .clone()
                .unwrap_or_else(|| "You".to_string());
            let init = derive_initials(&my_name);
            (
                my_name,
                if init.is_empty() {
                    "ME".to_string()
                } else {
                    init
                },
                peer_avatar_color(current_user_id),
            )
        } else {
            self.resolve_incoming_sender_identity(chat_u64, msg.sender_id.0, cx)
        };

        let reply_ref = msg.reply_to.as_ref().and_then(|hdr| {
            let target_id = u64::try_from(hdr.reply_to_msg_id.0).ok()?;
            if target_id == 0 {
                return None;
            }
            let st = self.stage.read(cx);
            let existing = if st.active_chat_id == Some(chat_u64) {
                st.messages.iter().find(|m| m.id == target_id)
            } else {
                st.chat_histories
                    .get(&chat_u64)
                    .and_then(|h| h.iter().find(|m| m.id == target_id))
            };
            if let Some(target_msg) = existing {
                let snippet = hdr
                    .quote_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| match &target_msg.content {
                        MessageContent::Text { text, .. } => {
                            text.chars().take(80).collect::<String>()
                        }
                        MessageContent::Media { caption, .. } => {
                            caption.clone().unwrap_or_else(|| "[Media]".to_string())
                        }
                        _ => "[Message]".to_string(),
                    });
                Some(crate::views::stage::cards::ReplyReference {
                    message_id: target_id,
                    sender_name: target_msg.sender_name.clone(),
                    snippet,
                })
            } else {
                hdr.quote_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|q| crate::views::stage::cards::ReplyReference {
                        message_id: target_id,
                        sender_name: String::new(),
                        snippet: q.chars().take(80).collect(),
                    })
            }
        });

        let model = MessageItemModel {
            id: server_id,
            sender_id: msg.sender_id.0,
            sender_name: sender_name.clone(),
            avatar_initials,
            avatar_color,
            direction: if is_outgoing {
                MessageDirection::Outgoing
            } else {
                MessageDirection::Incoming
            },
            timestamp: msg
                .date
                .with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string(),
            delivery_status: outgoing_delivery_status,
            reply_to: reply_ref,
            reactions: vec![],
            content: stage_content,
            bot_keyboard: inline_kb.clone(),
            is_pinned: false,
        };

        let mut incoming_meta = crate::views::stage::rich_meta::MessageRichMeta::default();
        incoming_meta.timestamp_unix = msg.date.timestamp();
        incoming_meta.grouped_id = msg.grouped_id;
        incoming_meta.is_spoiler_media = msg.media_spoiler;
        incoming_meta.invert_caption = msg.invert_caption;
        if let Some(ed) = msg.edit_date {
            incoming_meta.edit_date =
                Some(ed.with_timezone(&chrono::Local).format("%H:%M").to_string());
        }
        if let Some(ref fi) = msg.forward_info {
            let sender_label = fi
                .from_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("{:?}", fi.from_id));
            incoming_meta.forward_from = Some(ForwardHeader {
                sender_name: sender_label,
                peer_id: None,
                origin_date: chrono::DateTime::<chrono::Utc>::from_timestamp(fi.date, 0)
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string()),
                via_bot: None,
            });
        }
        let msg_proto_entities = match &msg.content {
            gpui_telegram_proto::message::MessageContent::Text { entities, .. } => {
                incoming_meta.entities = entities.iter().map(proto_entity_to_rich).collect();
                entities.clone()
            }
            gpui_telegram_proto::message::MessageContent::Poll(poll) => {
                apply_poll_card_meta(&mut incoming_meta, poll);
                Vec::new()
            }
            gpui_telegram_proto::message::MessageContent::HtmlWidget(w) => {
                let u = w.widget_url.trim();
                if !u.is_empty() {
                    incoming_meta.html_widget_url = Some(u.to_string());
                }
                incoming_meta.html_widget_bot_id = (w.bot_id > 0)
                    .then_some(w.bot_id)
                    .or_else(|| (msg.sender_id.0 > 0).then_some(msg.sender_id.0));
                incoming_meta.html_widget_state_json = w.state_json.clone();
                Vec::new()
            }
            _ => Vec::new(),
        };

        let expires_at_opt = msg.expires_at_ms.or_else(|| {
            msg.ttl_seconds.filter(|&ttl| ttl > 0).map(|ttl| {
                msg.date
                    .timestamp_millis()
                    .saturating_add(i64::from(ttl) * 1000)
            })
        });
        let is_current_chat = self.stage.read(cx).active_chat_id == Some(chat_u64);
        let group_run_still_active = self
            .bot_browser
            .group_orchestrator
            .active_runs
            .contains_key(&chat_u64);

        let try_merge_into_album = |list: &mut Vec<MessageItemModel>,
                                    metas: &std::collections::HashMap<
            u64,
            crate::views::stage::rich_meta::MessageRichMeta,
        >,
                                    new_model: &MessageItemModel,
                                    gid: i64|
         -> bool {
            let MessageContent::Media {
                media_type,
                url,
                width,
                height,
                caption,
                ..
            } = &new_model.content
            else {
                return false;
            };
            let Some(last) = list.last_mut() else {
                return false;
            };
            if last.sender_id != new_model.sender_id {
                return false;
            }
            let last_gid = metas.get(&last.id).and_then(|m| m.grouped_id);
            if last_gid != Some(gid) {
                return false;
            }
            let aspect = if *height > 0 && *width > 0 {
                *width as f32 / *height as f32
            } else {
                1.33
            };
            let new_item = AlbumItem {
                id: new_model.id,
                media_type: *media_type,
                url: url.clone(),
                aspect_ratio: aspect,
                preview_color: 0x1E293B,
                caption: caption.clone(),
            };
            match &mut last.content {
                MessageContent::Album {
                    items,
                    caption: alb_cap,
                } if items.len() < 10 => {
                    if alb_cap.is_none() {
                        if let Some(c) = caption.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        {
                            *alb_cap = Some(c.to_string());
                        }
                    }
                    items.push(new_item);
                    true
                }
                MessageContent::Media {
                    media_type: prev_mt,
                    url: prev_url,
                    width: prev_w,
                    height: prev_h,
                    caption: prev_cap,
                    ..
                } => {
                    let prev_aspect = if *prev_h > 0 && *prev_w > 0 {
                        *prev_w as f32 / *prev_h as f32
                    } else {
                        1.33
                    };
                    let first_item = AlbumItem {
                        id: last.id,
                        media_type: *prev_mt,
                        url: prev_url.clone(),
                        aspect_ratio: prev_aspect,
                        preview_color: 0x1E293B,
                        caption: prev_cap.clone(),
                    };
                    let merged_caption = prev_cap
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| caption.clone().filter(|s| !s.trim().is_empty()));
                    last.content = MessageContent::Album {
                        items: vec![first_item, new_item],
                        caption: merged_caption,
                    };
                    true
                }
                _ => false,
            }
        };

        let msg_topic_id = msg.topic_id.map(|t| t.0).filter(|&t| t > 0);
        let active_topic_for_chat = self.active_topic_id_for_chat(chat_u64);
        let topic_matches_active_view = match active_topic_for_chat {
            Some(active_tid) => msg_topic_id == Some(active_tid),
            None => true,
        };
        if let Some(tid) = msg_topic_id {
            let entry = self
                .session_sync
                .topic_histories
                .entry((chat_u64, tid))
                .or_default();
            if !entry.iter().any(|existing| existing.id == model.id) {
                entry.push(model.clone());
            }
            if !is_outgoing && (!is_current_chat || !topic_matches_active_view) {
                self.sidebar.update(cx, |sb, sbcx| {
                    if let Some(tv) = sb.forum_topics.get_mut(&chat_u64) {
                        if let Some(t) = tv.topics.iter_mut().find(|t| t.topic_id == tid as u64) {
                            t.unread_count = t.unread_count.saturating_add(1);
                            sbcx.notify();
                        }
                    }
                });
            }
        }
        // Live comments update if the user is viewing a linked channel post's comments thread.
        {
            let reply_target_id = msg
                .reply_to
                .as_ref()
                .and_then(|r| u64::try_from(r.reply_to_msg_id.0).ok())
                .unwrap_or(0);
            self.stage.update(cx, |st, st_cx| {
                let mut bumped_post: Option<u64> = None;
                if let Some(ref mut thread) = st.active_comments_thread {
                    if thread.discussion_chat_id == chat_u64
                        && (thread.discussion_message_id == 0
                            || reply_target_id == thread.discussion_message_id)
                        && !thread.comments.iter().any(|c| c.id == model.id)
                    {
                        thread.comments.push(model.clone());
                        bumped_post = Some(thread.post_message_id);
                        st_cx.notify();
                    }
                }
                if let Some(post_mid) = bumped_post {
                    let meta = st.message_meta.entry(post_mid).or_default();
                    meta.comments_count = Some(meta.comments_count.unwrap_or(0).saturating_add(1));
                }
            });
        }

        let owner_side_thread: Option<String> = {
            let st = self.stage.read(cx);
            st.side_chat_server_msg_owners
                .get(&(chat_u64, server_id))
                .cloned()
                .or_else(|| {
                    msg.client_nonce.and_then(|n| {
                        self.session_sync
                            .pending_side_chat_nonces
                            .get(&n)
                            .filter(|(c, _)| *c == chat_u64)
                            .map(|(_, tid)| tid.clone())
                    })
                })
        };
        let is_viewing_target_thread = {
            let st = self.stage.read(cx);
            st.is_viewing_thread(chat_u64, owner_side_thread.as_deref())
        };

        if is_viewing_target_thread && topic_matches_active_view {
            self.stage.update(cx, |st, st_cx| {
                if server_id > 0 {
                    if let Some(ref tid) = owner_side_thread {
                        st.side_chat_server_msg_owners
                            .insert((chat_u64, server_id), tid.clone());
                    }
                    if let Some(prev) = st.message_meta.get(&server_id) {
                        if incoming_meta.via_bot_id.is_none() {
                            incoming_meta.via_bot_id = prev.via_bot_id;
                        }
                        if incoming_meta.via_bot_username.is_none() {
                            incoming_meta.via_bot_username = prev.via_bot_username.clone();
                        }
                    }
                    st.message_meta.insert(server_id, incoming_meta);
                }
                if let Some(exp) = expires_at_opt {
                    if server_id > 0 {
                        st.message_expirations.insert(server_id, exp);
                    }
                }
                if !is_outgoing {
                    st.clear_streaming_bot_draft(chat_u64, Some(msg.sender_id.0));
                }
                if !is_outgoing
                    && !group_run_still_active
                    && st.bot_activity_state.eq_ignore_ascii_case("thinking")
                {
                    st.set_bot_activity("idle", None);
                }
                let merged = msg.grouped_id.filter(|&g| g != 0).is_some_and(|gid| {
                    try_merge_into_album(&mut st.messages, &st.message_meta, &model, gid)
                });
                if merged {
                    st.row_height_cache.mark_dirty();
                    let backing = match owner_side_thread.as_deref() {
                        Some(tid) => st.thread_messages.get_mut(&(chat_u64, tid.to_string())),
                        None => st.chat_histories.get_mut(&chat_u64),
                    };
                    if let Some(hist) = backing {
                        if let Some(gid) = msg.grouped_id.filter(|&g| g != 0) {
                            let _ = try_merge_into_album(hist, &st.message_meta, &model, gid);
                        }
                    }
                } else {
                    st.add_message(model.clone());
                    if server_id > 0 {
                        if reconcile_stage_message_list(
                            &mut st.messages,
                            server_id,
                            server_id,
                            outgoing_delivery_status,
                        ) {
                            st.row_height_cache.rebuild_prefix_sums(&st.messages);
                        }
                        let backing = match owner_side_thread.as_deref() {
                            Some(tid) => st.thread_messages.get_mut(&(chat_u64, tid.to_string())),
                            None => st.chat_histories.get_mut(&chat_u64),
                        };
                        if let Some(hist) = backing {
                            let _ = reconcile_stage_message_list(
                                hist,
                                server_id,
                                server_id,
                                outgoing_delivery_status,
                            );
                        }
                    }
                }
                st_cx.notify();
            });
            self.hydrate_webpage_previews_for_stage(chat_u64, cx);
        } else {
            self.stage.update(cx, |st, _| {
                if server_id > 0 {
                    if let Some(ref tid) = owner_side_thread {
                        st.side_chat_server_msg_owners
                            .insert((chat_u64, server_id), tid.clone());
                    }
                    if let Some(prev) = st.message_meta.get(&server_id) {
                        if incoming_meta.via_bot_id.is_none() {
                            incoming_meta.via_bot_id = prev.via_bot_id;
                        }
                        if incoming_meta.via_bot_username.is_none() {
                            incoming_meta.via_bot_username = prev.via_bot_username.clone();
                        }
                    }
                    st.message_meta.insert(server_id, incoming_meta);
                }
                if !is_outgoing {
                    st.clear_streaming_bot_draft(chat_u64, Some(msg.sender_id.0));
                }
                if let Some(exp) = expires_at_opt {
                    if server_id > 0 {
                        st.message_expirations.insert(server_id, exp);
                    }
                }
                let metas_snapshot = st.message_meta.clone();
                let hist = match owner_side_thread.as_deref() {
                    Some(tid) => st
                        .thread_messages
                        .entry((chat_u64, tid.to_string()))
                        .or_default(),
                    None => st.chat_histories.entry(chat_u64).or_default(),
                };
                let merged = msg
                    .grouped_id
                    .filter(|&g| g != 0)
                    .is_some_and(|gid| try_merge_into_album(hist, &metas_snapshot, &model, gid));
                if !merged
                    && !reconcile_stage_message_list(
                        hist,
                        model.id,
                        model.id,
                        outgoing_delivery_status,
                    )
                {
                    hist.push(model);
                    if server_id > 0 {
                        let _ = reconcile_stage_message_list(
                            hist,
                            server_id,
                            server_id,
                            outgoing_delivery_status,
                        );
                    }
                }
            });
        }
        if let Some(ref tid) = owner_side_thread {
            self.persist_side_chat_messages_for_thread(chat_u64, tid, cx);
        }
        if !is_outgoing {
            if let Some(ref rm) = msg.reply_markup {
                let is_group = self
                    .session_sync
                    .rich_chats_by_id
                    .get(&chat_u64)
                    .is_some_and(|rc| rc.is_group || rc.chat_type > 0);
                let reply_to_my_msg = msg.reply_to.as_ref().is_some_and(|r| {
                    let target_rid = u64::try_from(r.reply_to_msg_id.0).unwrap_or(0);
                    target_rid > 0
                        && self
                            .stage
                            .read(cx)
                            .messages
                            .iter()
                            .any(|m| m.id == target_rid && m.is_outgoing())
                });
                let mentions_me = self.session_sync.username.as_deref().is_some_and(|u| {
                    let clean = u.trim().trim_start_matches('@');
                    !clean.is_empty()
                        && sidebar_preview
                            .to_ascii_lowercase()
                            .contains(&format!("@{}", clean.to_ascii_lowercase()))
                });
                let is_targeted_to_me = !is_group || reply_to_my_msg || mentions_me;
                self.apply_message_reply_markup(
                    chat_u64,
                    server_id,
                    &sender_name,
                    &sidebar_preview,
                    rm,
                    is_targeted_to_me,
                    cx,
                );
            }
        }

        let is_bot_chat = self.is_chat_bot(chat_u64, cx)
            || self.sidebar.read(cx).bot_ids.contains(&msg.sender_id.0);

        if !is_outgoing
            && self.rtc_talk.talk_mode_overlay.is_some()
            && self.rtc_talk.active_talk_session_is_ai
            && self.rtc_talk.active_talk_bot_chat_id == Some(chat_u64)
            && !raw_text.trim().is_empty()
        {
            if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
                ov.update(cx, |o, _| {
                    o.add_transcript(&sender_name, &raw_text, false);
                });
            }
        }

        let is_latest_in_chat = server_id == 0
            || self
                .stage
                .read(cx)
                .is_latest_message_in_chat(chat_u64, server_id);
        let sb_preview_for_dialog = sidebar_preview.clone();
        self.sidebar.update(cx, |sb, sb_cx| {
            if !is_outgoing && !group_run_still_active {
                sb.set_typing(chat_u64, None);
                if is_bot_chat {
                    sb.set_bot_execution_state(
                        chat_u64,
                        if is_current_chat { "idle" } else { "responded" },
                    );
                }
            }
            if let Some(dialog) = sb.dialogs.iter_mut().find(|d| d.id == chat_u64) {
                if is_latest_in_chat {
                    dialog.last_message = sb_preview_for_dialog;
                    dialog.timestamp = msg
                        .date
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string();
                }
                if !is_current_chat && !is_outgoing {
                    dialog.unread_count += 1;
                }
            }
            sb.recompute_folder_badges();
            sb_cx.notify();
        });

        if chat_u64 > 0 && server_id > 0 {
            let ts_ms = msg.date.timestamp_millis();
            self.client.local_store.upsert_cached_historical_message(
                chat_u64,
                gpui_telegram_client::HistoricalMessage {
                    message_id: server_id,
                    sender_id: msg.sender_id.0,
                    text: raw_text.clone(),
                    content: serde_json::to_value(&msg.content).ok(),
                    date: Some(ts_ms),
                    reply_to: msg
                        .reply_to
                        .as_ref()
                        .and_then(|r| u64::try_from(r.reply_to_msg_id.0).ok()),
                    is_outgoing: Some(is_outgoing),
                    reply_to_info: None,
                    reactions: Vec::new(),
                    ttl_seconds: msg.ttl_seconds,
                    expires_at_ms: expires_at_opt,
                    send_as_peer_id: None,
                    grouped_id: msg.grouped_id,
                    media_spoiler: msg.media_spoiler,
                    invert_caption: msg.invert_caption,
                    entities: msg_proto_entities,
                    reactions_authoritative: false,
                    ..Default::default()
                },
            );
            if is_latest_in_chat {
                self.client.local_store.update_cached_dialog_preview(
                    chat_u64,
                    sidebar_preview.clone(),
                    ts_ms,
                    if !is_current_chat && !is_outgoing {
                        Some(1)
                    } else {
                        None
                    },
                );
            }
        }

        let dialog_info = self
            .sidebar
            .read(cx)
            .dialogs
            .iter()
            .find(|d| d.id == chat_u64)
            .map(|d| (d.is_muted, d.folder.clone()));
        let is_muted = dialog_info.as_ref().map(|(m, _)| *m).unwrap_or(false);
        let folder_name = dialog_info.as_ref().map(|(_, f)| f.as_str()).unwrap_or("");
        let rich_chat = self.session_sync.rich_chats_by_id.get(&chat_u64);
        let is_channel = rich_chat.map(|rc| rc.is_channel).unwrap_or(false)
            || folder_name.eq_ignore_ascii_case("Channels");
        let is_group = rich_chat.map(|rc| rc.is_group).unwrap_or(false)
            || folder_name.eq_ignore_ascii_case("Groups");
        let window_is_focused = self.window_runtime.main_window.is_active()
            && !self.window_runtime.main_window.is_minimized;

        if should_dispatch_message_notification(
            is_outgoing,
            is_current_chat,
            window_is_focused,
            is_muted,
            is_channel,
            is_group,
            &self.preferences.notifications,
        ) {
            self.window_runtime.notifications.schedule_notification(
                chat_u64,
                &sender_name,
                &sidebar_preview,
                self.preferences.notifications.sound_enabled,
            );
            let parsed =
                crate::platform::mac::UNNotificationParsed::new(1, chat_u64, server_id as i64);
            let _ = self
                .window_runtime
                .mac_notifications
                .show_system_notification(
                    &sender_name,
                    "",
                    &sidebar_preview,
                    self.preferences.notifications.sound_enabled,
                    parsed,
                );
        }

        if !is_outgoing && is_bot_chat && inline_kb.is_none() && server_id > 0 {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(rich) = fence
                        .client
                        .hermes_messages_history_rich_with_token(
                            &fence.token,
                            fence.client_epoch,
                            chat_u64 as i64,
                            Some(10),
                        )
                        .await
                    {
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            shell.stage.update(cx, |st, st_cx| {
                                overlay_rich_message_metadata(&mut st.messages, &rich);
                                if let Some(hist) = st.chat_histories.get_mut(&chat_u64) {
                                    overlay_rich_message_metadata(hist, &rich);
                                }
                                st_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn apply_call_updated_event(
        &mut self,
        call_id: String,
        state: String,
        signal: Option<CallSignalPayload>,
        cx: &mut Context<Self>,
    ) {
        if let Some(sig) = signal {
            let cid = call_id.clone();
            let req = gpui_telegram_proto::contracts::features::CallSignalRequest {
                call_id: cid.clone(),
                signal_type: sig.signal_type.clone(),
                sdp: sig.sdp.clone(),
                candidate: sig.candidate.clone(),
                sdp_mid: sig.sdp_mid.clone(),
                sdp_mline_index: sig.sdp_mline_index,
                reason: sig.reason.clone(),
            };
            self.handle_live_call_signal(&cid, req, cx);
            let frame_opt = match sig.signal_type.as_str() {
                "offer" => sig
                    .sdp
                    .map(|sdp| SignalingFrame::Offer { call_id: cid, sdp }),
                "answer" => sig
                    .sdp
                    .map(|sdp| SignalingFrame::Answer { call_id: cid, sdp }),
                "ice_candidate" => sig.candidate.map(|candidate| SignalingFrame::IceCandidate {
                    call_id: cid,
                    candidate,
                    sdp_mid: sig.sdp_mid,
                    sdp_mline_index: sig.sdp_mline_index.map(|v| v as u16),
                }),
                "ringing" => Some(SignalingFrame::Ringing { call_id: cid }),
                "accept" => Some(SignalingFrame::Accept { call_id: cid }),
                "hangup" => Some(SignalingFrame::Hangup {
                    call_id: cid,
                    reason: sig.reason.unwrap_or_else(|| "remote_hangup".to_string()),
                }),
                _ => None,
            };
            if let Some(frame) = frame_opt {
                self.rtc_talk.webrtc_engine.apply_signaling_frame(frame);
            }
        }
        let emojis = self
            .rtc_talk
            .webrtc_engine
            .emoji_fingerprint()
            .map(|f| f.as_emoji_string());
        match state.as_str() {
            "ended" | "declined" | "missed" | "cancelled" => {
                if self.rtc_talk.active_call_id.as_deref() == Some(call_id.as_str()) {
                    self.stop_live_call_media_only();
                    let keep_for_rating = self
                        .rtc_talk
                        .talk_mode_overlay
                        .as_ref()
                        .map(|ov| {
                            ov.update(cx, |o, ocx| {
                                if o.duration_secs > 0 && !o.is_group_call_grid && !o.show_rate_call
                                {
                                    o.enter_rate_call();
                                    ocx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                        .unwrap_or(false);
                    if !keep_for_rating {
                        self.rtc_talk.active_call_id = None;
                        self.rtc_talk.active_call_peer_id = None;
                        self.rtc_talk.talk_mode_overlay = None;
                        self.clear_ime_if_below_z5_unoccluded(cx);
                        self.reset_nav_destination_if(
                            &[
                                crate::views::nav_rail::NavDestination::TalkMode,
                                crate::views::nav_rail::NavDestination::Calls,
                            ],
                            cx,
                        );
                    }
                }
                self.sync_calls_history(cx);
            }
            "accepted" | "active" | "connected" => {
                if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
                    ov.update(cx, |o, ocx| {
                        if let Some(ref e) = emojis {
                            o.e2ee_emojis = e.clone();
                        }
                        if o.is_incoming_ringing {
                            o.is_incoming_ringing = false;
                        }
                        ocx.notify();
                    });
                }
            }
            "ringing" | "initiated" => {
                if self.rtc_talk.talk_mode_overlay.is_none() && !call_id.is_empty() {
                    self.prepare_for_media_or_call_overlay_open(cx);
                    self.rtc_talk.active_call_id = Some(call_id.clone());
                    self.rtc_talk.active_call_is_incoming = true;
                    let pal = self.theme_state.palette;
                    let lang = self.active_lang_id();
                    let ov = cx.new(|_| {
                        let mut o = CallOverlay::new_incoming(
                            tr_str(lang, "来电通话", "Incoming Call").to_string(),
                            false,
                            None,
                            pal,
                            lang,
                        );
                        if let Some(ref e) = emojis {
                            o.e2ee_emojis = e.clone();
                        }
                        o
                    });
                    self.bind_talk_overlay_observer(&ov, cx);
                    self.occlude_browser_for_overlay(cx);
                    self.rtc_talk.talk_mode_overlay = Some(ov);
                    self.reconcile_chat_scoped_toasts(cx);

                    // Hydrate real caller name, caller_id, and video flag from /api/v1/calls.
                    if let Some(fence) = self.capture_client_fence() {
                        let lookup_cid = call_id.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            if let Ok(calls) = fence
                                .client
                                .list_calls_with_token(&fence.token, fence.client_epoch)
                                .await
                            {
                                if let Some(rec) =
                                    calls.into_iter().find(|c| c.call_id == lookup_cid)
                                {
                                    let _ = weak.update(app, |shell, cx| {
                                        if !fence.is_valid(shell)
                                            || shell.rtc_talk.active_call_id.as_deref()
                                                != Some(lookup_cid.as_str())
                                        {
                                            return;
                                        }
                                        shell.rtc_talk.active_call_peer_id = Some(rec.caller_id);
                                        shell.rtc_talk.active_call_is_video = rec.is_video;
                                        let caller_name = shell
                                            .session_sync
                                            .contacts_list
                                            .iter()
                                            .find(|c| c.user_id == rec.caller_id)
                                            .map(|c| {
                                                let f = c.first_name.trim();
                                                if !f.is_empty() {
                                                    f.to_string()
                                                } else {
                                                    c.username.clone().unwrap_or_else(|| {
                                                        format!("User #{}", rec.caller_id)
                                                    })
                                                }
                                            })
                                            .unwrap_or_else(|| format!("User #{}", rec.caller_id));
                                        if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                            ov.update(cx, |o, ocx| {
                                                o.peer_name = caller_name.clone();
                                                o.persona_name = caller_name;
                                                o.incoming_is_video = rec.is_video;
                                                o.is_camera_on = rec.is_video;
                                                ocx.notify();
                                            });
                                        }
                                    });
                                }
                            }
                        })
                        .detach();
                    }
                }
                self.sync_calls_history(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Resolves deep link URLs (such as `tg://apple/*` or `tg://chat?id={id}`) and switches to the destination.
    pub fn handle_deep_link(&mut self, url: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return false;
        }
        let lower_url = url.trim().to_ascii_lowercase();
        if lower_url.starts_with("fabushi://billing/") {
            if lower_url.contains("success") {
                self.open_billing_center(
                    crate::views::settings::sections::BillingCenterTab::Plans,
                    cx,
                );
                self.enqueue_localized_non_chat_toast(
                    "支付已完成，正在刷新订阅与额度状态…",
                    "Checkout completed — refreshing subscription & credits…",
                    2800,
                    cx,
                );
            } else {
                self.open_billing_center(
                    crate::views::settings::sections::BillingCenterTab::Plans,
                    cx,
                );
                self.enqueue_localized_non_chat_toast(
                    "已返回订阅与账单中心",
                    "Returned to Billing Center",
                    2000,
                    cx,
                );
            }
            return true;
        }
        if self.handle_apple_deep_link(url, cx) {
            return true;
        }
        if crate::views::app_shell::shell_content_hub::is_apple_deep_link_candidate(url) {
            return false;
        }
        let link_info = crate::views::app_shell::window_session_controller_link_info::WindowSessionControllerLinkInfo::parse_deep_link(url);
        match link_info {
            crate::views::app_shell::window_session_controller_link_info::LinkInfoType::Peer(
                peer,
            ) => {
                use crate::views::app_shell::window_session_controller_link_info::RepliesByLinkInfo;
                use crate::views::boxes::modal_types::ModalActionOutcome;
                use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;
                if let Some(slug) = peer.chat_link_slug.filter(|s| !s.trim().is_empty()) {
                    let code = slug.trim().trim_start_matches('+').to_string();
                    self.handle_modal_outcome(
                        ModalActionOutcome::JoinInviteSubmitted { code_or_link: code },
                        cx,
                    );
                    return true;
                }
                if let Some(cid) = peer.channel_id {
                    let title_hint = peer.username_or_id.filter(|s| s.parse::<u64>().is_err());
                    match peer.replies_info {
                        RepliesByLinkInfo::Thread(tid) if tid > 0 => {
                            self.open_or_select_chat(cid, title_hint, false, cx);
                            self.apply_active_topic_state(cid, Some(tid), cx);
                        }
                        RepliesByLinkInfo::Comment(post_mid) if post_mid > 0 => {
                            self.open_or_select_chat(cid, title_hint, false, cx);
                            self.open_comments_thread(cid, post_mid as u64, cx);
                        }
                        _ => {
                            if let Some(mid) = peer
                                .message_id
                                .and_then(|m| u64::try_from(m).ok())
                                .filter(|&m| m > 0)
                            {
                                self.jump_to_chat_message(cid, mid, title_hint, false, cx);
                            } else {
                                self.open_or_select_chat(cid, title_hint, false, cx);
                            }
                        }
                    }
                    return true;
                }
                if let Some(uid_or_uname) = peer.username_or_id {
                    if let Ok(cid) = uid_or_uname.parse::<u64>() {
                        if let Some(mid) = peer
                            .message_id
                            .and_then(|m| u64::try_from(m).ok())
                            .filter(|&m| m > 0)
                        {
                            self.jump_to_chat_message(cid, mid, None, false, cx);
                        } else {
                            self.open_or_select_chat(cid, None, false, cx);
                        }
                        return true;
                    }
                    let uname = uid_or_uname.trim().trim_start_matches('@').to_string();
                    if uname.is_empty() {
                        return false;
                    }
                    let msg_id_opt = peer
                        .message_id
                        .and_then(|m| u64::try_from(m).ok())
                        .filter(|&m| m > 0);
                    let replies_info = peer.replies_info;
                    let bot_app_name = peer.bot_app_name;
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| {
                            let uname_req = uname.clone();
                            async move {
                                let res = f.client.resolve_peer_typed(&uname_req).await;
                                (uname_req, res)
                            }
                        },
                        move |s, (uname, res), cx| match res {
                            Ok(gpui_telegram_client::net::m2_dtos::ResolvedPeerDto::Chat {
                                chat_id,
                                title,
                                ..
                            }) if chat_id > 0 => {
                                let cid = chat_id as u64;
                                let title_opt = (!title.trim().is_empty()).then_some(title);
                                match replies_info {
                                    RepliesByLinkInfo::Thread(tid) if tid > 0 => {
                                        s.open_or_select_chat(cid, title_opt, false, cx);
                                        s.apply_active_topic_state(cid, Some(tid), cx);
                                    }
                                    RepliesByLinkInfo::Comment(post_mid) if post_mid > 0 => {
                                        s.open_or_select_chat(cid, title_opt, false, cx);
                                        s.open_comments_thread(cid, post_mid as u64, cx);
                                    }
                                    _ => {
                                        if let Some(mid) = msg_id_opt {
                                            s.jump_to_chat_message(cid, mid, title_opt, false, cx);
                                        } else {
                                            s.open_or_select_chat(cid, title_opt, false, cx);
                                        }
                                    }
                                }
                            }
                            Ok(gpui_telegram_client::net::m2_dtos::ResolvedPeerDto::User(user)) => {
                                if user.is_bot {
                                    let target_un = user.username.as_deref().unwrap_or(&uname);
                                    if let Some(ref app_name) = bot_app_name {
                                        s.launch_miniapp(
                                            target_un,
                                            app_name,
                                            None,
                                            MiniAppLaunchMode::DirectLink,
                                            None,
                                            cx,
                                        );
                                    } else {
                                        s.open_bot_chat_by_username(target_un, cx);
                                    }
                                } else if user.user_id > 0 {
                                    let full = format!(
                                        "{} {}",
                                        user.first_name,
                                        user.last_name.as_deref().unwrap_or("")
                                    )
                                    .trim()
                                    .to_string();
                                    let title = if full.is_empty() {
                                        format!("@{uname}")
                                    } else {
                                        full
                                    };
                                    let req = gpui_telegram_proto::contracts::CreateChatRequest {
                                        title: title.clone(),
                                        chat_type: Some(serde_json::json!(0)),
                                        peer_user_id: Some(user.user_id),
                                        ..Default::default()
                                    };
                                    s.spawn_authed_shell_fut(
                                        cx,
                                        move |f| async move {
                                            f.client
                                                .create_chat_with_token(
                                                    &f.token,
                                                    f.client_epoch,
                                                    &req,
                                                )
                                                .await
                                        },
                                        move |sh, cr, cx| {
                                            if let Ok(created) = cr {
                                                let cid =
                                                    u64::try_from(created.chat_id).unwrap_or(0);
                                                if cid > 0 {
                                                    if let Some(mid) = msg_id_opt {
                                                        sh.jump_to_chat_message(
                                                            cid,
                                                            mid,
                                                            Some(title),
                                                            false,
                                                            cx,
                                                        );
                                                    } else {
                                                        sh.open_or_select_chat(
                                                            cid,
                                                            Some(title),
                                                            false,
                                                            cx,
                                                        );
                                                    }
                                                }
                                                sh.refresh_chats(cx);
                                            }
                                        },
                                    );
                                }
                            }
                            Ok(gpui_telegram_client::net::m2_dtos::ResolvedPeerDto::MiniApp {
                                mini_app,
                                bot,
                            }) => {
                                let short_name = mini_app
                                    .get("short_name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let bot_username = bot
                                    .as_ref()
                                    .and_then(|b| b.get("username"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(&uname)
                                    .to_string();
                                let direct_cid = mini_app
                                    .get("direct_chat_id")
                                    .and_then(|v| v.as_u64())
                                    .filter(|&c| c > 0);
                                if !short_name.is_empty() {
                                    s.launch_miniapp(
                                        &bot_username,
                                        &short_name,
                                        direct_cid,
                                        MiniAppLaunchMode::DirectLink,
                                        None,
                                        cx,
                                    );
                                }
                            }
                            _ => {
                                s.show_non_chat_toast(
                                    format!(
                                        "{}: @{uname}",
                                        tr_str(
                                            s.active_lang_id(),
                                            "未找到该用户名",
                                            "Username not found"
                                        )
                                    ),
                                    2400,
                                    cx,
                                );
                            }
                        },
                    );
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BotActivityRoute {
    BillingUpdated,
    RemoteControlSystem,
    IgnoreSystemEvent,
    ChatActivity(u64),
}

/// Classifies `UpdateEvent::BotActivityChanged` frames so user-scoped system broadcasts
/// (`chat_id == 0`, e.g. billing updates, remote control session lifecycle, assist consent,
/// or human takeover requests) never leak into the active chat's typing indicator or
/// lock the stage into a stuck running state.
pub(crate) fn classify_bot_activity_event(
    ev_chat_id: i64,
    state: &str,
    detail: Option<&str>,
) -> BotActivityRoute {
    let trimmed = state.trim();
    if trimmed.starts_with("billing_updated:") {
        return BotActivityRoute::BillingUpdated;
    }
    if is_remote_control_activity_event(ev_chat_id, trimmed, detail) {
        return BotActivityRoute::RemoteControlSystem;
    }
    if ev_chat_id <= 0 {
        return BotActivityRoute::IgnoreSystemEvent;
    }
    BotActivityRoute::ChatActivity(ev_chat_id as u64)
}

fn is_remote_control_activity_event(
    ev_chat_id: i64,
    state: &str,
    detail: Option<&str>,
) -> bool {
    if state == "remote_control_ended"
        || state.starts_with("remote_control_")
        || state.starts_with("assist_consent_")
        || state.starts_with("human_takeover_requested:")
        || state.starts_with("本机被控中")
        || state.starts_with("远程协助请求待确认")
    {
        return true;
    }
    if ev_chat_id <= 0 {
        if let Some(raw) = detail.map(str::trim) {
            if raw.starts_with('{')
                && (raw.contains("\"controller_kind\"")
                    || raw.contains("\"consent_status\"")
                    || raw.contains("\"target_node_id\""))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod preview_format_tests {
    use super::format_sidebar_preview;

    #[test]
    fn format_sidebar_preview_skips_folded_tool_steps_header() {
        let raw = "🔧 **执行步骤 (10/10)**\n…已折叠前 2 步\n1. ✅ `tool_search` · 120ms\n2. ✅ `tool_read` · 80ms\n\n这是真正的最终回答。";
        assert_eq!(format_sidebar_preview(raw), "这是真正的最终回答。");
    }
}

#[cfg(test)]
mod bot_activity_routing_tests {
    use super::{classify_bot_activity_event, BotActivityRoute};

    #[test]
    fn remote_control_ended_never_leaks_to_active_chat() {
        let detail = r#"{"active":false,"active_tool":null,"banner":"本机被控中 (AI MCP)","consent_status":"approved","controller_kind":"ai_mcp","controller_name":"Google","controller_platform":"mcp","permissions":null,"session_id":"sess-1"}"#;
        assert_eq!(
            classify_bot_activity_event(0, "remote_control_ended", Some(detail)),
            BotActivityRoute::RemoteControlSystem
        );
    }

    #[test]
    fn remote_control_active_banner_routes_to_remote_control_system() {
        let detail = r#"{"active":true,"banner":"本机被控中 (AI MCP)","controller_kind":"ai_mcp"}"#;
        assert_eq!(
            classify_bot_activity_event(0, "本机被控中 (AI MCP): Google", Some(detail)),
            BotActivityRoute::RemoteControlSystem
        );
        assert_eq!(
            classify_bot_activity_event(0, "assist_consent_requested:sess-42", Some(detail)),
            BotActivityRoute::RemoteControlSystem
        );
        assert_eq!(
            classify_bot_activity_event(0, "assist_consent_approved:sess-42", None),
            BotActivityRoute::RemoteControlSystem
        );
        assert_eq!(
            classify_bot_activity_event(0, "assist_consent_denied:sess-42", None),
            BotActivityRoute::RemoteControlSystem
        );
        assert_eq!(
            classify_bot_activity_event(0, "human_takeover_requested:local:1:dev", None),
            BotActivityRoute::RemoteControlSystem
        );
    }

    #[test]
    fn billing_and_unknown_zero_chat_events_never_pollute_chat() {
        assert_eq!(
            classify_bot_activity_event(0, "billing_updated:order_paid", Some("{}")),
            BotActivityRoute::BillingUpdated
        );
        assert_eq!(
            classify_bot_activity_event(0, "future_system_notice", Some("{}")),
            BotActivityRoute::IgnoreSystemEvent
        );
        assert_eq!(
            classify_bot_activity_event(-1, "thinking", Some("should ignore")),
            BotActivityRoute::IgnoreSystemEvent
        );
    }

    #[test]
    fn positive_chat_bot_activity_routes_to_chat() {
        assert_eq!(
            classify_bot_activity_event(600004, "thinking", Some("AI 正在思考...")),
            BotActivityRoute::ChatActivity(600004)
        );
        assert_eq!(
            classify_bot_activity_event(600004, "tool", Some("web_search")),
            BotActivityRoute::ChatActivity(600004)
        );
        assert_eq!(
            classify_bot_activity_event(600004, "idle", None),
            BotActivityRoute::ChatActivity(600004)
        );
    }
}
